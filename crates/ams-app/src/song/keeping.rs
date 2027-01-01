//! What was sung and what was changed by hand is kept, also when a disk is
//! full, a file is in use, or the program ends at a bad moment.
//!
//! - Nothing of the old take goes before the new one is stored ([`Song::replace_take`]).
//! - A recording that cannot be stored in the song is written as a file into
//!   its folder or onto another disk, and one that cannot be written anywhere
//!   stays in memory until it can be.
//! - Edits whose file cannot be read are never written over, and a file that
//!   is behind what is in memory is written as soon as that works.
//! - What an earlier run left half done is cleared away, except a recording.

use super::finish::{replace_edit, usable};
use super::{RawTake, Song};
use crate::env::Settings;
use crate::lang::tr;
use ams_core::integrity::{free_space, patiently, write_whole};
use ams_core::{AudioBuffer, Error, Result};
use ams_project::AssetKind;
use ams_sing::session::NoteEdit;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

/// The notes changed by hand, beside the project.
const EDITS: &str = "note-edits.json";
/// The edits of a take that is being stored, until they are in `EDITS`.
/// Which of the two belongs to the take in the project, its id says: a
/// program that ends between the two steps leaves the right one.
const NEXT_EDITS: &str = "note-edits.next.json";
/// How often what did not work is tried again.
const AGAIN: Duration = Duration::from_secs(3);

/// What of the open song is not safe on the disk yet.
#[derive(Default)]
pub struct Keeping {
    /// The stored edits could not be read.
    unread: bool,
    /// The last change to the edits is not in their file.
    unwritten: bool,
    /// The song has a take whose file could not be read.
    pub(super) take_unread: bool,
    /// Because another program holds it: it is tried again.
    pub(super) take_busy: bool,
    /// Recordings that could not be written anywhere.
    takes: Vec<Homeless>,
    tried: Option<Instant>,
    /// What is to be said about it (true: a problem), until the app has.
    pub said: Option<(bool, String)>,
    /// The only place for recordings that cannot be stored in the song.
    #[cfg(test)]
    pub aside: Option<PathBuf>,
}

/// A recording only in memory.
struct Homeless {
    raw: RawTake,
    /// The key it was sung in; `None`: not a whole take, only to be written
    /// beside the song.
    key: Option<i32>,
    /// The take there was when it was sung.
    replaces: Option<String>,
}

/// A number no other state of the edits has: see [`Song::history`].
pub(super) fn new_history() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

fn edits_text(take: &str, edits: &[NoteEdit]) -> io::Result<Vec<u8>> {
    Ok(serde_json::to_vec_pretty(&serde_json::json!({ "take": take, "edits": edits }))?)
}

/// Gone is what is asked for; that it was not there is no failure.
fn removed(file: &Path) -> io::Result<()> {
    match patiently(|| std::fs::remove_file(file)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

impl Song {
    pub(super) fn edits_file(&self) -> PathBuf {
        self.dir.root.join(EDITS)
    }

    /// The edits live beside the project, with the recording they belong
    /// to (its id is made from its sound): another take never inherits them.
    /// What comes of it is said by the app (`edits_unsaved`).
    pub(super) fn save_edits(&mut self) {
        self.edits_unsaved = None;
        let saved = self.read_late().and_then(|()| self.write_edits());
        self.keeping.unwritten = saved.is_err();
        self.keeping.tried = saved.is_err().then(Instant::now);
        if let Err(e) = saved {
            self.edits_unsaved = Some(tf!("逐音修改没有保存成功：{e}", e = e));
        }
    }

    fn write_edits(&self) -> io::Result<()> {
        match self.take.as_ref().filter(|_| !self.edits.is_empty()) {
            Some(take) => write_whole(&self.edits_file(), &edits_text(&take.asset.id, &self.edits)?)?,
            // Left behind, it would bring back what was taken away.
            None => removed(&self.edits_file())?,
        }
        let _ = std::fs::remove_file(self.dir.root.join(NEXT_EDITS));
        Ok(())
    }

    /// Pick up the stored edits of the take at hand.
    pub(super) fn load_edits(&mut self) {
        self.edits.clear();
        self.history = new_history();
        (self.keeping.unread, self.keeping.unwritten) = (false, false);
        if let Err(e) = self.read_edits(true) {
            self.keeping.unread = true;
            self.edits_unsaved = Some(tf!("逐音修改没有读出来：{e}", e = e));
        }
    }

    /// Edits that could not be read when they were asked for come in under
    /// those made since. The way back of the note editor ends there: a step
    /// before it would take them away again.
    fn read_late(&mut self) -> io::Result<()> {
        if !self.keeping.unread {
            return Ok(());
        }
        let made = std::mem::take(&mut self.edits);
        if let Err(e) = self.read_edits(false) {
            self.edits = made;
            return Err(e);
        }
        self.keeping.unread = false;
        self.history = new_history();
        for edit in made {
            if !self.edits.contains(&edit) {
                replace_edit(&mut self.edits, edit);
            }
        }
        Ok(())
    }

    /// Read the edits of the take at hand. A damaged file is kept under
    /// another name before anything is written in its place, and that is
    /// said. A file that cannot be read, or not be put aside, is an error,
    /// and stays as it is.
    fn read_edits(&mut self, wait: bool) -> io::Result<()> {
        let Some(take) = self.take.as_ref().map(|t| t.asset.id.clone()) else { return Ok(()) };
        for name in [EDITS, NEXT_EDITS] {
            let file = self.dir.root.join(name);
            let bytes = match if wait { patiently(|| std::fs::read(&file)) } else { std::fs::read(&file) } {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let stored = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default();
            if stored["take"].as_str().is_some_and(|id| id != take) {
                continue;
            }
            let entries = stored["edits"].as_array();
            let read: Vec<NoteEdit> = entries.into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).filter(usable).collect();
            if stored["take"].is_string() && entries.is_some_and(|all| all.len() == read.len()) {
                self.edits = read;
                if name == NEXT_EDITS {
                    self.keeping.unwritten = self.write_edits().is_err();
                }
                return Ok(());
            }
            let copy = self.put_edits_aside(name, "damaged")?;
            self.edits_unsaved = Some(tf!("逐音修改的文件损坏了：读出了 {n} 处修改，原文件留作「{file}」。", n = read.len(), file = copy));
            // Without the name of its take it may belong to another.
            if stored["take"].is_string() && !read.is_empty() {
                self.edits = read;
                self.keeping.unwritten = self.write_edits().is_err();
            }
            return Ok(());
        }
        Ok(())
    }

    /// Keep a file of edits as `note-edits.<why>.json`, or with a number
    /// where there is one already. Returns the name.
    fn put_edits_aside(&self, name: &str, why: &str) -> io::Result<String> {
        let copy = (1..).map(|n| if n == 1 { format!("note-edits.{why}.json") } else { format!("note-edits.{why}-{n}.json") }).find(|copy| !self.dir.root.join(copy).exists()).unwrap_or_default();
        std::fs::rename(self.dir.root.join(name), self.dir.root.join(&copy))?;
        Ok(copy)
    }

    /// Another take comes in the place of one that could not be read. Its
    /// recording is kept, and so is what was changed about it.
    pub(super) fn keep_unread_edits(&self) {
        let _ = self.put_edits_aside(EDITS, "earlier");
    }

    /// The take is gone: so is what was changed about it.
    pub(super) fn drop_edits(&mut self) {
        self.edits.clear();
        self.history = new_history();
        (self.keeping.unread, self.keeping.unwritten) = (false, false);
        for name in [EDITS, NEXT_EDITS] {
            let _ = std::fs::remove_file(self.dir.root.join(name));
        }
    }
}

/// Write a recording into `folder` under a name of its own.
fn write_into(folder: &Path, raw: &RawTake) -> Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    // Two within a millisecond must not share a name: the later one would
    // take the place of the earlier.
    let file = (ams_project::now_ms()..).map(|at| folder.join(format!("{KEPT}take-{at}.wav"))).find(|file| !file.exists()).expect("a free name");
    let audio = AudioBuffer { sample_rate: raw.rate, channels: 1, samples: raw.samples.to_vec() };
    ams_media::write_wav(&file, &audio, ams_media::BitDepth::F32, false)?;
    Ok(file)
}

impl Song {
    /// Write a recording that is not the song's take as a file: into the
    /// song's folder, where it stays, or beside the system's temporary files
    /// (often another disk, but the system clears that folder by itself).
    fn write_aside(&self, raw: &RawTake) -> Result<PathBuf> {
        #[cfg(test)]
        if let Some(folder) = &self.keeping.aside {
            return write_into(folder, raw);
        }
        write_into(&self.dir.root, raw).or_else(|_| write_into(&std::env::temp_dir().join("Sonatina").join("unsaved"), raw))
    }

    /// Put a recording, sung in `key`, in the place of the take there is,
    /// with `edits` as what is changed about it by hand. The recording comes
    /// back when it cannot be stored, and then everything that belongs to
    /// the old take is as it was.
    pub(super) fn replace_take(&mut self, raw: RawTake, key: i32, edits: Vec<NoteEdit>, settings: &Settings) -> std::result::Result<(), (Error, RawTake)> {
        let before = (self.take_key, std::mem::replace(&mut self.edits, edits), self.previous.clone());
        self.keep_as_previous();
        self.take_key = key;
        if let Err(failed) = self.place_take(raw, settings) {
            (self.take_key, self.edits, self.previous) = before;
            return Err(failed);
        }
        // Only now: until the project is stored the file is the old take's.
        self.history = new_history();
        self.keeping.unread = false;
        self.save_edits();
        Ok(())
    }

    /// The edits that go with the recording `take`, before the project
    /// names it.
    pub(super) fn announce_edits(&self, take: &str) -> io::Result<()> {
        if self.edits.is_empty() {
            return Ok(());
        }
        write_whole(&self.dir.root.join(NEXT_EDITS), &edits_text(take, &self.edits)?)
    }

    pub(super) fn recall_edits(&self) {
        let _ = std::fs::remove_file(self.dir.root.join(NEXT_EDITS));
    }

    /// The edits as they are stored: read now if they could not be before.
    pub(super) fn edits_at_hand(&mut self) -> Result<()> {
        self.read_late().map_err(|e| Error::Invalid(tf!("逐音修改没有读出来：{e}", e = e)))
    }

    /// A recording that could not be stored in the song is written as a file
    /// instead, and the message says where. When no disk has room for it, it
    /// stays in memory and is tried again (`key`: see [`Homeless`]).
    pub(super) fn set_aside(&mut self, raw: RawTake, key: Option<i32>, cause: Error) -> Error {
        Error::Invalid(match self.write_aside(&raw) {
            Ok(file) => tf!("本次录音未能存入歌曲（{e}）。录音已另存为：{path}", e = cause, path = file.display()),
            Err(_) => {
                let replaces = self.take.as_ref().map(|t| t.asset.id.clone());
                self.keeping.takes.push(Homeless { raw, key, replaces });
                self.keeping.tried = Some(Instant::now());
                tf!("这次录音还没有保存（{e}）。请腾出磁盘空间，不要退出 Sonatina：腾出后会自动保存。", e = cause)
            }
        })
    }

    /// What would be lost if the song were closed now, as a sentence.
    pub fn closing_loses(&self) -> Option<&'static str> {
        if !self.keeping.takes.is_empty() {
            Some(tr("有一段录音还没有保存。请先腾出磁盘空间，它会自动保存。"))
        } else if self.keeping.unwritten {
            Some(tr("逐音修改还没有保存，会自动重试。如果磁盘已满，请先腾出空间。"))
        } else {
            self.punch_waiting().then(|| tr("请先保留或撤销刚重录的这一句。"))
        }
    }

    /// Try again what could not be read or written, every few seconds
    /// (`at_once`: now). Returns whether a recording became the take.
    pub fn keep_trying(&mut self, settings: &Settings, at_once: bool) -> bool {
        let keeping = &self.keeping;
        if self.is_recording() || self.deck.finalizing() || (!at_once && keeping.tried.is_some_and(|t| t.elapsed() < AGAIN)) {
            return false;
        }
        if keeping.unread || keeping.unwritten {
            let before = self.edits.clone();
            self.save_edits();
            self.keeping.tried = Some(Instant::now());
            // That was said the first time.
            if self.keeping.unwritten {
                self.edits_unsaved = None;
            }
            if self.edits != before {
                self.refresh(settings);
            }
        }
        if self.practice.punch.is_some() {
            return false;
        }
        if self.keeping.take_busy {
            self.keeping.tried = Some(Instant::now());
            self.restore_take(settings);
            if self.take.is_some() {
                self.refresh(settings);
            }
        }
        let mut stored = false;
        // The newest first: it is the one that takes the old take's place.
        let mut waiting = std::mem::take(&mut self.keeping.takes);
        while let Some(take) = waiting.pop() {
            self.keeping.tried = Some(Instant::now());
            // It is written twice for a moment.
            let needs = take.raw.samples.len() as u64 * 8 + (16 << 20);
            let room = free_space(&self.dir.root).is_none_or(|free| free > needs);
            let place = take.key.filter(|_| take.replaces.as_deref() == self.take.as_ref().map(|t| t.asset.id.as_str()));
            let left = match place {
                Some(key) if room => match self.replace_take(take.raw, key, Vec::new(), settings) {
                    Ok(()) => {
                        stored = true;
                        self.keeping.said = Some((false, tr("此前未能保存的录音已存入歌曲。").into()));
                        None
                    }
                    Err((_, raw)) => Some(Homeless { raw, ..take }),
                },
                Some(_) => Some(take),
                // Another take has come since, or it never was a whole one.
                None => match self.write_aside(&take.raw) {
                    // Where it is stays on the screen until it is read.
                    Ok(file) => {
                        self.keeping.said = Some((true, tf!("此前未能保存的录音已另存为：{path}", path = file.display())));
                        None
                    }
                    Err(_) => Some(take),
                },
            };
            self.keeping.takes.splice(0..0, left);
        }
        stored
    }
}

/// Files made on the way to an asset, by their names before the time:
/// corrected takes, the backing in another key, backing voices.
const HALFWAY: [&str; 6] = ["tuned", "key", "double", "third-above", "third-below", "fifth-above"];

/// Before the name of a recording that is kept in a song's folder and is not
/// the song's take.
const KEPT: &str = "unsaved-";

/// `name` without the time in milliseconds and the ending: `tuned` of
/// `tuned-1790000000000.wav`.
fn stamped(name: &str) -> Option<&str> {
    let (name, stamp) = name.strip_suffix(".wav").or_else(|| name.strip_suffix(".flac"))?.rsplit_once('-')?;
    (stamp.len() == 13 && stamp.bytes().all(|b| b.is_ascii_digit())).then_some(name)
}

/// Clear away what a run of the program that was ended left half done in a
/// song's folder: up to 40 MB each time, for ever. A recording that did not
/// get into the song (its own are `stored`) stays there under another name,
/// which is returned (the system clears its folder of temporary files by
/// itself).
fn clear_leftovers(root: &Path, stored: &[PathBuf]) -> Vec<PathBuf> {
    // What is newer than the first song opened may be being written now.
    static SINCE: OnceLock<SystemTime> = OnceLock::new();
    clear_before(root, *SINCE.get_or_init(SystemTime::now), stored)
}

fn clear_before(root: &Path, since: SystemTime, stored: &[PathBuf]) -> Vec<PathBuf> {
    let old = |folder: &Path| -> Vec<(PathBuf, String, bool)> {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        let old = entries.filter(|e| e.metadata().and_then(|m| m.modified()).is_ok_and(|at| at < since));
        old.filter_map(|e| Some((e.path(), e.file_name().into_string().ok()?, e.file_type().ok()?.is_dir()))).collect()
    };
    let mut takes = Vec::new();
    for (path, name, folder) in old(root) {
        match stamped(&name).filter(|_| !folder) {
            Some("take") => takes.push(path),
            Some(what) if HALFWAY.contains(&what) => drop(std::fs::remove_file(path)),
            _ => {}
        }
    }
    for (path, name, folder) in old(&root.join("assets")) {
        if !folder && name.starts_with(".import-") {
            let _ = std::fs::remove_file(path);
        }
    }
    for entry in std::fs::read_dir(root.join("cache")).into_iter().flatten().flatten() {
        for (path, name, folder) in old(&entry.path()) {
            if !folder && name.starts_with(".decoded-") {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    for (path, name, folder) in old(&root.join("cache")) {
        if folder && name.starts_with(".stems-") {
            let _ = std::fs::remove_dir_all(path);
        }
    }
    let keep = |take: PathBuf| {
        // Stored, but this first copy of it could not be deleted then.
        if stored.iter().any(|own| same_bytes(own, &take)) {
            let _ = std::fs::remove_file(take);
            return None;
        }
        let _ = finish_wav(&take);
        let kept = take.with_file_name(format!("{KEPT}{}", take.file_name().unwrap_or_default().to_string_lossy()));
        // In use, it is found again the next time.
        Some(if std::fs::rename(&take, &kept).is_ok() { kept } else { take })
    };
    takes.into_iter().filter_map(keep).collect()
}

fn same_bytes(a: &Path, b: &Path) -> bool {
    let size = |path: &Path| std::fs::metadata(path).ok().map(|m| m.len());
    size(a).is_some() && size(a) == size(b) && matches!((std::fs::read(a), std::fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

/// A WAV file whose writing was broken off says that it holds nothing: its
/// lengths are written last. They are made those of what is there.
fn finish_wav(path: &Path) -> io::Result<()> {
    use io::{Read, Seek, SeekFrom, Write};
    let mut file = std::fs::File::options().read(true).write(true).open(path)?;
    let mut head = [0u8; 128];
    let read = file.read(&mut head)?;
    let Some(data) = head[..read].windows(4).position(|w| w == b"data") else { return Ok(()) };
    let start = data as u64 + 8;
    let length = file.metadata()?.len();
    let samples = length.saturating_sub(start) / 4 * 4;
    if start > read as u64 || u64::from(u32::from_le_bytes([head[data + 4], head[data + 5], head[data + 6], head[data + 7]])) == samples {
        return Ok(());
    }
    file.set_len(start + samples)?;
    for (at, value) in [(4, start + samples - 8), (data as u64 + 4, samples)] {
        file.seek(SeekFrom::Start(at))?;
        file.write_all(&u32::try_from(value).unwrap_or(u32::MAX).to_le_bytes())?;
    }
    Ok(())
}

impl Song {
    /// Once, when the song is opened.
    pub(super) fn tidy(&mut self) {
        let recordings = self.dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording);
        let stored: Vec<_> = recordings.map(|a| self.dir.asset_path(a)).collect();
        if let Some(take) = clear_leftovers(&self.dir.root, &stored).last() {
            self.keeping.said = Some((true, tf!("上次录音时程序中断了，那段录音已另存为：{path}", path = take.display())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftovers_go_and_a_recording_among_them_is_kept_and_made_whole() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        for folder in ["assets", "cache/.stems-1", "cache/0123"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let left = ["tuned-1790000000000.wav", "third-above-1790000000001.wav", "double-1790000000002.wav", "key-1790000000003.flac", "assets/.import-1", "cache/.stems-1/a.wav", "cache/0123/.decoded-1.tmp"];
        let kept = ["project.json", "tuned-1.wav", "my-tuned-1790000000000.wav", "tuned-1790000000000.txt", "assets/0123.wav", "cache/0123/decoded.v1.wav"];
        for name in left.iter().chain(&kept) {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        // A recording whose writing was broken off: it says it is empty.
        let take = root.join("take-1790000000004.wav");
        let audio = AudioBuffer { sample_rate: 48_000, channels: 1, samples: (0..4800).map(|i| i as f32 * 1e-4).collect() };
        ams_media::write_wav(&take, &audio, ams_media::BitDepth::F32, false).unwrap();
        let whole = std::fs::read(&take).unwrap();
        let mut cut = whole.clone();
        let data = cut.windows(4).position(|w| w == b"data").unwrap();
        cut[4..8].fill(0);
        cut[data + 4..data + 8].fill(0);
        cut.truncate(whole.len() - 4 * 800 - 2);
        std::fs::write(&take, &cut).unwrap();
        // Files as new as this run of the program may be in the making.
        assert!(clear_before(root, SystemTime::now() - Duration::from_secs(60), &[]).is_empty());
        assert!(left.iter().all(|name| root.join(name).exists()) && take.exists());
        let own = [root.join("assets/0123.wav")];
        let moved = clear_before(root, SystemTime::now() + Duration::from_secs(60), &own);
        assert_eq!(moved, [root.join("unsaved-take-1790000000004.wav")]);
        assert!(!take.exists());
        assert_eq!(left.iter().filter(|name| root.join(name).exists()).count(), 0);
        assert!(kept.iter().all(|name| root.join(name).exists()));
        assert_eq!(ams_media::decode_all(&moved[0]).unwrap().samples, audio.samples[..3999]);
        // One that is whole stays as it is.
        std::fs::write(&take, &whole).unwrap();
        finish_wav(&take).unwrap();
        assert_eq!(std::fs::read(&take).unwrap(), whole);
        // One that is in the song is a copy its deletion left behind.
        std::fs::write(&own[0], &whole).unwrap();
        assert!(clear_before(root, SystemTime::now() + Duration::from_secs(60), &own).is_empty());
        assert!(!take.exists() && own[0].exists());
    }
}
