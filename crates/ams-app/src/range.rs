//! The singer's range and how each song of the library sits in it.
//!
//! The range comes from the range test (kept in the settings) or, until
//! there is one, from the takes the singer has recorded: the notes held in
//! every take are pooled in `voice.json` in the library folder, so a take
//! that was later sung again still counts. Each song's melody range is
//! worked out once, off the UI thread, and cached in the song's project
//! beside the melody it comes from; the library only ever reads results.

use crate::env::LibraryItem;
use ams_project::{AssetKind, ProjectDir};
use ams_sing::range::{self as engine, HeldNote, KeyAdvice, NoteRange};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};

/// The comfortable range the range test found.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VoiceRange {
    /// Lowest and highest comfortable notes, MIDI.
    pub low: f32,
    pub high: f32,
    /// The most comfortable note.
    pub comfort: f32,
    /// Local date of the test, `YYYY-MM-DD`.
    pub date: String,
}

/// Where the range in use came from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The range test, on this date (none for a self-check's stand-in).
    Test(Option<String>),
    /// Estimated from this many recorded takes.
    Takes(usize),
}

/// The singer's range as the rest of the app uses it.
#[derive(Clone, Debug, PartialEq)]
pub struct Range {
    pub low: f32,
    pub high: f32,
    pub comfort: Option<f32>,
    pub source: Source,
}

impl Range {
    pub fn advise(&self, song: &NoteRange) -> KeyAdvice {
        engine::recommend_key((self.low, self.high), song, crate::song::KEY_RANGE)
    }
}

/// The key a song is moved to as it is opened: the advice for the singer's
/// tested range, when the song has no key of its own yet (`remembered`:
/// it was sung or its key chosen before) and the advice is a key change
/// that makes it fit. A range estimated from takes only knows the notes
/// those songs asked for, so it advises without moving anything; a song
/// wider than the voice or out of its reach is not moved either (any key
/// is a compromise there, and the singer chooses it).
pub fn key_to_offer(user: Option<&Range>, song: Option<&NoteRange>, remembered: bool) -> Option<KeyAdvice> {
    let (user, song) = (user?, song?);
    if remembered || !matches!(user.source, Source::Test(_)) {
        return None;
    }
    let advice = user.advise(song);
    (advice.shift != 0 && advice.fit.suits()).then_some(advice)
}

/// One recorded take as far as the range is concerned.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SungTake {
    /// Days since 1970 it was recorded.
    pub day: i64,
    /// Held notes: (MIDI, seconds).
    pub notes: Vec<(f32, f32)>,
}

/// Takes kept at most; the oldest go first.
const KEEP_TAKES: usize = 400;

/// The held notes of the takes recorded so far, by recording.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sung {
    pub takes: BTreeMap<String, SungTake>,
    /// Takes that are not the singer's own singing: vocal files imported as
    /// the take (someone else's vocal brought in to tune, say). Never pooled.
    pub imported: BTreeSet<String>,
    /// The range the takes add up to, and from how many takes.
    #[serde(skip)]
    estimate: Option<(NoteRange, usize)>,
}

impl Sung {
    fn path(library: &Path) -> PathBuf {
        library.join("voice.json")
    }

    pub fn load(library: &Path) -> Self {
        let mut sung: Sung = std::fs::read(Self::path(library)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        sung.refresh();
        sung
    }

    pub fn save(&self, library: &Path) {
        if let Ok(json) = serde_json::to_vec(self) {
            let _ = ams_core::integrity::write_whole(&Self::path(library), &json);
        }
    }

    pub fn knows(&self, id: &str) -> bool {
        self.takes.contains_key(id) || self.imported.contains(id)
    }

    /// Remember the held notes of the take recorded as asset `id`.
    pub fn add(&mut self, id: &str, day: i64, notes: &[HeldNote]) {
        if self.imported.contains(id) {
            return;
        }
        self.insert(id, day, notes);
        self.refresh();
    }

    /// The take with asset `id` was imported from a file, not sung here:
    /// keep it out of the singer's range.
    pub fn mark_imported(&mut self, id: &str) {
        self.imported.insert(id.to_string());
        while self.imported.len() > KEEP_TAKES {
            let Some(first) = self.imported.iter().next().cloned() else { break };
            self.imported.remove(&first);
        }
        if self.takes.remove(id).is_some() {
            self.refresh();
        }
    }

    /// [`Sung::add`] without working the range out again, for many takes
    /// at once (call [`Sung::refresh`] after the last).
    fn insert(&mut self, id: &str, day: i64, notes: &[HeldNote]) {
        let notes = notes.iter().map(|n| ((n.midi * 100.0).round() / 100.0, (n.secs * 100.0).round() / 100.0)).collect();
        self.takes.insert(id.to_string(), SungTake { day, notes });
        while self.takes.len() > KEEP_TAKES {
            let Some(oldest) = self.takes.iter().min_by_key(|(_, t)| t.day).map(|(k, _)| k.clone()) else { break };
            self.takes.remove(&oldest);
        }
    }

    fn refresh(&mut self) {
        let notes: Vec<HeldNote> = self.takes.values().flat_map(|t| t.notes.iter().map(|(midi, secs)| HeldNote { start: 0.0, secs: *secs, midi: *midi })).collect();
        let takes = self.takes.values().filter(|t| !t.notes.is_empty()).count();
        self.estimate = engine::sung_range(&notes).map(|range| (range, takes));
    }

    /// The range the takes show, and how many takes it rests on.
    pub fn estimate(&self) -> Option<(NoteRange, usize)> {
        self.estimate
    }
}

enum Request {
    Song(PathBuf),
    /// Projects whose takes are not pooled yet (the ids that are).
    Takes(Vec<PathBuf>, HashSet<String>),
}

enum Found {
    Song(PathBuf, Option<Option<NoteRange>>),
    Take { id: String, day: i64, notes: Vec<HeldNote> },
    TakesDone,
}

/// What is known about a song's melody range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Melody {
    /// Being worked out.
    Waiting,
    /// Known: `None` when the song has too little melody to tell.
    Known(Option<NoteRange>),
    /// The song could not be read (not prepared, or its files are gone).
    Unreadable,
}

/// The library's melody ranges, worked out by one background thread.
#[derive(Default)]
pub struct Index {
    songs: HashMap<PathBuf, Melody>,
    tx: Option<Sender<Request>>,
    rx: Option<Receiver<Found>>,
    takes_scanned: bool,
    /// The takes of the library are being pooled.
    takes_pending: bool,
}

impl Index {
    /// Hand `request` to the background thread (started the first time).
    /// False when there is no thread to do it.
    fn send(&mut self, request: Request, ctx: &egui::Context) -> bool {
        if self.tx.is_none() {
            let (tx, requests) = channel();
            let (found, rx) = channel();
            let ctx = ctx.clone();
            let spawned = std::thread::Builder::new().name("ranges".into()).spawn(move || work(requests, found, ctx));
            if spawned.is_err() {
                return false;
            }
            self.tx = Some(tx);
            self.rx = Some(rx);
        }
        self.tx.as_ref().map_or(false, |tx| tx.send(request).is_ok())
    }

    /// What is known about the song at `root`; asks for it if nothing is.
    pub fn want(&mut self, item: &LibraryItem, ctx: &egui::Context) -> Melody {
        if !item.ready {
            return Melody::Unreadable;
        }
        if let Some(known) = self.songs.get(&item.root) {
            return *known;
        }
        let asked = self.send(Request::Song(item.root.clone()), ctx);
        let melody = if asked { Melody::Waiting } else { Melody::Unreadable };
        self.songs.insert(item.root.clone(), melody);
        melody
    }

    pub fn get(&self, root: &Path) -> Option<Melody> {
        self.songs.get(root).copied()
    }

    /// A range worked out elsewhere (the song that was just opened).
    pub fn set(&mut self, root: &Path, range: Option<NoteRange>) {
        self.songs.insert(root.to_path_buf(), Melody::Known(range));
    }

    /// Songs still being worked out.
    pub fn waiting(&self) -> usize {
        self.songs.values().filter(|m| **m == Melody::Waiting).count()
    }

    /// Anything still being worked out (songs or takes).
    pub fn busy(&self) -> bool {
        self.takes_pending || self.waiting() > 0
    }

    /// Once: pool the takes of the library that are not pooled yet (those
    /// recorded before the range was kept, or elsewhere). The songs' ranges
    /// go first: the background thread works them in between.
    pub fn scan_takes(&mut self, library: &[LibraryItem], sung: &Sung, ctx: &egui::Context) {
        if std::mem::replace(&mut self.takes_scanned, true) {
            return;
        }
        let roots: Vec<PathBuf> = library.iter().filter(|i| i.has_take).map(|i| i.root.clone()).collect();
        if !roots.is_empty() {
            let known = sung.takes.keys().chain(&sung.imported).cloned().collect();
            self.takes_pending = self.send(Request::Takes(roots, known), ctx);
        }
    }

    /// Take in what the background thread found. True when the takes changed.
    pub fn poll(&mut self, sung: &mut Sung) -> bool {
        let Some(rx) = &self.rx else { return false };
        let mut takes = false;
        for found in rx.try_iter() {
            match found {
                Found::Song(root, Some(range)) => {
                    self.songs.insert(root, Melody::Known(range));
                }
                Found::Song(root, None) => {
                    self.songs.insert(root, Melody::Unreadable);
                }
                Found::Take { id, day, notes } => {
                    if !sung.knows(&id) {
                        sung.insert(&id, day, &notes);
                        takes = true;
                    }
                }
                Found::TakesDone => self.takes_pending = false,
            }
        }
        if takes {
            sung.refresh();
        }
        takes
    }
}

/// The background thread, until the app goes. Songs come first: their
/// ranges are quick to work out (or read from the cache) and the library
/// shows them; pooling old takes means decoding recordings, so it is done
/// one project at a time in between.
fn work(requests: Receiver<Request>, found: Sender<Found>, ctx: egui::Context) {
    let mut songs: VecDeque<PathBuf> = VecDeque::new();
    let mut projects: VecDeque<PathBuf> = VecDeque::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut scanning = false;
    loop {
        // Take in what was asked; wait only when there is nothing to do.
        loop {
            let request = if songs.is_empty() && projects.is_empty() && !scanning {
                match requests.recv() {
                    Ok(request) => request,
                    Err(_) => return,
                }
            } else {
                match requests.try_recv() {
                    Ok(request) => request,
                    // Nothing more asked yet (or ever): on with the work.
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
                }
            };
            match request {
                Request::Song(root) => songs.push_back(root),
                Request::Takes(roots, ids) => {
                    projects.extend(roots);
                    known.extend(ids);
                    scanning = true;
                }
            }
        }
        let sent = if let Some(root) = songs.pop_front() {
            let range = ProjectDir::open(&root)
                .ok()
                .and_then(|(dir, _)| ams_sing::session::find_parts(&dir).and_then(|parts| engine::song_range(&dir, &parts.vocals).ok()));
            found.send(Found::Song(root, range)).is_ok()
        } else if let Some(root) = projects.pop_front() {
            scan_project(&root, &known, &found)
        } else {
            scanning = false;
            found.send(Found::TakesDone).is_ok()
        };
        if !sent {
            return;
        }
        ctx.request_repaint();
    }
}

/// Send the held notes of the takes of one project not pooled yet. False
/// when nobody listens any more.
///
/// A take sung here is placed where the song was when it began, less the
/// device delay; a vocal file imported as the take is placed at the very
/// start with nothing skipped. Such takes from before imports were marked
/// are taken for imports and left out: they may well be someone else's
/// voice.
fn scan_project(root: &Path, known: &HashSet<String>, found: &Sender<Found>) -> bool {
    let Ok((dir, _)) = ProjectDir::open(root) else { return true };
    let placed_at_start = |id: &str| dir.project.tracks.iter().flat_map(|t| &t.clips).any(|c| c.asset_id == id && c.start == 0 && c.source_offset == 0);
    for take in dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording && !known.contains(&a.id) && !placed_at_start(&a.id)) {
        let Ok(notes) = engine::take_notes(&dir, take) else { continue };
        let day = (take.added_ms / 86_400_000) as i64;
        if found.send(Found::Take { id: take.id.clone(), day, notes }).is_err() {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_song_opens_in_the_advised_key_only_for_a_tested_range() {
        let song = NoteRange { low: 55.0, high: 70.0, core_low: 58.0, core_high: 66.0, held_secs: 60.0 };
        let tested = Range { low: 48.0, high: 67.0, comfort: Some(55.0), source: Source::Test(Some("2026-12-13".into())) };
        let advice = key_to_offer(Some(&tested), Some(&song), false).unwrap();
        assert_eq!((advice.shift, advice.octave), (-3, 0));
        // Chosen before (or sung): the song's own key stays.
        assert!(key_to_offer(Some(&tested), Some(&song), true).is_none());
        // Estimated from takes: advice only.
        let estimated = Range { source: Source::Takes(4), ..tested.clone() };
        assert!(key_to_offer(Some(&estimated), Some(&song), false).is_none());
        // It fits as it is, or nothing is known.
        let fits = NoteRange { low: 50.0, high: 64.0, ..song };
        assert!(key_to_offer(Some(&tested), Some(&fits), false).is_none());
        assert!(key_to_offer(None, Some(&song), false).is_none());
        assert!(key_to_offer(Some(&tested), None, false).is_none());
        // Wider than the voice, or out of its reach: advice, no move (the
        // advice itself is a key change).
        let wide = NoteRange { low: 44.0, high: 73.0, core_low: 52.0, core_high: 65.0, held_secs: 60.0 };
        assert!(tested.advise(&wide).shift != 0);
        assert!(key_to_offer(Some(&tested), Some(&wide), false).is_none());
        let bass = Range { low: 36.0, high: 50.0, ..tested.clone() };
        let soprano = NoteRange { low: 69.0, high: 82.0, core_low: 72.0, core_high: 79.0, held_secs: 60.0 };
        assert_eq!(bass.advise(&soprano).fit, ams_sing::range::Fit::TooHigh);
        assert!(key_to_offer(Some(&bass), Some(&soprano), false).is_none());
    }

    #[test]
    fn an_imported_vocal_never_counts_as_the_singers() {
        let mut sung = Sung::default();
        let notes = |pitches: &[f32]| pitches.iter().enumerate().map(|(i, m)| HeldNote { start: i as f64, secs: 3.0, midi: *m }).collect::<Vec<_>>();
        sung.add("mine", 10, &notes(&[50.0, 52.0, 55.0, 57.0, 59.0, 62.0, 55.0, 52.0]));
        let mine = sung.estimate().unwrap().0;
        // Someone else's vocal, pooled by the scan of an earlier start, then
        // known to be imported: it leaves the pool and stays out.
        sung.add("theirs", 11, &notes(&[64.0, 67.0, 69.0, 72.0, 74.0, 76.0, 72.0, 69.0]));
        assert!(sung.estimate().unwrap().0.high > 70.0);
        sung.mark_imported("theirs");
        assert_eq!(sung.estimate().unwrap(), (mine, 1));
        sung.add("theirs", 11, &notes(&[64.0, 67.0, 69.0]));
        assert!(sung.knows("theirs") && !sung.takes.contains_key("theirs"));
        let tmp = tempfile::tempdir().unwrap();
        sung.save(tmp.path());
        assert!(Sung::load(tmp.path()).knows("theirs"));
    }

    #[test]
    fn the_scan_of_old_takes_leaves_out_vocals_imported_as_takes() {
        let tmp = tempfile::tempdir().unwrap();
        let rate = 44_100;
        // Two seconds on G3, as a recording.
        let voice: Vec<f32> = (0..rate as usize * 2).map(|i| 0.3 * (std::f32::consts::TAU * 196.0 * i as f32 / rate as f32).sin()).collect();
        let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", rate).unwrap();
        let mut take = |name: &str, gain: f32, start: u64| {
            let path = tmp.path().join(name);
            let samples = voice.iter().map(|v| v * gain).collect();
            ams_media::write_wav(&path, &ams_core::AudioBuffer { sample_rate: rate, channels: 1, samples }, ams_media::BitDepth::F32, false).unwrap();
            let asset = dir.import(&path, AssetKind::Recording).unwrap().asset;
            dir.add_track_for_asset(&asset, voice.len() as u64, "take", start);
            asset.id
        };
        // Sung here: placed where the song was, less the device delay.
        let sung = take("sung.wav", 1.0, 52_000);
        // A file imported as the take: at the very start, nothing skipped.
        let imported = take("imported.wav", 0.9, 0);
        // Already pooled.
        let pooled = take("pooled.wav", 0.8, 9_000);
        dir.save().unwrap();
        let (tx, rx) = channel();
        let known: HashSet<String> = [pooled.clone()].into_iter().collect();
        assert!(scan_project(&dir.root, &known, &tx));
        let found: Vec<String> = rx.try_iter().filter_map(|f| if let Found::Take { id, notes, .. } = f { assert!(!notes.is_empty()); Some(id) } else { None }).collect();
        assert_eq!(found, vec![sung]);
        assert_ne!(imported, pooled);

        // The background thread answers for songs before it decodes takes,
        // even when the scan was asked for first.
        let (requests, queue) = channel();
        let (tx, rx) = channel();
        requests.send(Request::Takes(vec![dir.root.clone()], HashSet::new())).unwrap();
        requests.send(Request::Song(dir.root.clone())).unwrap();
        drop(requests);
        work(queue, tx, egui::Context::default());
        let order: Vec<&str> = rx
            .try_iter()
            .map(|f| match f {
                Found::Song(..) => "song",
                Found::Take { .. } => "take",
                Found::TakesDone => "done",
            })
            .collect();
        assert_eq!(order, ["song", "take", "take", "done"]);
    }

    #[test]
    fn takes_are_pooled_kept_and_add_up_to_a_range() {
        let mut sung = Sung::default();
        assert!(sung.estimate().is_none());
        let notes = |pitches: &[f32]| pitches.iter().enumerate().map(|(i, m)| HeldNote { start: i as f64, secs: 2.0, midi: *m }).collect::<Vec<_>>();
        sung.add("a", 10, &notes(&[50.0, 52.0, 55.0, 57.0, 59.0]));
        assert!(sung.estimate().is_none(), "ten seconds are not enough");
        sung.add("b", 11, &notes(&[48.0, 52.0, 55.0, 57.0, 62.0, 55.0]));
        let (range, takes) = sung.estimate().unwrap();
        assert_eq!(takes, 2);
        assert_eq!((range.low, range.high), (48.0, 62.0));
        // The same take again replaces itself rather than counting twice.
        sung.add("b", 11, &notes(&[48.0, 52.0, 55.0, 57.0, 62.0, 55.0]));
        assert_eq!(sung.estimate().unwrap().1, 2);
        let tmp = std::env::temp_dir().join(format!("sonatina-voice-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        sung.save(&tmp);
        let back = Sung::load(&tmp);
        assert_eq!(back.estimate(), sung.estimate());
        assert!(back.knows("a") && !back.knows("c"));
        let _ = std::fs::remove_dir_all(&tmp);
        // Only so many takes are kept: the oldest goes.
        for i in 0..KEEP_TAKES {
            sung.add(&format!("t{i}"), 100 + i as i64, &notes(&[55.0]));
        }
        assert_eq!(sung.takes.len(), KEEP_TAKES);
        assert!(!sung.knows("a"));
    }
}
