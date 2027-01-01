//! The `.amsproj` project bundle: manifest, immutable assets, regenerable
//! cache, autosave and crash recovery.
//!
//! Layout:
//!
//! ```text
//! Song.amsproj/
//!   project.json        manifest, the only file that describes edits
//!   project.json.bak    previous good manifest
//!   assets/<hash>.<ext> imported/recorded media, never modified
//!   cache/<hash>/...    analysis results, waveform peaks and decoded
//!                       copies of FFmpeg-only formats; all safe to delete
//!   autosave/           timestamped manifest snapshots
//! ```
//!
//! Editing is non-destructive by construction: nothing in this crate ever
//! writes to a file under `assets/` after it has been stored.

use ams_core::integrity::{in_use, patiently};
use ams_core::{Analysis, Error, MediaInfo, Provenance, Result};
use ams_dsp::{Analyzer, AudioStats, Peaks, STATS_ANALYZER, STATS_VERSION};
use ams_media::{Backend, MediaReader};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const FORMAT_NAME: &str = "ams-project";
pub const FORMAT_VERSION: u32 = 1;
const MANIFEST: &str = "project.json";
const BACKUP: &str = "project.json.bak";
const AUTOSAVE_KEEP: usize = 10;
/// Where an asset with an unsafe path points instead: inside the project,
/// never created.
const REFUSED_ASSET: &str = "assets/.refused-path";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub format: String,
    pub format_version: u32,
    pub id: String,
    pub name: String,
    pub created_ms: u64,
    pub modified_ms: u64,
    /// Timeline sample rate; clips at other rates are resampled on render.
    pub sample_rate: u32,
    #[serde(default)]
    pub assets: Vec<Asset>,
    #[serde(default)]
    pub tracks: Vec<Track>,
    /// Lyrics with line timings, however they were obtained.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lyrics: Option<Lyrics>,
    /// Fields written by a newer minor version are kept, not dropped.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LyricLine {
    /// Seconds from the start of the song.
    pub start: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<f64>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    /// `user` for imported or hand-edited lyrics, `model` for recognised ones.
    pub provenance: Provenance,
    /// Where they came from, e.g. the imported file's name.
    #[serde(default)]
    pub source: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    /// Media the user brought in from outside.
    Imported,
    /// A take recorded inside the app.
    Recording,
    /// Produced by processing other assets (stems, renders).
    Derived,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Asset {
    /// BLAKE3 hash of the file contents (hex). Identical files share one asset.
    pub id: String,
    pub original_name: String,
    /// Path relative to the project root, always with `/` separators.
    pub path: String,
    pub kind: AssetKind,
    pub media: MediaInfo,
    /// Decoder backend the file needs: `symphonia` (built in) or `ffmpeg`.
    #[serde(default = "default_decoder")]
    pub decoder: String,
    /// False if the decoder could not place this audio exactly on the
    /// timeline (see `MediaReader::timing_exact`).
    #[serde(default = "yes")]
    pub timing_exact: bool,
    pub added_ms: u64,
    /// Whether the user confirmed they may use this material. Importing never
    /// implies it; export for publication should check it.
    #[serde(default)]
    pub rights_acknowledged: bool,
    /// For `derived` assets: what this was computed from and how, so the
    /// result can be found again instead of recomputed, and redone later
    /// with a better model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived: Option<Derivation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Derivation {
    /// Asset this was computed from.
    pub from: String,
    /// Kind of processing, e.g. `separation`.
    pub process: String,
    /// Which output of the process this is, e.g. `vocals`.
    pub output: String,
    /// Model id and the checksum of its weights; empty for pure DSP.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub model_sha256: String,
    /// Settings that change the result.
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub gain_db: f32,
    /// -1 (left) ..= +1 (right).
    #[serde(default)]
    pub pan: f32,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(default)]
    pub clips: Vec<Clip>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Clip {
    pub id: String,
    pub asset_id: String,
    /// Position on the timeline, in frames at the project sample rate.
    pub start: u64,
    /// First frame of the asset to use, in frames at the asset's own rate.
    #[serde(default)]
    pub source_offset: u64,
    /// Number of asset frames to use.
    pub length: u64,
    #[serde(default)]
    pub gain_db: f32,
    /// Linear fades, in frames at the project sample rate.
    #[serde(default)]
    pub fade_in: u64,
    #[serde(default)]
    pub fade_out: u64,
}

fn yes() -> bool {
    true
}

fn default_decoder() -> String {
    Backend::Symphonia.name().to_string()
}

impl Project {
    pub fn asset(&self, id: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.id == id)
    }
}

/// How a project was loaded when the main manifest was unusable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    None,
    FromBackup,
    FromAutosave(String),
}

pub struct ImportOutcome {
    pub asset: Asset,
    pub stats: AudioStats,
    /// The same file was already in the project; nothing was copied.
    pub deduplicated: bool,
    /// Packets the decoder had to skip. Non-zero means a damaged file.
    pub decode_errors: u64,
    /// Stats came from the cache rather than a fresh analysis.
    pub from_cache: bool,
}

pub struct ProjectDir {
    pub root: PathBuf,
    pub project: Project,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

impl ProjectDir {
    pub fn create(root: &Path, name: &str, sample_rate: u32) -> Result<Self> {
        if root.join(MANIFEST).exists() {
            return Err(Error::Project(format!("{} already contains a project", root.display())));
        }
        for sub in ["assets", "cache", "autosave"] {
            fs::create_dir_all(root.join(sub))?;
        }
        let now = now_ms();
        let dir = ProjectDir {
            root: root.to_path_buf(),
            project: Project {
                format: FORMAT_NAME.into(),
                format_version: FORMAT_VERSION,
                id: new_id(),
                name: name.to_string(),
                created_ms: now,
                modified_ms: now,
                sample_rate,
                assets: Vec::new(),
                tracks: Vec::new(),
                lyrics: None,
                extra: BTreeMap::new(),
            },
        };
        dir.write_manifest(&root.join(MANIFEST))?;
        Ok(dir)
    }

    /// Open a project. If `project.json` is missing or corrupt, fall back to
    /// the backup and then to autosave snapshots, newest first, and say so.
    /// One that is there but cannot be read now (another program holds it)
    /// is neither: the older state would be saved over it.
    pub fn open(root: &Path) -> Result<(Self, Recovery)> {
        Self::open_or(root, false)
    }

    /// [`ProjectDir::open`] for a list of songs, where one whose file is in
    /// use shows its state before. Only to look at, never to be saved.
    pub fn peek(root: &Path) -> Result<Self> {
        Self::open_or(root, true).map(|(dir, _)| dir)
    }

    fn open_or(root: &Path, older: bool) -> Result<(Self, Recovery)> {
        let mut candidates = vec![
            (root.join(MANIFEST), Recovery::None),
            (root.join(BACKUP), Recovery::FromBackup),
        ];
        let mut snapshots = list_autosaves(root);
        snapshots.reverse();
        for p in snapshots {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            candidates.push((p, Recovery::FromAutosave(name)));
        }
        let mut first_error = None;
        for (path, recovery) in candidates {
            match load_manifest(&path) {
                Ok(project) => {
                    return Ok((ProjectDir { root: root.to_path_buf(), project }, recovery));
                }
                // A manifest from a newer app version is not corruption;
                // never silently replace it with an older snapshot.
                Err(e @ Error::Project(_)) if recovery == Recovery::None => return Err(e),
                Err(Error::Io(e)) if !older && recovery == Recovery::None && e.kind() != ErrorKind::NotFound => return Err(e.into()),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        Err(Error::Project(format!(
            "no readable manifest in {}: {}",
            root.display(),
            first_error.map(|e| e.to_string()).unwrap_or_default()
        )))
    }

    /// Atomically replace the manifest, keeping the previous one as a backup.
    pub fn save(&mut self) -> Result<()> {
        self.project.modified_ms = now_ms();
        let main = self.root.join(MANIFEST);
        let tmp = self.root.join("project.json.tmp");
        self.write_manifest(&tmp)?;
        if load_manifest(&main).is_ok() {
            // Only the copy of the state before is in use: the newest one
            // is stored all the same.
            if let Some(e) = patiently(|| fs::copy(&main, self.root.join(BACKUP))).err().filter(|e| !in_use(e)) {
                return Err(e.into());
            }
        }
        patiently(|| fs::rename(&tmp, &main))?;
        Ok(())
    }

    /// Write a timestamped snapshot without touching the main manifest.
    pub fn autosave(&self) -> Result<PathBuf> {
        let dir = self.root.join("autosave");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("project.{:014}.json", now_ms()));
        self.write_manifest(&path)?;
        let snapshots = list_autosaves(&self.root);
        if snapshots.len() > AUTOSAVE_KEEP {
            for old in &snapshots[..snapshots.len() - AUTOSAVE_KEEP] {
                let _ = fs::remove_file(old);
            }
        }
        Ok(path)
    }

    fn write_manifest(&self, path: &Path) -> Result<()> {
        let json = serde_json::to_vec_pretty(&self.project)?;
        let mut file = fs::File::create(path)?;
        file.write_all(&json)?;
        file.sync_all()?;
        Ok(())
    }

    /// The file of an asset, always inside the project folder. A project
    /// file can come from anyone: a path that could lead out of the folder
    /// (`..`, a drive, a root, a stream, a device name) gives a path inside
    /// it that does not exist, so the asset reads as missing and deleting
    /// it deletes nothing.
    pub fn asset_path(&self, asset: &Asset) -> PathBuf {
        match ams_core::integrity::safe_relative(&asset.path) {
            Some(rel) => self.root.join(rel),
            None => self.root.join(REFUSED_ASSET),
        }
    }

    /// Assets whose path could lead out of the project folder: they are
    /// treated as missing (see [`ProjectDir::asset_path`]).
    pub fn unsafe_assets(&self) -> Vec<&Asset> {
        self.project.assets.iter().filter(|a| ams_core::integrity::safe_relative(&a.path).is_none()).collect()
    }

    /// Copy a media file into the project, verify it decodes, measure it and
    /// cache the results. The source file is only read.
    pub fn import(&mut self, source: &Path, kind: AssetKind) -> Result<ImportOutcome> {
        // Refuse undecodable input before copying anything.
        let reader = MediaReader::open(source)?;
        let media = reader.info().clone();
        let decoder = reader.backend().name().to_string();
        let timing_exact = reader.timing_exact();
        drop(reader);

        let assets_dir = self.root.join("assets");
        fs::create_dir_all(&assets_dir)?;
        let tmp = assets_dir.join(format!(".import-{}", new_id()));
        let id = match copy_and_hash(source, &tmp) {
            Ok(id) => id,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        };
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .filter(|e| !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or_else(|| "bin".into());
        let rel = format!("assets/{}.{}", &id[..32], ext);

        let existing = self.project.assets.iter().find(|a| a.id == id).cloned();
        let deduplicated = existing.is_some();
        let asset = match existing {
            Some(asset) => {
                fs::remove_file(&tmp)?;
                asset
            }
            None => {
                let dest = self.root.join(&rel);
                if dest.exists() {
                    fs::remove_file(&tmp)?;
                } else {
                    // Just written: a virus scanner may be reading it.
                    if let Err(e) = patiently(|| fs::rename(&tmp, &dest)) {
                        let _ = fs::remove_file(&tmp);
                        return Err(e.into());
                    }
                }
                let asset = Asset {
                    id: id.clone(),
                    original_name: source
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    path: rel,
                    kind,
                    media,
                    decoder,
                    timing_exact,
                    added_ms: now_ms(),
                    rights_acknowledged: false,
                    derived: None,
                };
                self.project.assets.push(asset.clone());
                asset
            }
        };
        let (stats, decode_errors, from_cache) = self.stats(&asset)?;
        Ok(ImportOutcome { asset, stats, deduplicated, decode_errors, from_cache })
    }

    fn cache_dir(&self, asset: &Asset) -> PathBuf {
        // Imported assets normally have a BLAKE3 hex id. Projects can
        // also contain legacy, truncated or non-ASCII ids. Never use an
        // unchecked id as a path or slice across a UTF-8 character.
        self.root.join("cache").join(cache_key(&asset.id))
    }

    /// A cached analysis of `asset`, if one made by the same analyzer
    /// version is stored.
    pub fn cached_analysis<T: serde::de::DeserializeOwned>(&self, asset: &Asset, analyzer: &str, version: u32) -> Option<Analysis<T>> {
        let path = self.cache_dir(asset).join(format!("{analyzer}.v{version}.json"));
        let cached: Analysis<T> = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        (cached.analyzer == analyzer && cached.analyzer_version == version).then_some(cached)
    }

    /// Store an analysis result in the regenerable cache.
    pub fn store_analysis<T: Serialize>(&self, asset: &Asset, analysis: &Analysis<T>) -> Result<()> {
        let dir = self.cache_dir(asset);
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.v{}.json", analysis.analyzer, analysis.analyzer_version));
        fs::write(path, serde_json::to_vec(analysis)?)?;
        Ok(())
    }

    /// Open an asset for reading. This is the one way the rest of the app
    /// reads project audio: whatever the original format, the reader it
    /// returns seeks cheaply and sample-accurately.
    pub fn open_asset(&self, asset: &Asset) -> Result<MediaReader> {
        if asset.decoder == Backend::Ffmpeg.name() {
            let (proxy, _) = self.ensure_decoded_copy(asset)?;
            MediaReader::open(&proxy)
        } else {
            MediaReader::open(&self.asset_path(asset))
        }
    }

    /// Assets only FFmpeg can read are decoded once to a 32-bit float WAV in
    /// the cache, so playback and rendering never spawn a process per read
    /// or re-decode from the start to seek. The original stays in `assets/`;
    /// the copy is rebuilt on demand if the cache is cleared. Returns the
    /// path and, when the copy was built by this call, the decoder's error
    /// count.
    fn ensure_decoded_copy(&self, asset: &Asset) -> Result<(PathBuf, Option<u64>)> {
        let dir = self.cache_dir(asset);
        let proxy = dir.join("decoded.v1.wav");
        if proxy.exists() {
            return Ok((proxy, None));
        }
        fs::create_dir_all(&dir)?;
        let mut reader = MediaReader::open(&self.asset_path(asset))?;
        let info = reader.info().clone();
        let enc = |e: hound::Error| Error::Encode(e.to_string());
        let tmp = dir.join(format!(".decoded-{}.tmp", new_id()));
        let result = (|| -> Result<u64> {
            let mut writer = hound::WavWriter::create(
                &tmp,
                hound::WavSpec {
                    channels: info.channels,
                    sample_rate: info.sample_rate,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )
            .map_err(enc)?;
            while let Some(chunk) = reader.next_chunk()? {
                for &s in chunk {
                    writer.write_sample(s).map_err(enc)?;
                }
            }
            writer.finalize().map_err(enc)?;
            Ok(reader.decode_errors())
        })();
        match result {
            Ok(errors) => {
                patiently(|| fs::rename(&tmp, &proxy))?;
                Ok((proxy, Some(errors)))
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    /// Signal statistics for an asset, from cache when a result produced by
    /// the same analyzer version exists. Returns `(stats, decode_errors,
    /// from_cache)`; decode errors are only known on a fresh analysis.
    pub fn stats(&self, asset: &Asset) -> Result<(AudioStats, u64, bool)> {
        let dir = self.cache_dir(asset);
        let stats_path = dir.join(format!("stats.v{STATS_VERSION}.json"));
        let peaks_path = dir.join(format!("peaks.v{STATS_VERSION}.bin"));
        if peaks_path.exists() {
            if let Ok(bytes) = fs::read(&stats_path) {
                if let Ok(cached) = serde_json::from_slice::<Analysis<AudioStats>>(&bytes) {
                    if cached.analyzer == STATS_ANALYZER && cached.analyzer_version == STATS_VERSION {
                        return Ok((cached.data, 0, true));
                    }
                }
            }
        }
        let build_errors = if asset.decoder == Backend::Ffmpeg.name() {
            self.ensure_decoded_copy(asset)?.1.unwrap_or(0)
        } else {
            0
        };
        let mut reader = self.open_asset(asset)?;
        let info = reader.info().clone();
        let mut analyzer = Analyzer::new(info.sample_rate, info.channels as usize)?;
        while let Some(chunk) = reader.next_chunk()? {
            analyzer.push(chunk)?;
        }
        let decode_errors = build_errors + reader.decode_errors();
        let (stats, peaks) = analyzer.finish();
        fs::create_dir_all(&dir)?;
        fs::write(&peaks_path, peaks.to_bytes())?;
        let envelope = Analysis {
            analyzer: STATS_ANALYZER.to_string(),
            analyzer_version: STATS_VERSION,
            provenance: Provenance::Measured,
            confidence: None,
            data: stats.clone(),
        };
        fs::write(&stats_path, serde_json::to_vec_pretty(&envelope)?)?;
        Ok((stats, decode_errors, false))
    }

    /// Waveform overview for an asset (computed on demand if not cached).
    pub fn peaks(&self, asset: &Asset) -> Result<Peaks> {
        let path = self.cache_dir(asset).join(format!("peaks.v{STATS_VERSION}.bin"));
        if !path.exists() {
            self.stats(asset)?;
        }
        Peaks::from_bytes(&fs::read(path)?)
    }

    /// Store a file produced by processing another asset. It inherits the
    /// source's rights status: a stem of a song is still that song.
    pub fn add_derived(&mut self, file: &Path, derivation: Derivation) -> Result<ImportOutcome> {
        let rights = self.project.asset(&derivation.from).map_or(false, |a| a.rights_acknowledged);
        let mut outcome = self.import(file, AssetKind::Derived)?;
        // A no-op correction can be byte-for-byte identical to the
        // recording. Never turn its source into a disposable cache entry.
        if outcome.deduplicated && outcome.asset.kind != AssetKind::Derived {
            return Ok(outcome);
        }
        if let Some(asset) = self.project.assets.iter_mut().find(|a| a.id == outcome.asset.id) {
            asset.kind = AssetKind::Derived;
            asset.rights_acknowledged = rights;
            asset.derived = Some(derivation);
            outcome.asset = asset.clone();
        }
        Ok(outcome)
    }

    /// A previously stored result of the same processing, if there is one.
    pub fn find_derived(&self, wanted: &Derivation) -> Option<&Asset> {
        self.project
            .assets
            .iter()
            .find(|a| a.derived.as_ref() == Some(wanted) && self.asset_path(a).exists())
    }

    /// Add a track holding one clip that plays the whole asset from `start`.
    pub fn add_track_for_asset(&mut self, asset: &Asset, frames: u64, name: &str, start: u64) -> String {
        let id = new_id();
        self.project.tracks.push(Track {
            id: id.clone(),
            name: name.to_string(),
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
            clips: vec![Clip {
                id: new_id(),
                asset_id: asset.id.clone(),
                start,
                source_offset: 0,
                length: frames,
                gain_db: 0.0,
                fade_in: 0,
                fade_out: 0,
            }],
        });
        id
    }
}

fn load_manifest(path: &Path) -> Result<Project> {
    let bytes = patiently(|| fs::read(path))?;
    let project: Project = serde_json::from_slice(&bytes)?;
    if project.format != FORMAT_NAME {
        return Err(Error::Project(format!("{} is not an Sonatina project", path.display())));
    }
    if project.format_version > FORMAT_VERSION {
        return Err(Error::Project(format!(
            "project format v{} is newer than this build supports (v{FORMAT_VERSION})",
            project.format_version
        )));
    }
    Ok(project)
}

fn list_autosaves(root: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(root.join("autosave"))
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().map_or(false, |e| e == "json"))
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

fn copy_and_hash(source: &Path, dest: &Path) -> Result<String> {
    let mut input = fs::File::open(source)?;
    let mut output = fs::File::create(dest)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    output.sync_all()?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn cache_key(id: &str) -> String {
    if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
        id[..32].to_owned()
    } else {
        blake3::hash(id.as_bytes()).to_hex()[..32].to_owned()
    }
}

#[test]
fn cache_keys_are_single_components_even_for_legacy_ids() {
    let digest = "f".repeat(64);
    assert_eq!(cache_key(&digest), &digest[..32]);
    for bad in ["vocals", "../outside", &"歌词".repeat(12), "", &"../".repeat(24)] {
        let key = cache_key(bad);
        assert!(key.len() == 32 && key.bytes().all(|c| c.is_ascii_hexdigit()));
    }
}

/// A virus scanner or a sync program may hold `project.json` just when the
/// song is opened. What the backup says is older: taken for the song, the
/// next save would put it over the newest recording.
#[cfg(windows)]
#[test]
fn a_busy_project_file_is_never_replaced_by_its_backup() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let mut dir = ProjectDir::create(tmp.path(), "first", 48_000).unwrap();
    dir.save().unwrap();
    dir.project.name = "newest".into();
    dir.save().unwrap();
    let main = tmp.path().join(MANIFEST);
    let held = || fs::OpenOptions::new().read(true).share_mode(0).open(&main).unwrap();
    // For a moment: waited for.
    let hold = held();
    let waiting = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(120));
        drop(hold);
    });
    assert_eq!(ProjectDir::open(tmp.path()).map(|(d, r)| (d.project.name, r)).unwrap(), ("newest".into(), Recovery::None));
    waiting.join().unwrap();
    // For longer: said, not worked around.
    let hold = held();
    let opened = ProjectDir::open(tmp.path());
    assert!(matches!(opened, Err(Error::Io(_))), "{:?}", opened.map(|(d, r)| (d.project.name, r)));
    // The library still lists it.
    assert_eq!(ProjectDir::peek(tmp.path()).unwrap().project.name, "first");
    drop(hold);
    // The same when saving: a moment is waited for.
    let hold = held();
    let waiting = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(120));
        drop(hold);
    });
    dir.project.name = "newer still".into();
    dir.save().unwrap();
    waiting.join().unwrap();
    assert_eq!(ProjectDir::open(tmp.path()).unwrap().0.project.name, "newer still");
}
