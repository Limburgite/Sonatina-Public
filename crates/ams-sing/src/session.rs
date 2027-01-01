//! One song from import to finished recording: the steps the app runs, as
//! plain functions over a project so that the UI (and the tests) only
//! sequence them.

use crate::melody::reference_melody;
use ams_core::{Analysis, AudioBuffer, Error, Provenance, Result};
use ams_dsp::pitch::{track_pitch, PitchTrack, HOP_SECS};
use ams_dsp::{to_stereo, StreamResampler};
use ams_infer::{Device, ModelPackage};
use ams_media::ffmpeg::LossyFormat;
use ams_media::{BitDepth, Tags};
use ams_project::{Asset, AssetKind, Derivation, ProjectDir};
pub use ams_dsp::fx::{ChainSettings, VocalReport};
pub use ams_tune::guide::Line;
use ams_tune::guide::{follow, Followed, MAX_LAG_SECS, MAX_LEAN};
pub use ams_tune::key::Key;
use ams_tune::key::{estimate_key, Tonality};
use ams_tune::{Grid, Target};
pub use ams_tune::{estimate_scale, edit_for, Note, NoteEdit, Scale, ScaleKind, TuneOptions, TuneReport, EDIT_REACH_SECS, JOIN_GAP_SECS, MIN_NOTE_SECS};
use ams_render::LoudnessReport;
use ams_stems::StemLayout;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The pieces of a prepared song.
#[derive(Clone, Debug)]
pub struct SongParts {
    pub source: Asset,
    pub vocals: Asset,
    pub accompaniment: Asset,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PrepareStage {
    Importing,
    /// Model segments finished out of the total.
    Separating { done: usize, total: usize },
    Melody,
}

fn stem<'a>(dir: &'a ProjectDir, source: &Asset, output: &str) -> Option<&'a Asset> {
    dir.project.assets.iter().find(|a| {
        a.derived.as_ref().map_or(false, |d| d.from == source.id && d.process == "separation" && d.output == output)
            && dir.asset_path(a).exists()
    })
}

/// Under this name a project keeps which two files the user brought in are
/// the vocals and the accompaniment.
pub const PAIR: &str = "sonatina.stem_pair.v1";

/// Import two synchronous master stems supplied by the user. Both remain
/// imported assets. No fabricated model derivation or summed guide is used.
/// Call on a fresh staging project, published by the caller only on success.
pub fn prepare_pair(dir: &mut ProjectDir, guide: &Path, backing: &Path) -> Result<(SongParts, Analysis<PitchTrack>)> {
    if !dir.project.assets.is_empty() || guide == backing {
        return Err(Error::Invalid("Invalid stem pair".into()));
    }
    let voice=dir.import(guide, AssetKind::Imported)?;
    let music=dir.import(backing, AssetKind::Imported)?;
    let seconds=|v:&ams_project::ImportOutcome| v.stats.frames as f64/v.stats.sample_rate as f64;
    if voice.asset.id==music.asset.id || seconds(&voice)<=0. || seconds(&music)<=0. ||
        (seconds(&voice)-seconds(&music)).abs()>0.100 {
        return Err(Error::Invalid("Invalid stem pair".into()));
    }
    if (32000..=192000).contains(&music.stats.sample_rate) {
        dir.project.sample_rate=music.stats.sample_rate;
    }
    dir.project.extra.insert(PAIR.into(),serde_json::json!([voice.asset.id,music.asset.id]));
    dir.add_track_for_asset(&voice.asset,voice.stats.frames,&voice.asset.original_name,0);
    dir.add_track_for_asset(&music.asset,music.stats.frames,&music.asset.original_name,0);
    let melody=reference_melody(dir,&voice.asset)?;
    dir.save()?;
    Ok((SongParts {source:voice.asset.clone(),vocals:voice.asset,accompaniment:music.asset},melody))
}

/// The song and its stems, if this project has already been prepared.
pub fn find_parts(dir: &ProjectDir) -> Option<SongParts> {
    if let Some(pair)=dir.project.extra.get(PAIR) {
        let asset=|index:usize| {
            let item=dir.project.asset(pair.get(index)?.as_str()?)?;
            (item.kind==AssetKind::Imported && dir.asset_path(item).is_file()).then(||item.clone())
        };
        let vocals=asset(0)?;
        let accompaniment=asset(1)?;
        return (vocals.id!=accompaniment.id).then(||SongParts{source:vocals.clone(),vocals,accompaniment});
    }
    let source = dir.project.assets.iter().find(|a| a.kind == AssetKind::Imported)?;
    Some(SongParts {
        source: source.clone(),
        vocals: stem(dir, source, "vocals")?.clone(),
        accompaniment: stem(dir, source, "accompaniment")?.clone(),
    })
}

/// Import `song` (unless the project already has one), split it into vocals
/// and accompaniment, and extract the reference melody. Each step reuses
/// what is already stored, so calling this on a prepared project is cheap.
/// Return `false` from `progress` to cancel. The project is saved.
pub fn prepare_song(
    dir: &mut ProjectDir,
    song: Option<&Path>,
    package: &ModelPackage,
    device: Device,
    mut progress: impl FnMut(PrepareStage) -> bool,
) -> Result<(SongParts, Analysis<PitchTrack>)> {
    let cancelled = || Error::Invalid("cancelled".into());
    if !dir.project.assets.iter().any(|a| a.kind == AssetKind::Imported) {
        if !progress(PrepareStage::Importing) {
            return Err(cancelled());
        }
        let song = song.ok_or_else(|| Error::Project("the project has no song and none was given".into()))?;
        let imported = dir.import(song, AssetKind::Imported)?;
        let rate = imported.stats.sample_rate;
        if (32_000..=192_000).contains(&rate) {
            dir.project.sample_rate = rate;
        }
        let name = song.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "song".into());
        dir.add_track_for_asset(&imported.asset, imported.stats.frames, &name, 0);
        dir.save()?;
    }
    let source_id = dir.project.assets.iter().find(|a| a.kind == AssetKind::Imported).map(|a| a.id.clone()).unwrap();
    if find_parts(dir).is_none() {
        let mut keep_going = true;
        ams_stems::separate_into_project(dir, &source_id, package, device, 0, StemLayout::VocalsAndAccompaniment, |p| {
            keep_going = progress(PrepareStage::Separating { done: p.done, total: p.total });
            keep_going
        })?;
        dir.save()?;
    }
    let parts = find_parts(dir).ok_or_else(|| Error::Project("separation did not produce both stems".into()))?;
    if !progress(PrepareStage::Melody) {
        return Err(cancelled());
    }
    let melody = reference_melody(dir, &parts.vocals)?;
    Ok((parts, melody))
}

/// Decode an asset completely, as interleaved stereo at `rate`, for the deck.
pub fn load_for_deck(dir: &ProjectDir, asset: &Asset, rate: u32) -> Result<Vec<f32>> {
    let mut out = Vec::new();
    decode_for_deck(dir, asset, rate, &mut out, |_| {})?;
    Ok(out)
}

/// [`load_for_deck`] piece by piece: `each` sees what has been added to
/// `out` so far, and may take it away.
pub fn decode_for_deck(dir: &ProjectDir, asset: &Asset, rate: u32, out: &mut Vec<f32>, mut each: impl FnMut(&mut Vec<f32>)) -> Result<()> {
    let mut reader = dir.open_asset(asset)?;
    let info = reader.info().clone();
    let channels = info.channels as usize;
    let mut resampler = (info.sample_rate != rate).then(|| StreamResampler::new(info.sample_rate, rate, 2)).transpose()?;
    let mut stereo = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        stereo.clear();
        to_stereo(chunk, channels, &mut stereo);
        match resampler.as_mut() {
            Some(rs) => rs.push(&stereo, out)?,
            None => out.extend_from_slice(&stereo),
        }
        each(out);
    }
    if let Some(rs) = resampler.as_mut() {
        rs.finish(out)?;
        each(out);
    }
    Ok(())
}

/// A take placed on the song's timeline.
#[derive(Clone, Debug)]
pub struct StoredTake {
    pub asset: Asset,
    pub track_id: String,
    /// Song time (seconds) of the take's first sample after latency
    /// compensation. May be negative if singing started before the song.
    pub song_start_secs: f64,
    /// Pitch of the take, on the song's timeline.
    pub pitch: PitchTrack,
}

impl StoredTake {
    /// Its pitch on its own clock (time 0 = its first sample).
    pub fn pitch_from_its_start(&self) -> PitchTrack {
        PitchTrack { offset_secs: self.pitch.offset_secs - self.song_start_secs, ..self.pitch.clone() }
    }
}

const TAKE_TRACK: &str = "我的演唱";

/// Remove the current take (track and recording) from the project, e.g.
/// before singing again.
pub fn discard_takes(dir: &mut ProjectDir) {
    for file in retire_takes(dir) {
        let _ = std::fs::remove_file(file);
    }
}

/// As [`discard_takes`], but the files stay: they are returned, to be
/// deleted once the project is saved without them. Deleted before, a save
/// that then fails leaves a project file naming recordings that are gone.
pub fn retire_takes(dir: &mut ProjectDir) -> Vec<std::path::PathBuf> {
    discard_except(dir, None)
}

fn discard_except(dir: &mut ProjectDir, keep: Option<&str>) -> Vec<std::path::PathBuf> {
    let recordings: Vec<Asset> = dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording && Some(a.id.as_str()) != keep).cloned().collect();
    dir.project.tracks.retain(|t| !t.clips.iter().any(|c| recordings.iter().any(|r| r.id == c.asset_id)));
    let tuned: Vec<Asset> = dir
        .project
        .assets
        .iter()
        .filter(|a| a.derived.as_ref().map_or(false, |d| (d.process == "tune" || d.process == "voices") && recordings.iter().any(|r| r.id == d.from)))
        .cloned()
        .collect();
    let files = recordings.iter().chain(&tuned).map(|asset| dir.asset_path(asset)).collect();
    dir.project.assets.retain(|a| !recordings.iter().any(|r| r.id == a.id) && !tuned.iter().any(|t| t.id == a.id));
    files
}

/// Store a recording as the project's take. `song_start_secs` is where
/// playback was when the first sample arrived and `latency_secs` the total
/// delay to compensate (system estimate plus the user's correction): the
/// take is placed that much earlier. Any previous take is replaced.
pub fn store_take(
    dir: &mut ProjectDir,
    samples: &[f32],
    sample_rate: u32,
    song_start_secs: f64,
    latency_secs: f64,
) -> Result<StoredTake> {
    let (stored, replaced) = store_take_keeping(dir, samples, sample_rate, song_start_secs, latency_secs)?;
    for file in replaced {
        let _ = std::fs::remove_file(file);
    }
    Ok(stored)
}

/// As [`store_take`], but the files of the take it replaces stay: they are
/// returned, to be deleted once the project is saved (see [`retire_takes`]).
pub fn store_take_keeping(
    dir: &mut ProjectDir,
    samples: &[f32],
    sample_rate: u32,
    song_start_secs: f64,
    latency_secs: f64,
) -> Result<(StoredTake, Vec<std::path::PathBuf>)> {
    if samples.is_empty() {
        return Err(Error::Invalid("the take is empty".into()));
    }
    // On the disk before anything that takes time: a program that ends
    // meanwhile leaves the recording there to be found.
    let file = dir.root.join(format!("take-{}.wav", ams_project::now_ms()));
    ams_media::write_wav(&file, &AudioBuffer { sample_rate, channels: 1, samples: samples.to_vec() }, BitDepth::F32, false)?;
    let imported = track_pitch(samples, sample_rate, HOP_SECS).and_then(|pitch| Ok((dir.import(&file, AssetKind::Recording)?, pitch)));
    let _ = std::fs::remove_file(&file);
    let (imported, mut pitch) = imported?;
    if imported.asset.kind != AssetKind::Recording {
        return Err(Error::Invalid("the take is already in this project as another source".into()));
    }
    // Preserve the previous recording if writing or decoding the new one
    // failed. Reusing the same audio does not invalidate its file.
    let replaced = discard_except(dir, Some(&imported.asset.id));
    dir.project.tracks.retain(|t| !t.clips.iter().any(|c| c.asset_id == imported.asset.id));
    if let Some(asset) = dir.project.assets.iter_mut().find(|a| a.id == imported.asset.id) {
        asset.rights_acknowledged = true; // the user's own voice
    }
    let start = song_start_secs - latency_secs;
    let frames = samples.len() as u64;
    let track_id = dir.add_track_for_asset(&imported.asset, frames, TAKE_TRACK, 0);
    let project_rate = dir.project.sample_rate as f64;
    let clip = &mut dir.project.tracks.iter_mut().find(|t| t.id == track_id).unwrap().clips[0];
    if start >= 0.0 {
        clip.start = (start * project_rate).round() as u64;
    } else {
        // Sung before the song's first sample: skip that part of the take.
        let skip = ((-start) * sample_rate as f64).round() as u64;
        clip.source_offset = skip.min(frames);
        clip.length = frames - clip.source_offset;
    }
    pitch.offset_secs += start;
    let asset = dir.project.asset(&imported.asset.id).cloned().unwrap();
    Ok((StoredTake { asset, track_id, song_start_secs: start, pitch }, replaced))
}

/// How much pitch correction to apply to a take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TuneMode {
    /// Follow the recorded singer phrase by phrase, never invent a
    /// target when the reference is missing.
    Auto,
    Natural,
    Studio,
    Electronic,
}

impl TuneMode {
    pub fn key(self) -> &'static str {
        match self {
            TuneMode::Auto => "auto",
            TuneMode::Natural => "natural",
            TuneMode::Studio => "studio",
            TuneMode::Electronic => "electronic",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        [TuneMode::Auto, TuneMode::Natural, TuneMode::Studio, TuneMode::Electronic].into_iter().find(|m| m.key() == key)
    }

    pub fn options(self) -> TuneOptions {
        match self {
            TuneMode::Auto => TuneOptions {
                strength: 1.0, retune_ms: 55.0, max_correction: 3.0,
                vibrato: 0.8, drift: 0.2, protect_unvoiced: true,
            },
            TuneMode::Natural => TuneOptions::natural(),
            TuneMode::Studio => TuneOptions::studio(),
            TuneMode::Electronic => TuneOptions::electronic(),
        }
    }

    pub fn spec(self) -> TuneSpec {
        let target = if self == TuneMode::Auto { TuneTarget::AutoMelody } else { TuneTarget::Melody };
        TuneSpec { name: self.key(), target, options: self.options() }
    }
}

/// Where corrected notes go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TuneTarget {
    /// The original singer's melody; the notes of the song's key, not
    /// strictly, where it has too little melody to go by.
    Melody,
    /// Reliable reference only, with phrase-aware alignment. Independent of preset values.
    AutoMelody,
    /// The nearest note of a key. With no root, the key is estimated from
    /// the song's melody and accompaniment (or, failing that, from the
    /// take); `kind` then picks major, minor or pentatonic on that key's
    /// notes.
    Scale { root: Option<u8>, kind: ScaleKind },
    /// The nearest semitone.
    Chromatic,
}

/// Everything that decides a corrected take.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TuneSpec {
    /// A preset's key, or "custom": names the stored result.
    pub name: &'static str,
    pub target: TuneTarget,
    pub options: TuneOptions,
}

impl From<TuneMode> for TuneSpec {
    fn from(mode: TuneMode) -> Self {
        mode.spec()
    }
}

/// A pitch-corrected version of a take.
#[derive(Clone, Debug)]
pub struct TunedTake {
    /// Median unsigned deviation from the guide, before and after rendering,
    /// on the same voiced frames. No rounding to the karaoke score bands.
    pub error_cents: Option<(f32,f32)>,
    pub asset: Asset,
    /// Pitch of the corrected voice, on the song's timeline.
    pub pitch: PitchTrack,
    /// What the correction did. `None` when an earlier result was reused.
    pub report: Option<TuneReport>,
    /// Notes were pulled to the original melody (true) or, where the song
    /// has too little melody to go by, decided without it (false).
    pub followed_melody: bool,
    /// The key notes were pulled into, in the key the take was sung in.
    pub scale: Option<Scale>,
    /// The notes that were sung and where each was put, on the song's
    /// timeline.
    pub notes: Vec<Note>,
    /// Unvoiced spans (s, t, breaths) left out of the correction, on the
    /// song's timeline; none when that protection is off.
    pub unvoiced: Vec<(f64, f64)>,
    /// The corrected voice itself: mono, at the take's rate.
    pub voice: Arc<Vec<f32>>,
    /// What the take was taken for.
    pub found: Found,
}

/// The take being worked on, listened to once (its pitch, its consonants),
/// with the last correction made of it: after a change to one note only
/// the part around it is corrected again. The results are the same as
/// without it.
#[derive(Default)]
pub struct Listened {
    heard: Mutex<Option<(String, Arc<ams_tune::Recording>)>>,
    /// The sound of a take that is in memory already: its id and rate.
    known: Option<(String, Arc<Vec<f32>>, u32)>,
}

impl Listened {
    /// For the take with this id, whose sound (its file, as mono) the
    /// caller keeps anyway: then there is only one of it.
    pub fn sharing(id: String, samples: Arc<Vec<f32>>, rate: u32) -> Self {
        Listened { heard: Mutex::default(), known: Some((id, samples, rate)) }
    }

    /// Whoever asks while the take is being listened to waits for that.
    pub fn to(&self, dir: &ProjectDir, take: &Asset) -> Result<Arc<ams_tune::Recording>> {
        let mut kept = self.heard.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, recording)) = kept.as_ref().filter(|(id, _)| *id == take.id) {
            return Ok(recording.clone());
        }
        let (samples, rate) = match self.known.as_ref().filter(|(id, ..)| *id == take.id) {
            Some((_, samples, rate)) => (samples.clone(), *rate),
            None => read_mono(dir, take).map(|(samples, rate)| (Arc::new(samples), rate))?,
        };
        let recording = Arc::new(ams_tune::Recording::new(samples, rate)?);
        *kept = Some((take.id.clone(), recording.clone()));
        Ok(recording)
    }
}

/// What a correction took the take for: to tell the singer, and for what is
/// made from the corrected voice.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// The key the corrected voice is in, as far as it was looked for.
    pub key: Option<Scale>,
    /// Without the original's melody: that key was heard in the song.
    pub heard: bool,
    /// Without the original's melody: the take was put right in a key of its
    /// own, this many semitones above the song's (an octave aside).
    pub own_key: Option<i32>,
    /// Beside the original's melody: how each line was sung.
    pub lines: Vec<Line>,
}

impl Found {
    /// Lines that were moved to the melody as a whole, by about a semitone
    /// or more: where they begin and how many semitones they were above it.
    pub fn moved(&self) -> Vec<(f64, i32)> {
        self.lines.iter().filter(|l| l.follows).map(|l| (l.start_secs, Self::semitones(l))).filter(|(_, by)| *by != 0).collect()
    }

    /// Whole semitones a line is off; less than most of one is only out of
    /// tune.
    fn semitones(line: &Line) -> i32 {
        if line.lean.abs() < 0.75 { 0 } else { line.lean.round() as i32 }
    }

    /// The same for the take as a whole: every line of it that is the
    /// melody was sung in one other key.
    pub fn moved_whole(&self) -> Option<i32> {
        let mut by = self.lines.iter().filter(|l| l.follows).map(Self::semitones);
        let first = by.next().filter(|by| *by != 0)?;
        by.all(|b| b == first).then_some(first)
    }

    /// Where lines begin that were left on the singer's own notes: a second
    /// voice, or another tune.
    pub fn own_lines(&self) -> Vec<f64> {
        self.lines.iter().filter(|l| l.own).map(|l| l.start_secs).collect()
    }
}

/// Seconds of reference melody below which a song is tuned without it.
const MIN_MELODY_SECS: f64 = 5.0;

/// Version of the correction, in the parameters of every stored result:
/// results of an earlier version are not reused (and are deleted once a
/// new one is stored). 2: glides between notes, drift, splits and joins,
/// unvoiced sound left alone.
/// 6: pitch-class-safe reference matching and drift compensation.
/// 7: stable note targets and hysteresis on noisy voiced/unvoiced boundaries.
/// 8: notes decided together with the singer's own offset, on the song's
/// tuning; the original followed line by line wherever it is sung; steadier
/// cycle marks, the air of the voice kept, note ends moved whole.
/// 9: a second voice and a line in the key of its section stay where they
/// were sung; notes the original is silent at, accidentals, a take in a key
/// of its own.
/// 10: that with the sound of 8 as it was finished: no air added to a clean
/// voice, a constant offset in the recording ignored.
const TUNE_ENGINE: u32 = 10;

/// The original singer's melody as this singer sings it: where each line
/// was sung, how far off it is as a whole, and nothing where another tune
/// (or none) is sung. Only the lookup moves, never the recorded samples.
/// `limit` is how far a single note may be corrected; `key` is the song's,
/// as sung.
fn followed(melody: &PitchTrack, sung: &PitchTrack, key_shift: f32, limit: f32, key: Option<&Key>) -> Followed {
    // A line that is all equally far off is out of tune, not on other
    // notes, however far; but asked for a light touch, it stays light.
    let lean = if limit >= 1.0 { MAX_LEAN } else { limit };
    follow(melody, sung, key_shift, MAX_LAG_SECS, lean, key)
}

/// `melody` with a key change.
fn in_key(melody: &PitchTrack, key_shift: f32) -> PitchTrack {
    let mut melody = melody.clone();
    melody.midi.iter_mut().filter(|m| **m > 0.0).for_each(|m| *m += key_shift);
    melody
}

/// Seconds sung where the original sings too, but not its melody.
fn other_tune_secs(guide: &Followed, melody: &PitchTrack, sung: &PitchTrack) -> f64 {
    let sings = |secs: f64| melody.at(secs).is_some();
    guide.lines.iter().filter(|l| !l.follows && !l.own).map(|line| {
        (0..sung.len()).filter(|i| sung.midi[*i] > 0.0 && (line.start_secs..line.end_secs).contains(&sung.time(*i)) && sings(sung.time(*i))).count() as f64 * sung.hop_secs
    }).sum()
}

/// The parts of the original melody that can be relied on.
fn reliable(melody: &PitchTrack) -> PitchTrack {
    let mut reliable = melody.clone();
    for (i, m) in reliable.midi.iter_mut().enumerate() {
        if reliable.confidence.get(i).is_some_and(|c| *c < 0.80) { *m = 0.0; }
    }
    reliable.cleaned(0.06)
}

fn reference_digest(guide: &Followed) -> std::io::Result<String> {
    let track = &guide.melody;
    let mut buf = Vec::with_capacity(16 + track.len() * 4 + guide.lines.len() * 4);
    for line in &guide.lines {
        buf.extend_from_slice(&line.lean.to_le_bytes());
        buf.push(u8::from(line.follows) + 2 * u8::from(line.own));
    }
    buf.extend_from_slice(&track.hop_secs.to_le_bytes());
    buf.extend_from_slice(&track.offset_secs.to_le_bytes());
    for m in &track.midi { buf.extend_from_slice(&m.to_le_bytes()); }
    ams_core::integrity::sha256_hex(buf.as_slice())
}

#[test]
fn automatic_reference_tracks_opposite_phrase_delays_but_respects_manual_timing() {
    let mut guide = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![0.;480], confidence: vec![1.;480] };
    let mut voice = guide.clone();
    for (start, delta) in [(25usize, 12isize), (250, -10)] {
        for j in 0..150 {
            let m = [60., 64., 62.][j / 50];
            guide.midi[start+j] = m;
            voice.midi[(start+j).checked_add_signed(delta).unwrap()] = m + 14.4;
        }
    }
    guide.midi[430..450].fill(72.0);
    guide.confidence[430..450].fill(0.42);
    let found = followed(&reliable(&guide), &voice, 2., 3., None);
    let aligned = found.melody.clone();
    assert_eq!(aligned.at(0.28), None);
    assert_eq!(aligned.at(0.80), Some(60.));
    assert_eq!(aligned.at(2.94), Some(64.));
    assert_eq!(aligned.at(4.4), None);
    // What notes moved by hand are held against (see `ams_tune`).
    assert_eq!(found.raw.at(0.80), Some(64.));
    let whole = |melody: &PitchTrack| Followed { melody: melody.clone(), ..Default::default() };
    assert_ne!(reference_digest(&whole(&aligned)).unwrap(), reference_digest(&whole(&guide)).unwrap());
}

fn matched_error(reference: &PitchTrack, raw: &PitchTrack, rendered: &PitchTrack, shift: f32) -> Option<(f32,f32)> {
    let (mut before,mut after) = (Vec::new(),Vec::new());
    for (i,&m) in reference.midi.iter().enumerate() {
        if m <= 0.0 { continue; }
        let t = reference.time(i);
        if let (Some(a),Some(b)) = (raw.at(t),rendered.at(t)) {
            let error = |v: f32| { let d = v-m-shift; (d - 12. * (d/12.).round()).abs() * 100. };
            before.push(error(a));
            after.push(error(b));
        }
    }
    let i = before.len()/2;
    (i >= 25).then(|| (*before.select_nth_unstable_by(i, f32::total_cmp).1, *after.select_nth_unstable_by(i, f32::total_cmp).1))
}

#[test]
fn tuning_reference_follows_consistent_lag_but_does_not_move_the_take() {
    let mut reference = PitchTrack { hop_secs: 0.01, offset_secs: 0., ..Default::default() };
    for _ in 0..4 {
        for p in [60.,64.,61.,67.,0.] { reference.midi.extend(vec![p;50]); }
    }
    reference.confidence = vec![1.;reference.midi.len()];
    let mut sung = reference.clone();
    sung.offset_secs = 0.09;
    for m in &mut sung.midi { if *m>0. { *m += 12.35; } }
    let read = followed(&reference,&sung,0.,2.,None);
    assert!(read.lines.iter().all(|l| l.follows && (l.lag_secs-0.09).abs()<0.011));
    let mut tuned = reference.clone();
    tuned.offset_secs = sung.offset_secs;
    let (a,b) = matched_error(&read.melody,&sung,&tuned,0.).unwrap();
    assert!((a-35.).abs()<0.1 && b<0.1);
    assert!(followed(&reference,&reference,0.,2.,None).lines.iter().all(|l| l.lag_secs==0.));
}

/// The key a scale target means, in the key the take was sung in.
pub fn resolve_scale(root: Option<u8>, kind: ScaleKind, melody: &PitchTrack, take: &StoredTake, key_shift: f32) -> Scale {
    let shift = key_shift.round() as i32;
    if let Some(root) = root {
        return Scale { root, kind }.shifted(shift);
    }
    // Estimated: from the original melody (moved to the key sung in), else
    // from the take itself, else C.
    let found = ams_tune::estimate_scale(melody).map(|(s, _)| s.shifted(shift)).or_else(|| ams_tune::estimate_scale(&take.pitch).map(|(s, _)| s));
    found.map_or(Scale { root: 0, kind }, |found| in_kind(found, kind))
}

/// The scale of `kind` on the notes of the key `found`.
fn in_kind(found: Scale, kind: ScaleKind) -> Scale {
    // A major key and its relative minor have the same notes.
    let major_root = match found.kind {
        ScaleKind::Minor => (found.root + 3) % 12,
        _ => found.root,
    };
    match kind {
        ScaleKind::Minor => Scale { root: (major_root + 9) % 12, kind },
        _ => Scale { root: major_root, kind },
    }
}

/// The keys a song goes through, as scales of `kind`.
fn in_kinds(key: &Key, kind: ScaleKind) -> Vec<(f64, Scale)> {
    key.sections.iter().map(|(from, scale)| (*from, in_kind(*scale, kind))).collect()
}

const TONALITY_ANALYZER: &str = "ams-sing.tonality";
/// 2: moment by moment as well, for songs that change their key.
const TONALITY_VERSION: u32 = 2;

/// Key and tuning of the song's accompaniment, from cache when available.
/// `None` when there is no accompaniment or nothing to hear in it.
fn tonality(dir: &ProjectDir) -> Option<Tonality> {
    let backing = find_parts(dir)?.accompaniment;
    if let Some(cached) = dir.cached_analysis::<Option<Tonality>>(&backing, TONALITY_ANALYZER, TONALITY_VERSION) {
        return cached.data;
    }
    let mut reader = dir.open_asset(&backing).ok()?;
    let (channels, rate) = (reader.info().channels.max(1) as usize, reader.info().sample_rate);
    let mut mono = Vec::new();
    while let Some(chunk) = reader.next_chunk().ok()? {
        mono.extend(chunk.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
    }
    let data = Tonality::of(&mono, rate);
    let confidence = data.as_ref().map(|t| t.agreement);
    // Only a cache: without it the song is listened to again next time.
    let _ = dir.store_analysis(&backing, &Analysis { analyzer: TONALITY_ANALYZER.into(), analyzer_version: TONALITY_VERSION, provenance: Provenance::Estimated, confidence, data: data.clone() });
    data
}

/// Key and tuning of the song, to correct a voice by while it is singing.
/// The first time the whole accompaniment is listened to, which takes a
/// moment: not for the UI thread.
pub fn song_key(dir: &ProjectDir, melody: &PitchTrack) -> Option<Key> {
    estimate_key(Some(melody), tonality(dir).as_ref(), &[])
}

/// Delete stored results of `process`/`output` made from `from`, apart
/// from `keep`. Returns how many went.
fn prune_derived(dir: &mut ProjectDir, from: &str, process: &str, output: &str, keep: &str) -> usize {
    let gone: Vec<Asset> = dir
        .project
        .assets
        .iter()
        .filter(|a| a.id != keep && a.derived.as_ref().is_some_and(|d| d.from == from && d.process == process && d.output == output))
        .cloned()
        .collect();
    for asset in &gone {
        let _ = std::fs::remove_file(dir.asset_path(asset));
    }
    dir.project.assets.retain(|a| !gone.iter().any(|g| g.id == a.id));
    gone.len()
}

/// A stored recording as mono samples and its rate.
fn read_mono(dir: &ProjectDir, asset: &Asset) -> Result<(Vec<f32>, u32)> {
    let audio = ams_media::decode_all(&dir.asset_path(asset))?;
    let mono = audio.samples.chunks_exact(audio.channels.max(1)).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
    Ok((mono, audio.sample_rate))
}

/// The notes of the take as sung, on the song's timeline, with nothing
/// corrected: what there is to edit when the correction is off.
pub fn take_notes(dir: &ProjectDir, take: &StoredTake) -> Result<Vec<Note>> {
    take_notes_heard(dir, take, &Listened::default())
}

/// [`take_notes`] of a take that may have been listened to before.
pub fn take_notes_heard(dir: &ProjectDir, take: &StoredTake, listened: &Listened) -> Result<Vec<Note>> {
    let off = TuneOptions { strength: 0.0, ..TuneOptions::natural() };
    let (notes, _) = listened.to(dir, &take.asset)?.analyse(Target::Chromatic, &off, &[]);
    Ok(notes.into_iter().map(|n| n.moved_by(take.song_start_secs)).collect())
}

/// Pitch-correct the take and store the result as a derived asset next to
/// the untouched recording. The same request again reuses the stored
/// result; of custom settings only the latest result is kept. `key_shift`
/// is the karaoke key change in semitones: the melody the singer was
/// following.
pub fn tune_take(dir: &mut ProjectDir, take: &StoredTake, melody: &PitchTrack, spec: impl Into<TuneSpec>, key_shift: f32) -> Result<TunedTake> {
    tune_take_edited(dir, take, melody, spec, key_shift, &[])
}

/// [`tune_take`] with changes made by hand to single notes. `edits` are in
/// the take's own time (seconds from its first sample), so they stay with
/// their notes when the take is moved against the song. A result with
/// edits is stored like a custom one: only the latest is kept.
pub fn tune_take_edited(dir: &mut ProjectDir, take: &StoredTake, melody: &PitchTrack, spec: impl Into<TuneSpec>, key_shift: f32, edits: &[NoteEdit]) -> Result<TunedTake> {
    correct_take(dir, take, melody, spec, key_shift, edits, &Listened::default())?.store(dir, take)
}

/// A take corrected in memory, not stored yet.
pub struct CorrectedTake {
    made: Arc<ams_tune::Corrected>,
    rate: u32,
    derivation: Derivation,
    /// What was followed: the melody and what was found about its lines.
    guide: Option<Followed>,
    /// Seconds sung where the original sings another tune.
    other_tune_secs: f64,
    timing: bool,
    key_shift: f32,
    followed_melody: bool,
    scale: Option<Scale>,
    found: Found,
}

/// The first half of [`tune_take_edited`]: decide where the notes go and
/// make the sound. `listened` keeps what the next change can use again.
pub fn correct_take(dir: &ProjectDir, take: &StoredTake, melody: &PitchTrack, spec: impl Into<TuneSpec>, key_shift: f32, edits: &[NoteEdit], listened: &Listened) -> Result<CorrectedTake> {
    let spec = spec.into();
    let edits: Vec<NoteEdit> = edits.iter().filter(|e| !e.is_empty()).copied().collect();
    let output = if edits.is_empty() { spec.name } else { "custom" };
    let automatic = spec.target == TuneTarget::AutoMelody;
    let timing = !edits.iter().any(NoteEdit::retimed);
    let trusted = automatic.then(|| reliable(melody));
    let melody = trusted.as_ref().unwrap_or(melody);
    let enough_melody = if automatic { melody.voiced_frames() > 0 } else {
        melody.voiced_frames() as f64 * melody.hop_secs >= MIN_MELODY_SECS
    };
    let followed_melody = (automatic || spec.target == TuneTarget::Melody) && enough_melody;
    let corrects = spec.options.strength > 0.0;
    // The song as this singer was to sing it.
    let backing = if corrects { tonality(dir).map(|t| t.shifted(key_shift)) } else { None };
    let mut found = Found::default();
    let guide = followed_melody.then(|| {
        let key = estimate_key(Some(&in_key(melody, key_shift)), backing.as_ref(), &[]);
        let guide = followed(melody, &take.pitch, key_shift, spec.options.max_correction, key.as_ref());
        if corrects {
            found = Found { key: key.map(|key| key.scale), lines: guide.lines.clone(), ..Default::default() };
        }
        guide
    });
    let recording = listened.to(dir, &take.asset)?;
    // No singer to follow: the notes are decided from the take as a whole,
    // on the tuning and in the key of the song as far as it can be heard.
    let mut scale = None;
    let mut grid = None;
    let mut key = None;
    if !followed_melody && !automatic {
        let tuning = backing.as_ref().map_or(0.0, Tonality::trusted_tuning);
        let chosen = match spec.target {
            TuneTarget::Scale { root: Some(root), kind } => Some(Scale { root, kind }.shifted(key_shift.round() as i32)),
            _ => None,
        };
        if let Some(chosen) = chosen {
            // The key that was chosen, and where the song leaves it.
            let heard = estimate_key(None, backing.as_ref(), &[]).filter(|key| in_kind(key.scale, chosen.kind) == chosen);
            let keys = heard.map_or_else(|| vec![(0.0, chosen)], |key| in_kinds(&key, chosen.kind));
            (scale, grid) = (Some(chosen), Some(Grid::only(&keys, tuning)));
            found.key = scale;
        } else {
            if corrects || matches!(spec.target, TuneTarget::Scale { .. }) {
                let as_sung = TuneOptions { strength: 0.0, ..spec.options };
                let (sung, _) = recording.analyse(Target::Chromatic, &as_sung, &[]);
                let sung: Vec<Note> = sung.into_iter().map(|n| n.moved_by(take.song_start_secs)).collect();
                key = estimate_key(Some(&in_key(melody, key_shift)), backing.as_ref(), &sung);
            }
            // A take in a key of its own is put right in that key.
            let sung_in = key.as_ref().map(|key| key.own.map_or_else(|| key.clone(), |by| key.transposed(by)));
            if let (true, Some(key)) = (corrects, &sung_in) {
                found = Found { key: Some(key.scale), heard: key.heard, own_key: key.own, ..Default::default() };
            }
            (scale, grid) = match (spec.target, sung_in) {
                (TuneTarget::Scale { kind, .. }, sung_in) => {
                    let c = Scale { root: 0, kind };
                    let keys = sung_in.as_ref().map_or_else(|| vec![(0.0, c)], |key| in_kinds(key, kind));
                    // An estimated key is a strong hint, not a rule; five
                    // notes only is what was asked for.
                    let grid = if kind == ScaleKind::Pentatonic { Grid::only(&keys, tuning) } else { Grid::leaning(&keys, tuning) };
                    (Some(sung_in.map_or(c, |key| in_kind(key.scale, kind))), Some(grid))
                }
                (_, None) => (None, Some(Grid::chromatic(tuning))),
                // Meant to follow the singer: the key is the next best thing.
                (TuneTarget::Melody, Some(key)) => (None, Some(Grid::leaning(&key.sections, tuning))),
                // Any semitone; the key only tells how far off the singer is.
                (_, Some(key)) => (None, Some(Grid::leaning(&key.sections, tuning).freely())),
            };
        }
    }
    let grid = grid.map(|grid| grid.moved_by(-take.song_start_secs));
    let mut options = spec.options;
    if automatic && !followed_melody { options.strength = 0.0; }
    let derivation = Derivation {
        from: take.asset.id.clone(),
        process: "tune".into(),
        output: output.into(),
        model: String::new(),
        model_sha256: String::new(),
        params: {
            let target = match (followed_melody, scale) {
                (true, _) => "melody",
                (false, Some(_)) => "scale",
                (false, None) => "chromatic",
            };
            let mut params = serde_json::json!({
                "target": target,
                "strength": options.strength,
                "retune_ms": options.retune_ms,
                "max_correction": options.max_correction,
                "song_start_secs": take.song_start_secs,
                "engine": TUNE_ENGINE,
            });
            // The same recording can be used with a revised reference.
            if let Some(guide) = &guide {
                params["reference_sha256"] = serde_json::json!(reference_digest(guide)?);
            }
            if let Some(grid) = guide.as_ref().map_or(grid.as_ref(), |guide| guide.grid.as_ref()) {
                params["grid"] = serde_json::json!(grid);
            }
            if automatic { params["auto_reference"] = serde_json::json!(1); }
            // Recorded when they are not what the presets use.
            if options.drift > 0.0 {
                params["drift"] = serde_json::json!(options.drift);
            }
            if !options.protect_unvoiced {
                params["protect_unvoiced"] = serde_json::json!(false);
            }
            // Only recorded when the key was changed, so results stored
            // before key change existed are still found.
            if followed_melody && key_shift != 0.0 {
                params["key_shift"] = serde_json::json!(key_shift);
            }
            if let Some(scale) = scale {
                params["scale"] = serde_json::json!({ "root": scale.root, "kind": scale.kind.key() });
            }
            // Likewise vibrato: only when it differs from what the presets
            // implied (kept with a retune time, flattened without).
            let implied = if options.retune_ms > 0.0 { 1.0 } else { 0.0 };
            if (options.vibrato - implied).abs() > 1e-4 {
                params["vibrato"] = serde_json::json!(options.vibrato);
            }
            if !edits.is_empty() {
                params["notes"] = serde_json::json!(edits);
            }
            params
        },
    };
    let target = match (&guide, grid) {
        (Some(guide), _) => Target::Followed { guide, offset_secs: take.song_start_secs, key_shift },
        (None, Some(grid)) => Target::Grid(grid),
        // Automatic, without a melody to rely on: nothing is moved.
        (None, None) => Target::Reference { melody, offset_secs: take.song_start_secs, key_shift },
    };
    let made = recording.correct(target, &options, &edits);
    // Lines that are not the original's melody were left alone too.
    let other_tune_secs = guide.as_ref().filter(|_| timing).map_or(0.0, |guide| other_tune_secs(guide, melody, &take.pitch));
    Ok(CorrectedTake { made, rate: recording.rate(), derivation, guide, other_tune_secs, timing, key_shift, followed_melody, scale, found })
}

impl CorrectedTake {
    /// The corrected voice: mono, at the take's rate.
    pub fn voice(&self) -> &Arc<Vec<f32>> {
        &self.made.audio
    }

    /// The notes that were found, on the song's timeline.
    pub fn notes(&self, take: &StoredTake) -> Vec<Note> {
        self.made.notes.iter().map(|n| n.moved_by(take.song_start_secs)).collect()
    }

    /// The second half of [`tune_take_edited`]: store it with the project
    /// and measure its pitch.
    pub fn store(self, dir: &mut ProjectDir, take: &StoredTake) -> Result<TunedTake> {
        let notes = self.notes(take);
        let CorrectedTake { made, rate, derivation, guide, other_tune_secs, timing, key_shift, followed_melody, scale, found } = self;
        let voice = made.audio.clone();
        let (asset, report) = match dir.find_derived(&derivation).cloned() {
            Some(asset) => (asset, None),
            None => {
                let custom = derivation.output == "custom";
                let file = dir.root.join(format!("tuned-{}.wav", ams_project::now_ms()));
                ams_media::write_wav(&file, &AudioBuffer { sample_rate: rate, channels: 1, samples: voice.to_vec() }, BitDepth::F32, false)?;
                let stored = dir.add_derived(&file, derivation);
                let _ = std::fs::remove_file(&file);
                let asset = stored?.asset;
                if custom {
                    prune_derived(dir, &take.asset.id, "tune", "custom", &asset.id);
                }
                prune_older_engine(dir, &take.asset.id);
                let mut report = made.report.clone();
                report.skipped_secs += other_tune_secs;
                (asset, Some(report))
            }
        };
        let mut pitch = track_pitch(&voice, rate, HOP_SECS)?;
        pitch.offset_secs += take.song_start_secs;
        let error_cents = guide.filter(|_| timing).and_then(|g| matched_error(&g.melody, &take.pitch, &pitch, key_shift));
        let unvoiced = made.unvoiced.iter().map(|(a, b)| (a + take.song_start_secs, b + take.song_start_secs)).collect();
        Ok(TunedTake { error_cents, asset, pitch, report, followed_melody, scale, notes, unvoiced, found, voice })
    }
}

/// Delete corrected versions of `from` made by an earlier version of the
/// correction: they are never asked for again.
fn prune_older_engine(dir: &mut ProjectDir, from: &str) {
    let engine = serde_json::json!(TUNE_ENGINE);
    let gone: Vec<Asset> = dir.project.assets.iter().filter(|a| a.derived.as_ref().is_some_and(|d| d.from == from && d.process == "tune" && d.params.get("engine") != Some(&engine))).cloned().collect();
    for asset in &gone {
        let _ = std::fs::remove_file(dir.asset_path(asset));
    }
    dir.project.assets.retain(|a| !gone.iter().any(|g| g.id == a.id));
}

/// The take (or its corrected version) through the vocal chain: stereo at
/// the take's rate, frame 0 = the take's frame 0, possibly longer (effect
/// tails). Nothing is stored; the result is meant for [`mix_take_with`].
/// Noise reduction finds the pauses from the take's pitch (correction
/// moves notes in pitch, not in time).
pub fn vocal_chain(dir: &ProjectDir, take: &StoredTake, tuned: Option<&Asset>, chain: &ChainSettings, pan: f32) -> Result<(AudioBuffer, VocalReport)> {
    let (mono, rate) = read_mono(dir, tuned.unwrap_or(&take.asset))?;
    Ok(voice_through_chain(&mono, rate, take, chain, pan))
}

/// [`vocal_chain`] of a voice at hand (the take, or it corrected).
pub fn voice_through_chain(voice: &[f32], rate: u32, take: &StoredTake, chain: &ChainSettings, pan: f32) -> (AudioBuffer, VocalReport) {
    let (samples, report) = ams_dsp::fx::process_vocal_with(voice, rate, chain, pan, Some(&take.pitch_from_its_start()));
    (AudioBuffer { sample_rate: rate, channels: 2, samples }, report)
}

/// How a part moved by `semitones` (the karaoke key change) is listed in the
/// project.
pub fn key_change(part: &Asset, semitones: i32) -> Derivation {
    Derivation {
        from: part.id.clone(),
        process: "key-change".into(),
        output: format!("{semitones:+}"),
        model: String::new(),
        model_sha256: String::new(),
        params: serde_json::json!({ "semitones": semitones, "method": "phase-vocoder-1" }),
    }
}

/// The accompaniment moved by `semitones` (the karaoke key change), stored
/// as a derived asset with the accompaniment's rate and length. The same
/// request again reuses the stored result; zero is the accompaniment itself.
pub fn shifted_backing(dir: &mut ProjectDir, parts: &SongParts, semitones: i32) -> Result<Asset> {
    if semitones == 0 {
        return Ok(parts.accompaniment.clone());
    }
    let derivation = key_change(&parts.accompaniment, semitones);
    if let Some(asset) = dir.find_derived(&derivation).cloned() {
        return Ok(asset);
    }
    let audio = ams_media::decode_all(&dir.asset_path(&parts.accompaniment))?;
    let samples = ams_dsp::pitch_shift(&audio.samples, audio.channels, audio.sample_rate, semitones as f32)?;
    let file = dir.root.join(format!("key-{}.flac", ams_project::now_ms()));
    ams_media::write_flac(&file, &AudioBuffer { sample_rate: audio.sample_rate, channels: audio.channels, samples }, BitDepth::I24, false)?;
    let stored = dir.add_derived(&file, derivation);
    let _ = std::fs::remove_file(&file);
    Ok(stored?.asset)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixSettings {
    /// Added to the automatic vocal level, in dB.
    pub vocal_trim_db: f32,
    /// Where the voice sits, -1 (left) ..= +1 (right).
    pub vocal_pan: f32,
    /// Level of the accompaniment, dB.
    pub backing_db: f32,
    pub backing_pan: f32,
    pub mute_backing: bool,
    pub mute_vocal: bool,
    /// Level of the original singer in the result; `None` leaves them out.
    pub guide_vocal_db: Option<f32>,
    pub target_lufs: f64,
    pub ceiling_dbtp: f64,
    /// Reach the loudness target with a limiter instead of stopping where
    /// the peaks allow.
    pub limiter: bool,
}

impl Default for MixSettings {
    fn default() -> Self {
        // -14 LUFS / -1 dBTP: the level music streaming services play at.
        MixSettings { vocal_trim_db: 0.0, vocal_pan: 0.0, backing_db: 0.0, backing_pan: 0.0, mute_backing: false, mute_vocal: false, guide_vocal_db: None, target_lufs: -14.0, ceiling_dbtp: -1.0, limiter: false }
    }
}

#[derive(Clone, Debug)]
pub struct MixReport {
    /// L/R sample peaks before master processing. Absent for a muted track.
    pub vocal_peaks: Option<[f32; 2]>,
    pub backing_peaks: Option<[f32; 2]>,
    /// Gain applied to the take so that it sits level with the backing.
    pub vocal_gain_db: f32,
    pub loudness: LoudnessReport,
    pub duration_secs: f64,
}

/// Set the project's track states for the finished song (take plus
/// accompaniment; original and separated lead muted) and render it at a
/// standard loudness. The automatic vocal level matches the take's
/// integrated loudness to the accompaniment's. With `tuned`, the
/// pitch-corrected voice is used in place of the raw take; with `key_backing`
/// (see [`shifted_backing`]), that accompaniment in place of the original.
pub fn mix_take(
    dir: &mut ProjectDir,
    parts: &SongParts,
    take: &StoredTake,
    tuned: Option<&Asset>,
    key_backing: Option<&Asset>,
    settings: MixSettings,
) -> Result<(AudioBuffer, MixReport)> {
    mix_take_with(dir, parts, take, tuned, key_backing, None, settings)
}

/// [`mix_take`], with `voice` (from [`vocal_chain`]) in place of the take:
/// it already holds the correction, the effects and the pan, and its own
/// loudness sets the automatic vocal level.
pub fn mix_take_with(
    dir: &mut ProjectDir,
    parts: &SongParts,
    take: &StoredTake,
    tuned: Option<&Asset>,
    key_backing: Option<&Asset>,
    voice: Option<&AudioBuffer>,
    settings: MixSettings,
) -> Result<(AudioBuffer, MixReport)> {
    mix_routed(dir,parts,take,tuned,key_backing,voice,settings,&[],None)
}

/// Extra tracks are already prepared for this render. They never enter the
/// karaoke deck, guide path, or the document's permanent source track list.
pub fn mix_routed(
    dir: &mut ProjectDir,
    parts: &SongParts,
    take: &StoredTake,
    tuned: Option<&Asset>,
    key_backing: Option<&Asset>,
    voice: Option<&AudioBuffer>,
    settings: MixSettings,
    extra: &[ams_project::Track],
    bus: Option<&mut ams_render::Bus<'_>>,
) -> Result<(AudioBuffer, MixReport)> {
    let (backing, _, _) = dir.stats(&parts.accompaniment)?;
    let voice_lufs = match voice {
        Some(audio) => ams_render::measure(audio)?.0,
        None => dir.stats(&take.asset)?.0.integrated_lufs,
    };
    let vocal_gain_db = match (backing.integrated_lufs, voice_lufs) {
        (Some(b), Some(v)) => ((b - v) as f32).clamp(-24.0, 24.0),
        _ => 0.0,
    } + settings.vocal_trim_db;
    for track in dir.project.tracks.iter_mut() {
        let plays = |id: &str| track.clips.iter().any(|c| c.asset_id == id);
        if track.id == take.track_id {
            track.mute = settings.mute_vocal;
            track.gain_db = vocal_gain_db;
            // A processed voice is already panned.
            track.pan = if voice.is_some() { 0.0 } else { settings.vocal_pan.clamp(-1.0, 1.0) };
        } else if plays(&parts.accompaniment.id) {
            track.mute = settings.mute_backing;
            track.pan = settings.backing_pan.clamp(-1.0, 1.0);
            track.gain_db = settings.backing_db;
        } else if plays(&parts.vocals.id) {
            track.mute = settings.guide_vocal_db.is_none();
            track.gain_db = settings.guide_vocal_db.unwrap_or(0.0);
        } else {
            track.mute = true;
        }
        track.solo = false;
    }
    // The corrected voice has the take's length and rate, so it can stand in
    // for it on the take's track just for this render; the project keeps
    // pointing at the original recording.
    let swap = |dir: &mut ProjectDir, id: &str| {
        if let Some(clip) = dir.project.tracks.iter_mut().find(|t| t.id == take.track_id).and_then(|t| t.clips.first_mut()) {
            clip.asset_id = id.to_string();
        }
    };
    // A processed voice already contains the correction.
    if let Some(asset) = tuned.filter(|_| voice.is_none()) {
        swap(dir, &asset.id);
    }
    // Likewise the key-changed accompaniment: same rate and length.
    let swap_backing = |dir: &mut ProjectDir, from: &str, to: &str| {
        for clip in dir.project.tracks.iter_mut().flat_map(|t| t.clips.iter_mut()).filter(|c| c.asset_id == from) {
            clip.asset_id = to.to_string();
        }
    };
    let other_backing = key_backing.filter(|b| b.id != parts.accompaniment.id);
    if let Some(asset) = other_backing {
        swap_backing(dir, &parts.accompaniment.id, &asset.id);
    }
    let replace: Vec<ams_render::Replacement> = voice.map(|audio| ams_render::Replacement { asset_id: &take.asset.id, audio }).into_iter().collect();
    let rendered = ams_render::render_routed(dir, &replace, extra, bus);
    if let Some(asset) = other_backing {
        swap_backing(dir, &asset.id, &parts.accompaniment.id);
    }
    swap(dir, &take.asset.id);
    let (mut mix, levels) = rendered?;
    let peaks = |id: &str| levels.track_peaks.iter().find(|(t, _)| t == id).map(|p| p.1);
    let vocal_peaks = peaks(&take.track_id);
    let backing_peaks = dir.project.tracks.iter()
        .find(|t| t.clips.iter().any(|c| c.asset_id == parts.accompaniment.id))
        .and_then(|t| peaks(&t.id));
    let loudness = ams_render::master(&mut mix, settings.target_lufs, settings.ceiling_dbtp, settings.limiter)?;
    let duration_secs = mix.duration_secs();
    Ok((mix, MixReport { vocal_peaks, backing_peaks, vocal_gain_db, loudness, duration_secs }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Wav,
    Flac,
    Mp3,
    M4a,
    Alac,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Wav => "wav",
            ExportFormat::Flac => "flac",
            ExportFormat::Mp3 => "mp3",
            ExportFormat::M4a | ExportFormat::Alac => "m4a",
        }
    }

    /// MP3 and M4A are encoded by FFmpeg and need it installed.
    pub fn needs_ffmpeg(self) -> bool {
        matches!(self, ExportFormat::Mp3 | ExportFormat::M4a | ExportFormat::Alac)
    }
}

/// Exactly what file to write: container, sample format and sample rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportSpec {
    pub format: ExportFormat,
    /// Sample format of lossless files. FLAC stores integers (16 or 24
    /// bit); WAV can also hold 32-bit float. Ignored for MP3 and AAC.
    pub depth: BitDepth,
    /// Output sample rate; `None` keeps the mix's own. A higher rate is a
    /// band-limited resampling: it adds headroom for later processing and
    /// matches high-resolution players, but no detail the mix did not have.
    pub sample_rate: Option<u32>,
}

impl ExportSpec {
    pub fn needs_ffmpeg(self) -> bool {
        self.format.needs_ffmpeg() || (self.format == ExportFormat::Flac && self.sample_rate.is_some_and(|r| r > 96_000))
    }

    /// The format at 24 bit and the mix's own rate.
    pub fn of(format: ExportFormat) -> Self {
        ExportSpec { format, depth: BitDepth::I24, sample_rate: None }
    }
}

/// Write a finished mix. Lossless formats are 24-bit.
pub fn export_mix(mix: &AudioBuffer, out: &Path, format: ExportFormat) -> Result<()> {
    export_as(mix, out, ExportSpec::of(format))
}

/// Write a finished mix as `spec` says.
pub fn export_as(mix: &AudioBuffer, out: &Path, spec: ExportSpec) -> Result<()> {
    export_tagged(mix, out, spec, &Tags::default())
}

/// [`export_as`], with title, lyrics and comment written into the file where
/// players read them (ID3 USLT in MP3 and WAV, LYRICS in FLAC, ©lyr in M4A).
pub fn export_tagged(mix: &AudioBuffer, out: &Path, spec: ExportSpec, tags: &Tags) -> Result<()> {
    export_tagged_checked(mix, out, spec, tags, || Ok(()))
}

/// The UI stages output privately and can stop between resampling blocks
/// and before invoking a codec. A running codec must still return before
/// the temporary directory can be removed.
pub fn export_tagged_checked(
    mix: &AudioBuffer, out: &Path, spec: ExportSpec, tags: &Tags, check: impl Fn() -> Result<()>,
) -> Result<()> {
    check()?;
    let resampled;
    let mix = match spec.sample_rate.filter(|rate| *rate != mix.sample_rate) {
        Some(rate) => {
            let mut resampler = StreamResampler::new(mix.sample_rate, rate, mix.channels)?;
            let mut samples = Vec::with_capacity((mix.samples.len() as f64 * rate as f64 / mix.sample_rate as f64) as usize + 64);
            for block in mix.samples.chunks(8192 * mix.channels.max(1)) {
                check()?;
                resampler.push(block, &mut samples)?;
            }
            resampler.finish(&mut samples)?;
            resampled = AudioBuffer { sample_rate: rate, channels: mix.channels, samples };
            &resampled
        }
        None => mix,
    };
    check()?;
    match spec.format {
        ExportFormat::Wav => {
            ams_media::write_wav(out, mix, spec.depth, false)?;
            ams_media::tags::add_to_wav(out, tags)
        }
        ExportFormat::Flac if mix.sample_rate <= 96_000 => {
            let depth = if spec.depth == BitDepth::F32 { BitDepth::I24 } else { spec.depth };
            ams_media::write_flac_tagged(out, mix, depth, false, tags).map(|_| ())
        }
        ExportFormat::Alac | ExportFormat::Flac => {
            let alac = spec.format == ExportFormat::Alac;
            if alac && spec.depth == BitDepth::F32 {
                return Err(Error::Unsupported("ALAC requires integer PCM".into()));
            }
            let tools = ams_media::ffmpeg::tools()
                .ok_or_else(|| Error::Unsupported("ALAC and high-rate FLAC require FFmpeg".into()))?;
            // Use the same quantizer as lossless WAV. Stage privately beside
            // the destination so a failed encoder cannot replace a good file.
            let folder = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let tmp = tempfile::Builder::new().prefix(".sonatina-encode-").tempdir_in(folder)?;
            let pcm = tmp.path().join("input.wav");
            let encoded = tmp.path().join("encoded").with_extension(spec.format.extension());
            let depth = if spec.depth == BitDepth::F32 { BitDepth::I24 } else { spec.depth };
            ams_media::write_wav(&pcm, mix, depth, false)?;
            check()?;
            use ams_media::ffmpeg::EncoderFormat;
            let codec = if alac { EncoderFormat::Alac { bits: if depth == BitDepth::I16 {16} else {24} } }
                else { EncoderFormat::Flac };
            ams_media::ffmpeg::encode_tagged(tools, &pcm, &encoded, codec, tags)?;
            std::fs::rename(encoded, out)?;
            Ok(())
        }
        ExportFormat::Mp3 | ExportFormat::M4a => {
            let tools = ams_media::ffmpeg::tools()
                .ok_or_else(|| Error::Unsupported("MP3/M4A export needs FFmpeg, which was not found".into()))?;
            let tmp = out.with_extension(format!("ams-tmp-{}.wav", ams_project::now_ms()));
            ams_media::write_wav(&tmp, mix, BitDepth::I24, false)?;
            let lossy = if spec.format == ExportFormat::Mp3 { LossyFormat::Mp3 { kbps: 320 } } else { LossyFormat::M4a { kbps: 256 } };
            let result = check().and_then(|_| ams_media::ffmpeg::encode_tagged(tools, &tmp, out, lossy, tags));
            let _ = std::fs::remove_file(&tmp);
            result
        }
    }
}
