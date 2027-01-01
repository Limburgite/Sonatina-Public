//! Stems as files: a finished song split into its parts (vocals, drums,
//! bass and the rest) and written as WAV files into a new folder, ready to
//! be dropped into another program.
//!
//! The files add up to the song. The model's stems on their own do not,
//! quite: some of the song is assigned to no stem. That remainder goes into
//! the last part ("other", or the instrumental of a two-way split), so a
//! producer who rebuilds the mix from the files hears the original rather
//! than the original minus the model's error. The last part is computed at
//! the output rate from the song itself, so the sum is the song (resampled
//! to that rate when it was at another) up to the rounding of the files.
//!
//! The folder appears only when every file in it is complete: the files are
//! written into a hidden working folder beside it, renamed at the end and
//! removed on failure or cancel.

use ams_core::{AudioBuffer, Error, Result};
use ams_dsp::{to_stereo, StreamResampler};
use ams_infer::{Device, ModelPackage, SeparationReport, Separator};
use ams_media::BitDepth;
use ams_project::{Asset, AssetKind, ProjectDir};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How finely to split a song.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// Vocals, drums, bass and everything else.
    Four,
    /// Vocals and everything else.
    Two,
}

impl Split {
    /// The parts in the order they are written. Every one but the last is a
    /// source of the model; the last is the rest of the song.
    pub fn parts(self) -> &'static [&'static str] {
        match self {
            Split::Four => &["vocals", "drums", "bass", "other"],
            Split::Two => &["vocals", "accompaniment"],
        }
    }

    /// The parts taken from the separation (all but the last).
    pub fn separated(self) -> &'static [&'static str] {
        let parts = self.parts();
        &parts[..parts.len() - 1]
    }
}

/// What the files are written as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavFormat {
    pub sample_rate: u32,
    /// 16/24-bit integer or 32-bit float. A part that would clip as integer is
    /// written as float instead.
    pub depth: BitDepth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Model segments finished out of the total.
    Separating { done: usize, total: usize },
    /// Files finished out of the total.
    Writing { done: usize, total: usize },
}

/// Where the separated parts come from.
pub enum Parts<'a> {
    /// Run the separation model on the song.
    Model { package: &'a ModelPackage, device: Device, threads: usize },
    /// Already separated (stored in a project): every part of the split but
    /// the last, by name, stereo at any sample rate.
    Stored(Vec<(String, AudioBuffer)>),
}

#[derive(Clone, Debug)]
pub struct StemFile {
    /// Which part: `vocals`, `drums`, `bass`, `other` or `accompaniment`.
    pub part: String,
    pub path: PathBuf,
    /// Sample peak; `None` for digital silence.
    pub peak_dbfs: Option<f64>,
    /// Written as 32-bit float: asked for, or the part exceeds full scale
    /// and would have clipped as integer.
    pub float: bool,
}

#[derive(Clone, Debug)]
pub struct Exported {
    pub folder: PathBuf,
    pub files: Vec<StemFile>,
    pub format: WavFormat,
    pub secs: f64,
    /// `None` when stored parts were used and the model did not run.
    pub report: Option<SeparationReport>,
    /// Level of what the model assigned to none of its stems, relative to
    /// the song, in dB: what the last part holds beyond the model's own
    /// version of it. `None` when the model did not run, or the song is
    /// silent.
    pub unassigned_db: Option<f64>,
}

/// Longest title kept in a file or folder name, in characters: the full
/// path has to stay well inside what Windows programs handle.
pub const TITLE_CHARS: usize = 60;

/// Prefix of the working folder an export is written into before it is
/// renamed; the process id and a unique id follow. The folder is hidden, but
/// someone who shows hidden files sees it, so it says which program it
/// belongs to. A song title never starts with a dot after [`safe_name`].
const WORK_PREFIX: &str = ".Sonatina-stems-";

/// A working folder left by a run that never finished (the program was
/// killed or the computer went off) is removed when the next export into
/// the same folder starts: at once when the process that made it has ended,
/// otherwise once it is older than this. The folder only exists while the
/// files are written, after separation, which takes seconds to a minute
/// even for the longest song, so another Sonatina writing into the same
/// folder right now is never touched.
const STALE_AFTER: Duration = Duration::from_secs(30 * 60);

/// `text` as a file or folder name that Windows (and every other system)
/// accepts: characters it refuses become `_`; no leading or trailing dots
/// and spaces; at most `max_chars` characters; never a device name such as
/// `CON` or `NUL` (which Windows reserves even with an extension). Empty
/// results become `fallback`.
pub fn safe_name(text: &str, max_chars: usize, fallback: &str) -> String {
    let cleaned: String = text.chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { '_' } else { c }).collect();
    let trimmed = |s: &str| s.trim_matches(|c: char| c.is_whitespace() || c == '.').to_string();
    let mut name = trimmed(&cleaned);
    if name.chars().count() > max_chars {
        name = trimmed(&name.chars().take(max_chars).collect::<String>());
    }
    if name.is_empty() {
        return if fallback.is_empty() { "_".into() } else { safe_name(fallback, max_chars.max(1), "") };
    }
    let base = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |prefix: &str| {
        base.strip_prefix(prefix).map_or(false, |n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
    };
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT") {
        name.insert(0, '_');
    }
    name
}

/// `name` in `parent`, or `name (2)`, `name (3)`… when that is taken.
/// Names are compared the way Windows does, ignoring case.
pub fn unused_folder(parent: &Path, name: &str) -> PathBuf {
    let taken = |candidate: &str| {
        let wanted = candidate.to_lowercase();
        parent.join(candidate).exists()
            || std::fs::read_dir(parent).map_or(false, |rd| rd.filter_map(|e| e.ok()).any(|e| e.file_name().to_string_lossy().to_lowercase() == wanted))
    };
    for n in 1.. {
        let candidate = if n == 1 { name.to_string() } else { format!("{name} ({n})") };
        if !taken(&candidate) {
            return parent.join(candidate);
        }
    }
    unreachable!()
}

/// The parts of `split` (all but the last) that were already separated
/// from `source` and stored in the project. For two parts that is the vocals
/// the singing screens use; for four, vocals, drums and bass of one
/// four-way separation by one model.
pub fn stored_parts(dir: &ProjectDir, source: &str, split: Split) -> Option<Vec<Asset>> {
    let separations = || {
        dir.project.assets.iter().filter(move |a| {
            a.kind == AssetKind::Derived
                && a.derived.as_ref().map_or(false, |d| d.from == source && d.process == "separation")
                && dir.asset_path(a).exists()
        })
    };
    let layout = |a: &Asset| a.derived.as_ref().and_then(|d| d.params.get("layout").and_then(|l| l.as_str().map(str::to_string)));
    match split {
        Split::Two => separations().find(|a| a.derived.as_ref().map_or(false, |d| d.output == "vocals")).map(|a| vec![a.clone()]),
        Split::Four => {
            let drums = separations().find(|a| a.derived.as_ref().map_or(false, |d| d.output == "drums") && layout(a).as_deref() == Some("all"))?;
            let model = drums.derived.as_ref().map(|d| d.model_sha256.clone()).unwrap_or_default();
            Split::Four
                .separated()
                .iter()
                .map(|part| {
                    separations()
                        .find(|a| {
                            a.derived.as_ref().map_or(false, |d| d.output == *part && d.model_sha256 == model) && layout(a).as_deref() == Some("all")
                        })
                        .cloned()
                })
                .collect()
        }
    }
}

/// Decode a stored asset completely.
pub fn read_asset(dir: &ProjectDir, asset: &Asset) -> Result<AudioBuffer> {
    let mut reader = dir.open_asset(asset)?;
    let info = reader.info().clone();
    let mut samples = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        samples.extend_from_slice(chunk);
    }
    Ok(AudioBuffer { sample_rate: info.sample_rate, channels: info.channels as usize, samples })
}

/// The working folder; removed when dropped unless it was renamed into
/// place.
struct WorkDir(Option<PathBuf>);

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Remove working folders that runs which never finished left in `parent`.
fn clear_stale(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(WORK_PREFIX) else { continue };
        let Some(meta) = entry.metadata().ok().filter(|m| m.is_dir()) else { continue };
        let old = meta.modified().ok().map_or(false, |t| SystemTime::now().duration_since(t).map_or(false, |age| age > STALE_AFTER));
        // A folder of this process may belong to a run under way in another
        // thread; one of another process is left alone while it runs.
        let owner_gone = rest
            .split('-')
            .next()
            .and_then(|pid| pid.parse::<u32>().ok())
            .map_or(false, |pid| pid != std::process::id() && !process_alive(pid));
        if old || owner_gone {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The process `pid` is running (or might be: when that cannot be told, it
/// counts as running).
#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn GetExitCodeProcess(process: isize, code: *mut u32) -> i32;
        fn CloseHandle(handle: isize) -> i32;
        fn GetLastError() -> u32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    // SAFETY: plain Win32 calls; the handle is checked before use and closed.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process == 0 {
            // No such process; anything else (access denied) means it exists.
            return GetLastError() != ERROR_INVALID_PARAMETER;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(process, &mut code);
        CloseHandle(process);
        ok == 0 || code == STILL_ACTIVE
    }
}

#[cfg(not(windows))]
fn process_alive(_pid: u32) -> bool {
    true
}

/// Hide the working folder while it fills, or show it again before it is
/// renamed into place. A leading dot hides nothing on Windows.
#[cfg(windows)]
fn set_hidden(path: &Path, hidden: bool) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn SetFileAttributesW(name: *const u16, attributes: u32) -> i32;
    }
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    let now = std::fs::metadata(path)?.file_attributes() & !FILE_ATTRIBUTE_DIRECTORY;
    let wanted = if hidden { now | FILE_ATTRIBUTE_HIDDEN } else { now & !FILE_ATTRIBUTE_HIDDEN };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path that outlives the call.
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), if wanted == 0 { FILE_ATTRIBUTE_NORMAL } else { wanted }) };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn set_hidden(_path: &Path, _hidden: bool) -> std::io::Result<()> {
    Ok(())
}

/// `audio` as interleaved stereo at `rate`, exactly `frames` long when given
/// (cut or padded with silence: two conversions of the same length can
/// differ by a frame of rounding).
fn stereo_at(audio: &AudioBuffer, rate: u32, frames: Option<usize>) -> Result<Vec<f32>> {
    let mut stereo = Vec::with_capacity(audio.frames() * 2);
    to_stereo(&audio.samples, audio.channels, &mut stereo);
    if audio.sample_rate != rate {
        let mut resampler = StreamResampler::new(audio.sample_rate, rate, 2)?;
        let mut out = Vec::with_capacity((stereo.len() as f64 * rate as f64 / audio.sample_rate as f64) as usize + 64);
        resampler.push(&stereo, &mut out)?;
        resampler.finish(&mut out)?;
        stereo = out;
    }
    if let Some(frames) = frames {
        stereo.resize(frames * 2, 0.0);
    }
    Ok(stereo)
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |m, v| m.max(v.abs()))
}

fn cancelled() -> Error {
    Error::Invalid("cancelled".into())
}

/// Split `song` and write each part as a WAV file into a new folder named
/// `folder_name` in `parent` (`folder_name (2)` and so on when that is
/// taken). `file_name` gives each part's file name without extension.
/// Return `false` from `progress` to cancel: nothing is left behind.
///
/// Memory: the song, its separated parts and two parts at the output rate
/// are held at once; the model itself is released before writing starts.
pub fn export(
    song: &AudioBuffer,
    parts: Parts,
    split: Split,
    format: WavFormat,
    parent: &Path,
    folder_name: &str,
    file_name: impl Fn(&str) -> String,
    mut progress: impl FnMut(Stage) -> bool,
) -> Result<Exported> {
    if song.channels == 0 || song.sample_rate == 0 || format.sample_rate == 0 {
        return Err(Error::Invalid("the song has no channels or sample rate".into()));
    }
    if song.frames() == 0 {
        return Err(Error::Invalid("the song has no audio".into()));
    }
    let names = split.parts();
    let wanted = split.separated();

    // The separated parts, and (when the model runs) its own version of the
    // last part, to measure what it left unassigned.
    let (separated, model_last, report): (Vec<(String, AudioBuffer)>, Option<AudioBuffer>, Option<SeparationReport>) = match parts {
        Parts::Model { package, device, threads } => {
            let sources = &package.manifest.sources;
            if let Some(missing) = wanted.iter().find(|p| !sources.iter().any(|s| s == *p)) {
                return Err(Error::Invalid(format!("model {} has no {missing} output", package.manifest.id)));
            }
            let separating = crate::Separating::begin();
            let mut separator = Separator::load(package, device, threads)?;
            let on_progress = |p: ams_infer::Progress| progress(Stage::Separating { done: p.done, total: p.total });
            let separation = match split {
                // A vocals-only model can still produce a two-part export:
                // the instrumental is the residual of the song and its voice.
                Split::Two if sources.len() > 1 => separator.separate_pair(song, on_progress)?,
                _ => separator.separate(song, on_progress)?,
            };
            drop(separator);
            drop(separating);
            let rate = separation.sample_rate;
            let mut kept = Vec::new();
            let mut rest: Option<Vec<f32>> = None;
            for stem in separation.stems {
                if wanted.contains(&stem.name.as_str()) {
                    kept.push((stem.name, AudioBuffer { sample_rate: rate, channels: 2, samples: stem.samples }));
                } else {
                    match rest.as_mut() {
                        Some(sum) => sum.iter_mut().zip(&stem.samples).for_each(|(a, b)| *a += b),
                        None => rest = Some(stem.samples),
                    }
                }
            }
            kept.sort_by_key(|(name, _)| wanted.iter().position(|w| *w == name.as_str()));
            let model_last = rest.map(|samples| AudioBuffer { sample_rate: rate, channels: 2, samples });
            (kept, model_last, Some(separation.report))
        }
        Parts::Stored(mut stored) => {
            for part in wanted {
                if !stored.iter().any(|(name, _)| name == part) {
                    return Err(Error::Invalid(format!("the stored separation has no {part} part")));
                }
            }
            stored.retain(|(name, _)| wanted.contains(&name.as_str()));
            stored.sort_by_key(|(name, _)| wanted.iter().position(|w| *w == name.as_str()));
            (stored, None, None)
        }
    };

    std::fs::create_dir_all(parent)?;
    clear_stale(parent);
    let work_path = parent.join(format!("{WORK_PREFIX}{}-{}", std::process::id(), ams_project::new_id()));
    std::fs::create_dir(&work_path)?;
    let mut work = WorkDir(Some(work_path.clone()));
    // Hiding is a courtesy; the export works without it.
    let hidden = set_hidden(&work_path, true).is_ok();

    // File names: safe, and different from each other even where two
    // translations came out the same.
    let mut file_names: Vec<String> = Vec::new();
    for part in names {
        let base = safe_name(&file_name(part), TITLE_CHARS + 40, part);
        let mut candidate = base.clone();
        let mut n = 2;
        while file_names.iter().any(|f| f.to_lowercase() == format!("{candidate}.wav").to_lowercase()) {
            candidate = format!("{base} ({n})");
            n += 1;
        }
        file_names.push(format!("{candidate}.wav"));
    }

    let rate = format.sample_rate;
    // The song at the output rate; the parts are taken out of it one by one
    // and what remains is the last part.
    let mut rest = stereo_at(song, rate, None)?;
    let frames = rest.len() / 2;
    let song_energy: f64 = rest.iter().map(|v| (*v as f64).powi(2)).sum();
    let total = names.len();
    let mut files = Vec::with_capacity(total);
    let write = |index: usize, buf: &AudioBuffer, files: &mut Vec<StemFile>| -> Result<()> {
        let top = peak(&buf.samples);
        let float = format.depth == BitDepth::F32 || top > 1.0;
        let path = work_path.join(&file_names[index]);
        ams_media::write_wav(&path, buf, if float { BitDepth::F32 } else { format.depth }, false)?;
        files.push(StemFile { part: names[index].to_string(), path, peak_dbfs: ams_core::lin_to_db(top as f64), float });
        Ok(())
    };
    for (index, (_, audio)) in separated.into_iter().enumerate() {
        if !progress(Stage::Writing { done: index, total }) {
            return Err(cancelled());
        }
        let part = AudioBuffer { sample_rate: rate, channels: 2, samples: stereo_at(&audio, rate, Some(frames))? };
        drop(audio);
        rest.iter_mut().zip(&part.samples).for_each(|(r, p)| *r -= p);
        write(index, &part, &mut files)?;
    }
    if !progress(Stage::Writing { done: total - 1, total }) {
        return Err(cancelled());
    }
    let unassigned_db = match model_last {
        Some(last) if song_energy > 0.0 => {
            let last = stereo_at(&last, rate, Some(frames))?;
            let missed: f64 = rest.iter().zip(&last).map(|(r, l)| ((r - l) as f64).powi(2)).sum();
            Some(if missed > 0.0 { 10.0 * (missed / song_energy).log10() } else { f64::NEG_INFINITY })
        }
        _ => None,
    };
    let rest = AudioBuffer { sample_rate: rate, channels: 2, samples: rest };
    write(total - 1, &rest, &mut files)?;
    drop(rest);
    if !progress(Stage::Writing { done: total, total }) {
        return Err(cancelled());
    }

    // Into place, visible. A folder of the same name may have appeared
    // meanwhile, and a virus scanner may hold a fresh file for a moment.
    if hidden {
        set_hidden(&work_path, false)?;
    }
    let mut tries = 0;
    let folder = loop {
        let target = unused_folder(parent, folder_name);
        match std::fs::rename(&work_path, &target) {
            Ok(()) => break target,
            Err(_) if tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => return Err(e.into()),
        }
    };
    work.0 = None;
    for file in files.iter_mut() {
        if let Some(name) = file.path.file_name().map(|n| n.to_owned()) {
            file.path = folder.join(name);
        }
    }
    Ok(Exported { folder, files, format, secs: frames as f64 / rate as f64, report, unassigned_db })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn awkward_titles_become_safe_names() {
        let safe = |t: &str| safe_name(t, TITLE_CHARS, "song");
        assert_eq!(safe("夜航小调"), "夜航小调");
        assert_eq!(safe("AC/DC: Live? \"Best\" <of> *|*"), "AC_DC_ Live_ _Best_ _of_ ___");
        assert_eq!(safe("  晚风\t吹过  "), "晚风_吹过");
        assert_eq!(safe("line one\nline two"), "line one_line two");
        assert_eq!(safe("The End..."), "The End");
        assert_eq!(safe(".hidden"), "hidden", "never a dot file, never mistaken for a working folder");
        assert_eq!(safe("...  "), "song");
        assert_eq!(safe(""), "song");
        assert_eq!(safe("???"), "___");
        assert_eq!(safe("CON"), "_CON");
        assert_eq!(safe("nul.txt"), "_nul.txt");
        assert_eq!(safe("Com3 "), "_Com3");
        assert_eq!(safe("LPT¹"), "_LPT¹");
        assert_eq!(safe("Console"), "Console");
        assert_eq!(safe("COM10"), "COM10");
        assert_eq!(safe("🎵 夜 🎵"), "🎵 夜 🎵");
        let long = "很长的歌名".repeat(30);
        let cut = safe(&long);
        assert_eq!(cut.chars().count(), TITLE_CHARS);
        assert!(long.starts_with(&cut));
        // Cutting must not leave a trailing dot or space behind.
        let dotted = format!("{}. x", "a".repeat(TITLE_CHARS - 1));
        assert_eq!(safe(&dotted), "a".repeat(TITLE_CHARS - 1));
        // A fallback is made safe too.
        assert_eq!(safe_name("", 10, "a/b"), "a_b");
        assert_eq!(safe_name("", 10, ""), "_");
    }

    #[test]
    fn a_taken_folder_name_gets_a_number() {
        let tmp = std::env::temp_dir().join(format!("sonatina-stems-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Song - Stems")).unwrap();
        assert_eq!(unused_folder(&tmp, "Other - Stems"), tmp.join("Other - Stems"));
        assert_eq!(unused_folder(&tmp, "Song - Stems"), tmp.join("Song - Stems (2)"));
        // Windows sees these as the same name.
        assert_eq!(unused_folder(&tmp, "SONG - STEMS"), tmp.join("SONG - STEMS (2)"));
        std::fs::create_dir_all(tmp.join("Song - Stems (2)")).unwrap();
        assert_eq!(unused_folder(&tmp, "Song - Stems"), tmp.join("Song - Stems (3)"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn leftovers_of_ended_runs_are_cleared() {
        let tmp = std::env::temp_dir().join(format!("sonatina-stems-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let make = |name: String| {
            let dir = tmp.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("Song - vocals.wav"), b"RIFF").unwrap();
            dir
        };
        // No process has this id (Windows ids are multiples of four).
        let ended = make(format!("{WORK_PREFIX}4294967293-a"));
        // This process: perhaps a run in another thread. Process 4 is the
        // system, always running.
        let ours = make(format!("{WORK_PREFIX}{}-b", std::process::id()));
        let running = make(format!("{WORK_PREFIX}4-c"));
        let unnamed = make(format!("{WORK_PREFIX}x"));
        let song = make("Song - Stems".into());
        clear_stale(&tmp);
        assert_eq!(!ended.exists(), cfg!(windows), "an ended run's folder goes at once");
        assert!(ours.exists() && running.exists() && unnamed.exists(), "young folders of running or unknown runs stay");
        assert!(song.join("Song - vocals.wav").exists(), "other folders are never touched");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    #[test]
    fn the_working_folder_can_be_hidden_and_shown() {
        use std::os::windows::fs::MetadataExt;
        let tmp = std::env::temp_dir().join(format!("sonatina-stems-hidden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let attributes = || std::fs::metadata(&tmp).unwrap().file_attributes();
        set_hidden(&tmp, true).unwrap();
        assert_ne!(attributes() & 0x2, 0);
        set_hidden(&tmp, false).unwrap();
        assert_eq!(attributes() & 0x2, 0);
        assert!(std::fs::metadata(&tmp).unwrap().is_dir());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn splits_name_their_parts() {
        assert_eq!(Split::Four.parts(), ["vocals", "drums", "bass", "other"]);
        assert_eq!(Split::Four.separated(), ["vocals", "drums", "bass"]);
        assert_eq!(Split::Two.separated(), ["vocals"]);
    }
}
