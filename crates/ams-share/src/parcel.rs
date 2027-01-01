//! A song as it travels: what is sent of its folder, and how a folder that
//! came from somebody else is checked before it becomes a song.

use crate::wire::broken;
use ams_core::integrity::{fold, safe_relative};
use ams_project::{AssetKind, ProjectDir};
use ams_sing::session;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MANIFEST: &str = "project.json";
const LONGEST_MANIFEST: u64 = 8 << 20;
const LARGEST_SONG: u64 = 4 << 30;
const MOST_FILES: usize = 256;
/// Notes in the project that are about the song, not about its singer.
const STAYS: [&str; 1] = [session::PAIR];

/// What the other side is told of a song before it decides.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    pub bytes: u64,
    /// Vocals and accompaniment are there: it can be sung at once.
    pub separated: bool,
    /// The sender's recording comes with it.
    pub sung: bool,
    /// Checksum of the original, to say which songs are there already.
    pub mark: String,
}

enum Content {
    Text(Vec<u8>),
    File(PathBuf),
}

/// A song ready to be sent.
pub(crate) struct Parcel {
    pub label: Label,
    pub files: Vec<(String, u64)>,
    contents: Vec<Content>,
}

fn sound(e: ams_core::Error) -> io::Error {
    match e {
        ams_core::Error::Io(e) => e,
        e => broken(&e.to_string()),
    }
}

/// Names come from other people's devices: one line, no signs that turn the
/// writing direction, not too long.
pub(crate) fn clean(name: &str, most: usize) -> String {
    let plain: String = name.chars().filter(|c| !c.is_control() && !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2028}' | '\u{2029}' | '\u{2066}'..='\u{2069}' | '\u{feff}')).take(most).collect();
    plain.trim().to_owned()
}

impl Parcel {
    /// Without `takes` only the song itself goes: the original, its two
    /// parts, the lyrics. The recording, what was made of it and how it was
    /// mixed stay here.
    pub fn of(folder: &Path, takes: bool) -> io::Result<Parcel> {
        let mut dir = ProjectDir::peek(folder).map_err(sound)?;
        let parts = session::find_parts(&dir);
        let original = parts.as_ref().map(|p| p.source.id.clone())
            .or_else(|| dir.project.assets.iter().find(|a| a.kind == AssetKind::Imported).map(|a| a.id.clone()))
            .ok_or_else(|| broken("the song has no original"))?;
        if !takes {
            let keep: BTreeSet<String> = parts.iter().flat_map(|p| [p.vocals.id.clone(), p.accompaniment.id.clone()]).chain([original.clone()]).collect();
            dir.project.assets.retain(|a| keep.contains(&a.id));
            dir.project.extra.retain(|name, _| STAYS.contains(&name.as_str()));
        }
        // Another key is made again where it is wanted.
        dir.project.assets.retain(|a| a.derived.as_ref().is_none_or(|d| d.process != "key-change"));
        let mut files = Vec::new();
        let mut contents = Vec::new();
        let there: Vec<Option<u64>> = dir.project.assets.iter().map(|a| std::fs::metadata(dir.asset_path(a)).ok().filter(|m| m.is_file()).map(|m| m.len())).collect();
        let mut there = there.into_iter();
        let root = dir.root.clone();
        dir.project.assets.retain(|a| {
            let size = there.next().flatten();
            if let (Some(size), Some(path)) = (size, safe_relative(&a.path)) {
                files.push((a.path.clone(), size));
                contents.push(Content::File(root.join(path)));
            }
            size.is_some()
        });
        let assets = &dir.project.assets;
        if !assets.iter().any(|a| a.id == original) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "the original is missing"));
        }
        dir.project.tracks.retain(|t| t.clips.iter().all(|c| assets.iter().any(|a| a.id == c.asset_id)));
        let manifest = serde_json::to_vec(&dir.project)?;
        files.insert(0, (MANIFEST.into(), manifest.len() as u64));
        contents.insert(0, Content::Text(manifest));
        let label = Label {
            name: clean(&dir.project.name, 200),
            bytes: files.iter().map(|f| f.1).sum(),
            separated: parts.is_some(),
            sung: dir.project.assets.iter().any(|a| a.kind == AssetKind::Recording),
            mark: original,
        };
        check(&files)?;
        Ok(Parcel { label, files, contents })
    }

    pub fn read(&self, file: usize) -> io::Result<Box<dyn Read + Send>> {
        Ok(match &self.contents[file] {
            Content::Text(text) => Box::new(io::Cursor::new(text.clone())),
            Content::File(path) => Box::new(File::open(path)?),
        })
    }
}

/// Only the song's file and sound files beside it, by names that stay in the
/// folder on every system.
fn check(files: &[(String, u64)]) -> io::Result<()> {
    let mut names = BTreeSet::new();
    let sound = |path: &str| path.strip_prefix("assets/").is_some_and(|n| !n.is_empty() && n.len() <= 200 && !n.starts_with('.') && !n.contains(['/', '\\']) && safe_relative(path).is_some());
    let fine = files.len() <= MOST_FILES
        && files.first().is_some_and(|(name, size)| name == MANIFEST && *size <= LONGEST_MANIFEST)
        && files[1..].iter().all(|(name, _)| sound(name))
        && files.iter().all(|(name, _)| names.insert(fold(name)))
        && files.iter().try_fold(0u64, |sum, f| sum.checked_add(f.1)).is_some_and(|sum| sum <= LARGEST_SONG);
    if fine { Ok(()) } else { Err(broken("not a song")) }
}

/// What an app that was ended while it received has left in the library.
/// Another one may be receiving there now, so only what is an hour old goes.
pub(crate) fn sweep(library: &Path) {
    let old = |path: &Path| path.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 3600);
    for entry in std::fs::read_dir(library).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = entry.file_name().to_str().is_some_and(|n| n.starts_with(STAGING)) && entry.file_type().is_ok_and(|t| t.is_dir());
        if ours && old(&path) && (old(&path.join("assets")) || !path.join("assets").exists()) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}
const STAGING: &str = ".receive-";

/// A song on its way in, in a folder of its own that is no song yet.
pub(crate) struct Unpacking {
    library: PathBuf,
    staging: tempfile::TempDir,
    files: Vec<(String, u64)>,
    /// The file being written, what is still missing of it, its checksum.
    now: Option<(File, u64, blake3::Hasher)>,
    sums: Vec<String>,
}

impl Unpacking {
    pub fn new(library: &Path, files: Vec<(String, u64)>) -> io::Result<Self> {
        check(&files)?;
        std::fs::create_dir_all(library)?;
        let needs = files.iter().map(|f| f.1).sum::<u64>() + (64 << 20);
        if ams_core::integrity::free_space(library).is_some_and(|free| free < needs) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let staging = tempfile::Builder::new().prefix(STAGING).tempdir_in(library)?;
        std::fs::create_dir(staging.path().join("assets"))?;
        let mut new = Unpacking { library: library.into(), staging, files, now: None, sums: Vec::new() };
        new.advance()?;
        Ok(new)
    }

    /// On to the next file; empty ones are done at once.
    fn advance(&mut self) -> io::Result<()> {
        while self.now.as_ref().is_none_or(|n| n.1 == 0) {
            if let Some((file, _, sum)) = self.now.take() {
                file.sync_all()?;
                self.sums.push(sum.finalize().to_hex().to_string());
            }
            let Some((name, size)) = self.files.get(self.sums.len()) else { return Ok(()) };
            let path = self.staging.path().join(safe_relative(name).ok_or_else(|| broken("not a song"))?);
            self.now = Some((File::create_new(path)?, *size, blake3::Hasher::new()));
        }
        Ok(())
    }

    /// The files follow each other without a gap.
    pub fn write(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let (file, missing, sum) = self.now.as_mut().ok_or_else(|| broken("more than was announced"))?;
            let n = bytes.len().min((*missing).min(usize::MAX as u64) as usize);
            file.write_all(&bytes[..n])?;
            sum.update(&bytes[..n]);
            *missing -= n as u64;
            bytes = &bytes[n..];
            self.advance()?;
        }
        Ok(())
    }

    /// Everything has come: look it over and put it among the songs. Gives
    /// the folder and the name.
    pub fn finish(self) -> io::Result<(PathBuf, String)> {
        if self.now.is_some() || self.sums.len() != self.files.len() {
            return Err(broken("less than was announced"));
        }
        let (mut dir, _) = ProjectDir::open(self.staging.path()).map_err(sound)?;
        let project = &mut dir.project;
        let fine = (8_000..=384_000).contains(&project.sample_rate)
            && !project.assets.is_empty()
            && project.tracks.len() <= 256
            && project.tracks.iter().all(|t| t.clips.len() <= 4096)
            && project.lyrics.as_ref().is_none_or(|l| l.lines.len() <= 5000 && l.lines.iter().all(|l| l.text.len() <= 4000))
            // An asset is what its checksum says, and one that came along.
            && project.assets.iter().all(|a| self.files.iter().position(|(name, _)| *name == a.path).is_some_and(|i| a.id.len() != 64 || self.sums[i] == a.id));
        if !fine {
            return Err(broken("not a song"));
        }
        project.name = Some(clean(&project.name, 200)).filter(|n| !n.is_empty()).unwrap_or_else(|| "Song".into());
        project.id = ams_project::new_id();
        let name = project.name.clone();
        dir.save().map_err(sound)?;
        drop(dir);
        let folder = free_folder(&self.library, &name);
        let _ = std::fs::remove_file(self.staging.path().join("project.json.bak"));
        ams_core::integrity::patiently(|| std::fs::rename(self.staging.path(), &folder))?;
        Ok((folder, name))
    }
}

fn free_folder(library: &Path, name: &str) -> PathBuf {
    let mut plain: String = name.chars().map(|c| if r#"/\:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    while plain.len() > 180 {
        plain.pop();
    }
    let plain = plain.trim().trim_matches('.').trim();
    let plain = if plain.is_empty() { "Song" } else { plain };
    (1..).map(|n| library.join(if n == 1 { format!("{plain}.amsproj") } else { format!("{plain} ({n}).amsproj") })).find(|p| !p.exists()).unwrap()
}

/// Checksums of the originals in `library`.
pub(crate) fn marks(library: &Path) -> BTreeSet<String> {
    let folders = std::fs::read_dir(library).into_iter().flatten().filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "amsproj") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')));
    folders.filter_map(|p| ProjectDir::peek(&p).ok()).flat_map(|d| d.project.assets.into_iter().filter(|a| a.kind == AssetKind::Imported).map(|a| a.id)).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ams_core::AudioBuffer;
    use ams_media::BitDepth;

    fn wav(path: &Path, hz: f32) {
        let samples = (0..96_000).map(|i| 0.3 * (i as f32 / 48_000.0 * hz * std::f32::consts::TAU).sin()).collect();
        ams_media::write_wav(path, &AudioBuffer { sample_rate: 48_000, channels: 1, samples }, BitDepth::I16, false).unwrap();
    }

    /// Two seconds of vocals and accompaniment, a line of lyrics, a recording.
    pub(crate) fn song(library: &Path, name: &str) -> PathBuf {
        let folder = library.join(format!("{name}.amsproj"));
        let tmp = tempfile::tempdir().unwrap();
        let (voice, music) = (tmp.path().join("v.wav"), tmp.path().join("a.wav"));
        wav(&voice, 440.0);
        wav(&music, 220.0);
        let mut dir = ProjectDir::create(&folder, name, 48_000).unwrap();
        session::prepare_pair(&mut dir, &voice, &music).unwrap();
        dir.project.lyrics = Some(ams_sing::lyrics::parse_lrc("[00:00.10]夜航\n", "text").unwrap());
        dir.project.extra.insert("karaoke".into(), serde_json::json!({ "key": 2 }));
        let take: Vec<f32> = (0..48_000).map(|i| 0.2 * (i as f32 / 48_000.0 * 441.0 * std::f32::consts::TAU).sin()).collect();
        session::store_take(&mut dir, &take, 48_000, 0.0, 0.0).unwrap();
        dir.save().unwrap();
        folder
    }

    pub(crate) fn carry(parcel: &Parcel, library: &Path) -> io::Result<(PathBuf, String)> {
        let mut to = Unpacking::new(library, parcel.files.clone())?;
        for i in 0..parcel.files.len() {
            let mut all = Vec::new();
            parcel.read(i)?.read_to_end(&mut all)?;
            // As it comes over the network: in pieces that know no files.
            for part in all.chunks(7001) {
                to.write(part)?;
            }
        }
        to.finish()
    }

    #[test]
    fn a_song_arrives_whole_and_the_recording_only_if_it_was_meant_to() {
        let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let folder = song(here.path(), "夜航小调");
        let plain = Parcel::of(&folder, false).unwrap();
        assert!(plain.label.separated && !plain.label.sung);
        let (got, name) = carry(&plain, there.path()).unwrap();
        assert_eq!(name, "夜航小调");
        let dir = ProjectDir::open(&got).unwrap().0;
        assert!(session::find_parts(&dir).is_some());
        assert_eq!(dir.project.lyrics.as_ref().unwrap().lines[0].text, "夜航");
        assert!(!dir.project.extra.contains_key("karaoke"));
        assert!(dir.project.assets.iter().all(|a| a.kind != AssetKind::Recording));
        assert!(dir.project.tracks.iter().all(|t| t.clips.iter().all(|c| dir.project.asset(&c.asset_id).is_some())));
        let with = Parcel::of(&folder, true).unwrap();
        assert!(with.label.sung && with.label.mark == plain.label.mark);
        let second = carry(&with, there.path()).unwrap().0;
        assert_ne!(second, got);
        let dir = ProjectDir::open(&second).unwrap().0;
        assert_eq!(dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording).count(), 1);
        assert_eq!(dir.project.extra["karaoke"]["key"], 2);
        assert!(marks(there.path()).contains(&plain.label.mark));
        // Nothing half done is left beside them.
        assert_eq!(std::fs::read_dir(there.path()).unwrap().count(), 2);
        // What was sent is still there.
        assert!(ProjectDir::open(&folder).unwrap().0.project.extra.contains_key("karaoke"));
    }

    #[test]
    fn names_that_lead_out_of_the_folder_are_refused() {
        let there = tempfile::tempdir().unwrap();
        let list = |name: &str| vec![(MANIFEST.to_string(), 2), (name.to_string(), 2)];
        for bad in ["../x.wav", "assets/../../x.wav", "assets/a/b.wav", "assets\\x.wav", "assets/", "/assets/x.wav", "C:/x.wav", "assets/x.wav:s", "assets/con", "assets/.hidden", "x.wav", "project.json", "assets/a\0.wav"] {
            assert!(Unpacking::new(there.path(), list(bad)).is_err(), "{bad}");
        }
        assert!(Unpacking::new(there.path(), list("assets/x.wav")).is_ok());
        for bad in [vec![], vec![("assets/x.wav".to_string(), 1)], vec![(MANIFEST.into(), LONGEST_MANIFEST + 1)], vec![(MANIFEST.into(), 2), ("assets/x.wav".into(), u64::MAX)],
            vec![(MANIFEST.into(), 2), ("assets/x.wav".into(), 1), ("assets/X.WAV".into(), 1)]] {
            assert!(Unpacking::new(there.path(), bad).is_err());
        }
        assert_eq!(std::fs::read_dir(there.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_song_file_that_lies_is_refused_and_leaves_nothing() {
        let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let folder = song(here.path(), "S");
        let change = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut parcel = Parcel::of(&folder, false).unwrap();
            let Content::Text(text) = &mut parcel.contents[0] else { panic!() };
            let mut json: serde_json::Value = serde_json::from_slice(text).unwrap();
            f(&mut json);
            *text = serde_json::to_vec(&json).unwrap();
            parcel.files[0].1 = text.len() as u64;
            carry(&parcel, there.path())
        };
        assert!(change(&|_| {}).is_ok());
        assert!(change(&|j| j["assets"][0]["path"] = "../../secret.wav".into()).is_err());
        assert!(change(&|j| j["assets"][0]["path"] = "assets/other.wav".into()).is_err());
        assert!(change(&|j| j["assets"][0]["id"] = "0".repeat(64).into()).is_err());
        assert!(change(&|j| j["sample_rate"] = 0.into()).is_err());
        assert!(change(&|j| j["assets"] = serde_json::json!([])).is_err());
        assert!(change(&|j| j["format"] = "other".into()).is_err());
        assert_eq!(std::fs::read_dir(there.path()).unwrap().count(), 1);
        let odd = change(&|j| j["name"] = "../a\u{202e}b\n:c".into()).unwrap();
        assert_eq!(odd.1, "../ab:c");
        assert_eq!(odd.0.parent().unwrap(), there.path());
    }

    #[test]
    fn too_much_or_too_little_is_refused() {
        let there = tempfile::tempdir().unwrap();
        let mut to = Unpacking::new(there.path(), vec![(MANIFEST.into(), 2)]).unwrap();
        assert!(to.write(b"{}x").is_err());
        assert!(Unpacking::new(there.path(), vec![(MANIFEST.into(), 2)]).unwrap().finish().is_err());
    }
}
