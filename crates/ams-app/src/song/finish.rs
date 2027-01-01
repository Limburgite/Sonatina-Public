//! The finished song: pitch correction, the vocal chain and the mix, built
//! off the UI thread whenever a setting changes, and the preview of it.
//!
//! One build runs at a time. Changing a setting while one runs only
//! records what is wanted: the build that is out of date stops after the
//! step it is at. Superseded builds contribute stored assets but never
//! replace the audible mix. A change to notes is heard before its build is
//! done (see quick.rs).

use super::quick::{Basis, Changed, Changing, Converted, Early, Ready};
use super::{points, Song};
use crate::env::Settings;
use crate::lang::tr;
use ams_core::{AudioBuffer, Error, Result};
use ams_dsp::pitch::PitchTrack;
use ams_dsp::StreamResampler;
use ams_engine::Deck;
use ams_project::{Asset, LyricLine, Project, ProjectDir};
use ams_sing::session::{self, ChainSettings, Listened, MixReport, MixSettings, Note as SungNote, NoteEdit, SongParts, StoredTake, TuneSpec, TunedTake, VocalReport};
use ams_sing::{score_take, ScoreOptions};
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender, TryRecvError};
use std::sync::Arc;

/// The active bank lives in Settings + Song. Only the alternate needs storage.
/// Audition routing, guide level, microphone and manual note edits stay shared.
#[derive(Default)]
pub struct Banks {
    pub b_active: bool,
    alternate: Option<(crate::env::Studio, String, f32, super::voices::Voices)>,
}

impl Banks {
    pub fn switch(&mut self, settings: &mut Settings, voices: &mut super::voices::Voices) {
        let other = self.alternate.get_or_insert_with(|| (
            settings.studio.clone(), settings.tune_mode.clone(), settings.vocal_trim_db, voices.clone(),
        ));
        std::mem::swap(&mut settings.studio, &mut other.0);
        std::mem::swap(&mut settings.tune_mode, &mut other.1);
        std::mem::swap(&mut settings.vocal_trim_db, &mut other.2);
        std::mem::swap(voices, &mut other.3);
        self.b_active = !self.b_active;
    }
}

/// What the finished song is made from. A change means building it again.
#[derive(Clone, Debug, PartialEq)]
pub struct Recipe {
    take: String,
    take_start: f64,
    pub(super) take_key: i32,
    pub tune: Option<TuneSpec>,
    /// Notes changed by hand, in the take's own time.
    pub edits: Vec<NoteEdit>,
    pub chain: ChainSettings,
    pub mix: MixSettings,
    pub arrangement: super::arrangement::Arrangement,
    /// Harmony and doubling.
    pub voices: ams_sing::voices::BackingVoices,
    /// Also build the song with no correction and no effects, to compare.
    pub compare: bool,
}

impl Recipe {
    fn same_take(&self, other: &Recipe) -> bool {
        self.take == other.take && self.take_start == other.take_start && self.take_key == other.take_key
    }

    /// The same corrected take.
    pub(super) fn same_tuning(&self, other: &Recipe) -> bool {
        self.same_take(other) && self.tune == other.tune && self.edits == other.edits
    }

    /// The same song, whether or not the comparison is wanted.
    pub(super) fn same_song(&self, other: &Recipe) -> bool {
        self.same_tuning(other) && self.chain == other.chain && self.arrangement == other.arrangement && self.mix == other.mix && self.voices == other.voices
    }

    /// The same song but for how the voice is corrected.
    pub(super) fn same_but_tuning(&self, other: &Recipe) -> bool {
        self.same_take(other) && self.chain == other.chain && self.arrangement == other.arrangement && self.mix == other.mix && self.voices == other.voices
    }

    /// The dry comparison ignores note/FX changes, but must follow the actual mix.
    fn same_original(&self, other: &Recipe) -> bool {
        self.same_take(other) && self.mix == other.mix && self.arrangement == other.arrangement
    }
}

/// A corrected take with its curve points and pitch score.
pub(super) type Tuned = (TunedTake, Vec<(f64, f32)>, f32);

pub(super) enum Built {
    /// The corrected take and the notes of the take, as soon as they are
    /// ready (for the curves and the note editor).
    Tuned(Recipe, Option<Tuned>, Vec<SungNote>),
    Done(Box<Finished>),
    /// Given up, being out of date.
    Stopped(Stored),
    Failed(Recipe, String),
}

/// The build under way, and the switch that stops it (also when the song
/// is closed).
pub(super) struct Running {
    recipe: Recipe,
    pub(super) stop: Arc<AtomicBool>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Assets a build for `take` stored or deleted in the project folder.
pub(super) struct Stored {
    take: String,
    added: Vec<Asset>,
    removed: Vec<String>,
}

pub(super) struct Finished {
    recipe: Recipe,
    tuned: Option<Tuned>,
    notes: Vec<SungNote>,
    voice: Option<VocalReport>,
    mix: Arc<AudioBuffer>,
    report: MixReport,
    original: Option<Measured>,
    match_gain: [f32;2],
    stored: Stored,
}

/// The unprocessed song and its loudness.
pub(super) type Measured = (Arc<AudioBuffer>, Option<f64>);

/// Everything a build needs, owned, so that it can run on another thread.
struct Inputs {
    root: PathBuf,
    project: Project,
    parts: SongParts,
    take: StoredTake,
    melody: PitchTrack,
    lyrics: Option<Vec<LyricLine>>,
    recipe: Recipe,
    /// The corrected take and the notes already at hand, when the
    /// correction is the same.
    reuse: Option<(Option<Tuned>, Vec<SungNote>)>,
    dry: Option<Measured>,
    ready: Option<(Arc<AudioBuffer>, MixReport, Option<VocalReport>)>,
    listened: Arc<Listened>,
}

/// The correction that moves nothing by itself: for notes changed by hand
/// while the automatic correction is off.
pub(super) fn by_hand_only() -> TuneSpec {
    use ams_sing::session::{TuneOptions, TuneTarget};
    TuneSpec { name: "custom", target: TuneTarget::Chromatic, options: TuneOptions { strength: 0.0, ..TuneOptions::natural() } }
}

fn build(inputs: Inputs, stop: &AtomicBool, tx: &Sender<Built>, ctx: &egui::Context) -> Result<Built> {
    let Inputs { root, project, parts, take, melody, lyrics, recipe, reuse, dry, ready, listened } = inputs;
    let publish_tuning = reuse.is_none();
    let before = project.assets.clone();
    let mut dir = ProjectDir { root, project };
    let stored = |dir: &ProjectDir| Stored {
        take: recipe.take.clone(),
        // A render can be bit-identical after a parameter or engine change.
        // Carry the new derivation too, or reopening will use stale cache keys.
        added: dir.project.assets.iter().filter(|a| !before.iter().any(|b| b.id == a.id && b.derived == a.derived)).cloned().collect(),
        removed: before.iter().map(|a| a.id.clone()).filter(|id| dir.project.asset(id).is_none()).collect(),
    };
    let stopped = || stop.load(Ordering::Relaxed);
    let spec = recipe.tune.or_else(|| (!recipe.edits.is_empty()).then(by_hand_only));
    let (tuned, notes) = match (reuse, spec) {
        (Some(reuse), _) => reuse,
        (None, None) => (None, session::take_notes_heard(&dir, &take, &listened)?),
        (None, Some(spec)) => {
            let made = session::correct_take(&dir, &take, &melody, spec, recipe.take_key as f32, &recipe.edits, &listened)?;
            // Storing it deletes the one before: not for a change that is
            // out of date, or a song that was closed.
            if stopped() {
                return Ok(Built::Stopped(stored(&dir)));
            }
            let tuned = made.store(&mut dir, &take)?;
            let options = ScoreOptions { key_shift: recipe.take_key as f32, ..Default::default() };
            let score = score_take(&melody, &tuned.pitch, lyrics.as_deref(), options).pitch;
            let curve = points(&tuned.pitch);
            let notes = tuned.notes.clone();
            (Some((tuned, curve, score)), notes)
        }
    };
    if publish_tuning {
        let _ = tx.send(Built::Tuned(recipe.clone(), tuned.clone(), notes.clone()));
        ctx.request_repaint();
    }
    if stopped() {
        return Ok(Built::Stopped(stored(&dir)));
    }
    let backing = session::shifted_backing(&mut dir, &parts, recipe.take_key)?;
    // Reopening the comparison view only needs the original when
    // take, tuning, effects, stems, voices and mix settings still match.
    let (mix,report,voice) = if let Some(done) = ready {
        done
    } else {
        let tuned_asset = tuned.as_ref().map(|t| t.0.asset.clone());
        let voice = if recipe.chain.any() {
            let recording = listened.to(&dir, &take.asset)?;
            let mono = tuned.as_ref().map_or(recording.samples(), |t| &t.0.voice);
            Some(session::voice_through_chain(mono, recording.rate(), &take, &recipe.chain, recipe.mix.vocal_pan))
        } else {
            None
        };
        if stopped() {
            return Ok(Built::Stopped(stored(&dir)));
        }
        let (lead, voice, mix_settings) = super::voices::join(&mut dir, &parts, &take, tuned_asset.as_ref(), tuned.as_ref().and_then(|t| t.0.found.key), voice, &recipe.chain, recipe.mix, &recipe.voices, recipe.take_key, &melody)?;
        if stopped() {
            return Ok(Built::Stopped(stored(&dir)));
        }
        let (mix, report) = recipe.arrangement.render(&mut dir, &parts, &take, tuned_asset.as_ref(), &backing, lead.as_ref(), mix_settings, false)?;
        (Arc::new(mix),report,voice)
    };
    if stopped() {
        return Ok(Built::Stopped(stored(&dir)));
    }
    let original = match (recipe.compare, dry) {
        (false, _) => None,
        (true, Some(measured)) => Some(measured),
        (true, None) => {
            let audio = recipe.arrangement.render(&mut dir, &parts, &take, None, &backing, None, recipe.mix, true)?.0;
            let loud = ams_render::measure(&audio)?.0;
            Some((Arc::new(audio), loud))
        }
    };
    let stored = stored(&dir);
    let match_gain = original.as_ref().map_or([1., 1.], |(_, loud)| super::arrangement::match_levels(report.loudness.lufs_after, *loud));
    Ok(Built::Done(Box::new(Finished { recipe, tuned, notes, voice, mix, report, original, match_gain, stored })))
}

type PreviewControl = Box<dyn FnOnce() -> Deck + Send>;

/// What is played of the finished song, at the output's rate. Kept so that
/// replaying a passage need not convert the whole song each time.
#[derive(Default)]
pub(super) struct Audition {
    /// The take listened to once, and its last correction.
    pub(super) listened: Option<Arc<Listened>>,
    /// The voice and the levels of the finished song at hand.
    pub(super) basis: Option<Arc<Basis>>,
    /// The newest finished song that has been converted.
    pub(super) ready: Option<Ready>,
    pub(super) converting: Option<Converting>,
    /// Converting it failed: not tried again until it is to be played.
    failed: bool,
    /// `ready` with the newest change to the notes, until that song is
    /// made and converted.
    pub(super) quick: Option<Changed>,
    pub(super) changing: Option<Changing>,
    pub(super) early: Option<Early>,
    opening: Option<Opening>,
    /// What the open preview plays.
    pub(super) loaded: Option<Loaded>,
    /// Loudness of the unprocessed song (LUFS).
    dry_loud: Option<f64>,
}

/// The song and, for comparing, the unprocessed one.
type Loaded = (Arc<AudioBuffer>, Option<Arc<AudioBuffer>>);

/// A finished song being converted to the output's rate; dropping it stops
/// that.
pub(super) struct Converting {
    basis: Arc<Basis>,
    rate: u32,
    rx: std::sync::mpsc::Receiver<Result<Ready>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Converting {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The preview's output being opened, with what it will play. Dropped, a
/// late answer opens nothing.
struct Opening {
    rx: std::sync::mpsc::Receiver<Result<PreviewControl>>,
    loaded: Loaded,
}

/// Stereo sound at another rate.
pub(super) fn convert(samples: &[f32], from: u32, to: u32, stop: &AtomicBool) -> Result<Vec<f32>> {
    if from == to {
        return Ok(samples.to_vec());
    }
    let mut rs = StreamResampler::new(from, to, 2)?;
    let mut out = Vec::with_capacity(((samples.len() / 2) as f64 * to as f64 / from as f64).ceil() as usize * 2);
    // Feed bounded blocks. A single push used to duplicate both complete
    // input channels in the converter before it produced the first frame.
    for block in samples.chunks(16384) {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Invalid("cancelled".into()));
        }
        rs.push(block, &mut out)?;
    }
    rs.finish(&mut out)?;
    Ok(out)
}

fn at_rate(audio: &Arc<AudioBuffer>, rate: u32, stop: &AtomicBool) -> Result<Arc<AudioBuffer>> {
    if audio.sample_rate == rate {
        return Ok(audio.clone());
    }
    Ok(Arc::new(AudioBuffer { sample_rate: rate, channels: 2, samples: convert(&audio.samples, audio.sample_rate, rate, stop)? }))
}

/// Convert the finished song `mix` and its comparison; what `before` holds
/// of them is converted already.
fn start_converting(basis: Arc<Basis>, mix: Arc<AudioBuffer>, dry: Option<Arc<AudioBuffer>>, rate: u32, before: Option<&Ready>, ctx: egui::Context) -> Result<Converting> {
    let (tx, rx) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let kept: Vec<Converted> = before.filter(|r| r.mix.0.sample_rate == rate).map(|r| std::iter::once(r.mix.clone()).chain(r.dry.clone()).collect()).unwrap_or_default();
    let (stops, made_of) = (stop.clone(), basis.clone());
    std::thread::Builder::new().name("preview-rate".into()).spawn(move || {
        let ready = || -> Result<Ready> {
            let at = |audio: Arc<AudioBuffer>| -> Result<Converted> {
                match kept.iter().find(|(_, from)| Arc::ptr_eq(from, &audio)) {
                    Some(kept) => Ok(kept.clone()),
                    None => Ok((at_rate(&audio, rate, &stops)?, audio)),
                }
            };
            let (mix, dry) = std::thread::scope(|scope| {
                let dry = scope.spawn(|| dry.map(at).transpose());
                (at(mix), dry.join().unwrap_or_else(|_| Err(Error::Invalid("conversion failed".into()))))
            });
            Ok(Ready { basis: made_of, mix: mix?, dry: dry? })
        };
        if tx.send(ready()).is_ok() {
            ctx.request_repaint();
        }
    })?;
    Ok(Converting { basis, rate, rx, stop })
}

/// Open the output for a preview of `loaded`.
fn open_preview(loaded: Loaded, rate: u32, ctx: egui::Context) -> Result<Opening> {
    let (tx, rx) = channel();
    // The stream starts paused. Gains, loop and seek are applied only after
    // the control thread accepts this exact request.
    let layers = std::iter::once(&loaded.0).chain(&loaded.1).map(|a| (a.clone(), 0.0)).collect();
    std::thread::Builder::new().name("preview".into()).spawn(move || {
        Deck::serve_preview(layers, rate, move |result| {
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
    })?;
    Ok(Opening { rx, loaded })
}

impl Settings {
    /// The pitch correction asked for; `None` when it is off.
    pub fn tune_spec(&self) -> Option<TuneSpec> {
        use ams_sing::session::{ScaleKind, TuneMode, TuneOptions, TuneTarget};
        if let Some(mode) = TuneMode::from_key(&self.tune_mode) {
            return Some(mode.spec());
        }
        if self.tune_mode != "custom" {
            return None;
        }
        let s = &self.studio;
        let target = match s.target.as_str() {
            "scale" => TuneTarget::Scale { root: (0..12).contains(&s.scale_root).then_some(s.scale_root as u8), kind: ScaleKind::from_key(&s.scale_kind).unwrap_or(ScaleKind::Major) },
            "chromatic" => TuneTarget::Chromatic,
            "melody" if s.auto_reference => TuneTarget::AutoMelody,
            _ => TuneTarget::Melody,
        };
        let options = TuneOptions { strength: s.strength.clamp(0.0, 1.0), retune_ms: s.retune_ms.max(0.0), max_correction: s.max_correction.clamp(0.25, 6.0), vibrato: s.vibrato.clamp(0.0, 2.0), drift: s.drift.clamp(0.0, 1.0), protect_unvoiced: s.protect_unvoiced };
        Some(TuneSpec { name: "custom", target, options })
    }

    /// Choose a correction preset (or "off"): its values fill the detailed
    /// settings, so editing starts from them.
    pub fn use_tune_preset(&mut self, key: &str) {
        self.tune_mode = key.to_string();
        if let Some(mode) = ams_sing::session::TuneMode::from_key(key) {
            let o = mode.options();
            let s = &mut self.studio;
            s.auto_reference = mode == ams_sing::session::TuneMode::Auto;
            (s.target, s.strength, s.retune_ms, s.max_correction, s.vibrato) = ("melody".into(), o.strength, o.retune_ms, o.max_correction, o.vibrato);
            (s.drift, s.protect_unvoiced) = (o.drift, o.protect_unvoiced);
        }
    }

    /// A detail of the correction changed: the preset it now equals, or
    /// "custom" (which also turns the correction on).
    pub fn tune_edited(&mut self) {
        use ams_sing::session::TuneMode;
        let s = &self.studio;
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        let preset = [TuneMode::Auto, TuneMode::Natural, TuneMode::Studio, TuneMode::Electronic].into_iter().find(|mode| {
            let o = mode.options();
            s.target == "melody" && s.auto_reference == (*mode == TuneMode::Auto) && close(s.strength, o.strength) && close(s.retune_ms, o.retune_ms) && close(s.max_correction, o.max_correction) && close(s.vibrato, o.vibrato) && close(s.drift, o.drift) && s.protect_unvoiced == o.protect_unvoiced
        });
        self.tune_mode = preset.map_or("custom", |m| m.key()).to_string();
    }

    fn voice_presets() -> [(&'static str, ChainSettings); 4] {
        [("off", ChainSettings::off()), ("clean", ChainSettings::clean()), ("standard", ChainSettings::standard()), ("spacious", ChainSettings::spacious())]
    }

    /// Choose a vocal effects preset.
    pub fn use_voice_preset(&mut self, key: &str) {
        if let Some((key, chain)) = Self::voice_presets().into_iter().find(|p| p.0 == key) {
            self.studio.voice = key.to_string();
            // Keep noise repair across sound presets. Explicit Off bypasses every stage.
            let c = self.studio.chain;
            self.studio.chain = ChainSettings { denoise: key != "off" && c.denoise, denoise_db: c.denoise_db, ..chain };
        }
    }

    /// A stage of the vocal chain changed: the preset it now equals, or
    /// "custom".
    pub fn voice_edited(&mut self) {
        let chain = self.studio.chain;
        let mode = if chain.any() {
            Self::voice_presets().into_iter().find(|p| p.0 != "off" && p.1.close_to(&chain)).map_or("custom", |p| p.0)
        } else { "off" };
        self.studio.voice = mode.into();
    }

    pub fn mix_settings(&self) -> MixSettings {
        let s = &self.studio;
        MixSettings {
            vocal_trim_db: self.vocal_trim_db,
            vocal_pan: s.vocal_pan.clamp(-1.0, 1.0),
            backing_db: s.backing_db,
            backing_pan: s.backing_pan.clamp(-1.,1.),
            target_lufs: s.target_lufs as f64,
            ceiling_dbtp: s.ceiling_dbtp as f64,
            limiter: s.limiter,
            ..Default::default()
        }
    }
}

/// Not every number a file can hold is a note: one far outside of what can
/// be sung would keep the correction busy for ever.
pub(super) fn usable(edit: &NoteEdit) -> bool {
    let within = |value: f32, most: f32| value.is_finite() && value.abs() <= most;
    (0.0..=86_400.0).contains(&edit.start_secs)
        && edit.pitch.is_none_or(|p| within(p - 64.0, 90.0))
        && within(edit.gain_db, 60.0)
        && within(edit.formant, 24.0)
        && within(edit.start_shift_ms, 60_000.0)
        && within(edit.end_shift_ms, 60_000.0)
        && [(edit.vibrato, 4.0), (edit.drift, 4.0), (edit.glide_ms, 10_000.0)].into_iter().all(|(value, most)| value.is_none_or(|v| within(v, most)))
}

/// Put `edit` in the place of what was changed about its note before. Where
/// notes were joined stays: a short note's join is within reach of its start.
pub(super) fn replace_edit(edits: &mut Vec<NoteEdit>, edit: NoteEdit) {
    edits.retain(|e| e.joined || (e.start_secs - edit.start_secs).abs() > session::EDIT_REACH_SECS);
    if !edit.is_empty() {
        edits.push(edit);
        edits.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    }
}

impl Song {
    pub(super) fn recipe(&self, settings: &Settings) -> Option<Recipe> {
        let take = self.take.as_ref()?;
        Some(Recipe {
            take: take.asset.id.clone(),
            take_start: take.song_start_secs,
            take_key: self.take_key,
            tune: settings.tune_spec(),
            edits: self.edits.clone(),
            chain: settings.studio.chain,
            arrangement: super::arrangement::Arrangement{extra_solo:self.work.extra_solo,..self.work.arrangement.clone()},
            mix: MixSettings {
                mute_backing: self.solo_vocal == Some(true),
                mute_vocal: self.solo_vocal == Some(false),
                ..settings.mix_settings()
            },
            voices: self.voices.spec(),
            compare: self.compare,
        })
    }

    /// What was changed by hand about `note` (a note of `sung_notes`), or
    /// an empty edit for it.
    pub fn edit_of(&self, note: &SungNote) -> NoteEdit {
        let start = note.start_secs - self.take.as_ref().map_or(0.0, |t| t.song_start_secs);
        session::edit_for(&self.edits, start).copied().unwrap_or(NoteEdit { start_secs: start, ..Default::default() })
    }

    /// Change one note by hand; an edit that changes nothing takes the
    /// note back to the automatic correction. Call `refresh` afterwards.
    pub fn set_edit(&mut self, edit: NoteEdit) {
        replace_edit(&mut self.edits, edit);
        self.save_edits();
    }

    /// Replace everything changed by hand (undo, start again).
    pub fn set_edits(&mut self, mut edits: Vec<NoteEdit>) {
        edits.retain(usable);
        self.edits = edits;
        self.save_edits();
    }

    /// Whether what is shown and heard matches the latest settings.
    pub fn finished_current(&self) -> bool {
        match (&self.made, &self.wanted) {
            (Some(made), Some(wanted)) => made.same_song(wanted) && self.mix.is_some() && (!wanted.compare || self.original.is_some()),
            _ => false,
        }
    }

    /// Whether the finished song is being built.
    pub fn building(&self) -> bool {
        self.build.is_some()
    }

    /// Bring the finished song in line with the settings; call after any
    /// change. The work happens off the UI thread.
    pub fn refresh(&mut self, settings: &Settings) {
        self.wanted = self.recipe(settings);
        self.show_exact_notes();
        if !self.finished_current() {
            // Invalidate the receiver, not just the samples. A late
            // response cannot open playback after an edit or a stop.
            self.audition.opening = None;
        }
        if let Some(running) = &self.running {
            // Wanted again (an edit just undone), it goes on.
            let stale = self.wanted.as_ref().is_none_or(|wanted| !wanted.same_song(&running.recipe));
            running.stop.store(stale, Ordering::Relaxed);
        }
        self.start_change();
        self.start_build();
        // What was heard early may not be what is wanted any more.
        self.preview_wanted |= self.preview.is_some();
    }

    /// Also build the unprocessed version, for comparing (while the
    /// professional view is open). Turning it off frees that copy.
    pub fn set_compare(&mut self, compare: bool, settings: &Settings) {
        if self.compare == compare {
            return;
        }
        self.compare = compare;
        if !compare {
            self.original = None;
            if let Some(ready) = &mut self.audition.ready { ready.dry = None; }
            self.audition.converting = None;
            self.audition.opening = None;
            self.set_comparing(false);
        }
        self.refresh(settings);
    }

    fn start_build(&mut self) {
        if self.build.is_some() {
            return;
        }
        let (Some(recipe), Some(take)) = (self.wanted.clone(), self.take.clone()) else { return };
        let raw = self.raw_take.as_ref();
        let listened = self.audition.listened.get_or_insert_with(|| Arc::new(raw.map_or_else(Listened::default, |raw| Listened::sharing(take.asset.id.clone(), raw.samples.clone(), raw.rate)))).clone();
        // The song may be the one wanted without its corrected take: an
        // edit taken back once the take with it was stored.
        if self.finished_current() && self.tuned_recipe.as_ref().is_some_and(|r| r.same_tuning(&recipe)) {
            return;
        }
        let reuse = self
            .tuned_recipe
            .as_ref()
            .filter(|r| r.same_tuning(&recipe))
            .map(|_| (self.tuned.clone().map(|t| (t, self.tuned_points.clone(), self.tuned_pitch_score.unwrap_or(0.0))), self.sung_notes.clone()));
        let inputs = Inputs {
            root: self.dir.root.clone(),
            project: self.dir.project.clone(),
            parts: self.parts.clone(),
            take,
            melody: self.melody.clone(),
            lyrics: self.dir.project.lyrics.as_ref().map(|l| l.lines.clone()),
            ready: self.mix.as_ref().filter(|_|
                self.made.as_ref().is_some_and(|made| made.same_song(&recipe)))
                .map(|(audio, report)| (audio.clone(),report.clone(),self.voice_report)),
            dry: self.original.as_ref().filter(|_| recipe.compare && self.made.as_ref()
                .is_some_and(|made| made.same_original(&recipe))).map(|audio| (audio.clone(), self.audition.dry_loud)),
            recipe: recipe.clone(),
            reuse,
            listened,
        };
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.running = Some(Running { recipe, stop: stop.clone() });
        std::thread::spawn(move || {
            let failed = inputs.recipe.clone();
            let message = build(inputs, &stop, &tx, &ctx).unwrap_or_else(|e| Built::Failed(failed, e.to_string()));
            let _ = tx.send(message);
            ctx.request_repaint();
        });
        self.build = Some(rx);
    }

    /// Take in what the build sent. Called every frame.
    pub(super) fn poll_build(&mut self) -> Result<()> {
        loop {
            let Some(rx) = &self.build else { break };
            match rx.try_recv() {
                Ok(message) => self.take_message(message)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.build = None;
                    self.stop_preview();
                    return Err(Error::Invalid(tr("成品生成失败。").into()));
                }
            }
        }
        self.poll_change();
        self.poll_preview()
    }

    pub(super) fn take_message(&mut self, message: Built) -> Result<()> {
        let take = self.take.as_ref().map(|t| t.asset.id.clone());
        match message {
            Built::Tuned(recipe, tuned, notes) => {
                if take.as_deref() == Some(recipe.take.as_str()) {
                    if self.wanted.as_ref().is_some_and(|r| !r.same_tuning(&recipe)) {
                        return Ok(());
                    }
                    self.audition.early = None;
                    self.sung_notes = notes;
                    self.tuned_points = tuned.as_ref().map(|t| t.1.clone()).unwrap_or_default();
                    self.tuned_pitch_score = tuned.as_ref().map(|t| t.2);
                    self.tuned = tuned.map(|t| t.0);
                    self.tuned_recipe = Some(recipe);
                }
                Ok(())
            }
            Built::Failed(recipe, e) => {
                self.build = None;
                if take.as_deref() != Some(recipe.take.as_str()) || self.wanted.as_ref().is_some_and(|r| !r.same_song(&recipe)) {
                    // It was for a take that has been replaced since (its
                    // file may be gone): nothing to report.
                    self.start_build();
                    return Ok(());
                }
                // Not tried again until a setting changes.
                self.made = None;
                self.mix = None;
                self.audition.basis = None;
                self.original = None;
                self.set_comparing(false);
                self.stop_preview();
                Err(Error::Invalid(tf!("成品生成失败：{e}", e = e)))
            }
            Built::Done(done) => {
                self.build = None;
                let result = self.apply(*done);
                self.start_build();
                result
            }
            Built::Stopped(stored) => {
                self.build = None;
                let result = self.take_stored(stored).map(|_| ());
                self.start_build();
                result
            }
        }
    }

    /// Take in what a build stored in the project folder. False when it was
    /// for a take that has been replaced since.
    fn take_stored(&mut self, stored: Stored) -> Result<bool> {
        if self.take.as_ref().map(|t| t.asset.id.as_str()) != Some(stored.take.as_str()) {
            // The take changed while this was built: what it stored for the
            // old take is not wanted.
            for asset in stored.added.iter().filter(|a| a.derived.as_ref().is_some_and(|d| d.from == stored.take)) {
                if self.dir.project.asset(&asset.id).is_none() {
                    let _ = std::fs::remove_file(self.dir.asset_path(asset));
                }
            }
            return Ok(false);
        }
        if !stored.added.is_empty() || !stored.removed.is_empty() {
            self.dir.project.assets.retain(|a| !stored.removed.contains(&a.id));
            for asset in stored.added {
                if let Some(old) = self.dir.project.assets.iter_mut().find(|old| old.id == asset.id) {
                    if old.kind == ams_project::AssetKind::Derived { old.derived = asset.derived; }
                } else {
                    self.dir.project.assets.push(asset);
                }
            }
            self.dir.save()?;
        }
        // Superseded custom builds may have removed the cached asset on disk.
        if self.tuned.as_ref().is_some_and(|t| self.dir.project.asset(&t.asset.id).is_none()) {
            self.tuned_recipe = None;
        }
        Ok(true)
    }

    fn apply(&mut self, done: Finished) -> Result<()> {
        if !self.take_stored(done.stored)? {
            return Ok(());
        }
        // Merge stored assets above even for a superseded build. Never switch
        // playback or the comparison to a mix the singer already changed.
        if self.wanted.as_ref().is_none_or(|r| !r.same_song(&done.recipe)) {
            return Ok(());
        }
        self.audition.basis = Some(Arc::new(Basis {
            recipe: done.recipe.clone(),
            tuned: done.tuned.clone(),
            notes: done.notes.clone(),
            input_gain_db: done.voice.map_or(0.0, |v| v.input_gain_db),
            vocal_gain_db: done.report.vocal_gain_db,
            master_db: done.report.loudness.gain_db,
            limited_db: done.report.loudness.limiter_db,
        }));
        if let Some(tuned) = done.tuned.as_ref() {
            self.tuned_points = tuned.1.clone();
        }
        self.tuned_pitch_score = done.tuned.as_ref().map(|t| t.2);
        self.tuned = done.tuned.map(|t| t.0);
        self.sung_notes = done.notes;
        self.tuned_recipe = Some(done.recipe.clone());
        if self.tuned.is_none() {
            self.tuned_points.clear();
        }
        self.audition.changing = None;
        self.audition.early = None;
        self.voice_report = done.voice;
        self.match_gain = done.match_gain;
        self.mix = Some((done.mix, done.report));
        self.audition.dry_loud = done.original.as_ref().and_then(|o| o.1);
        self.original = done.original.filter(|_| self.compare).map(|o| o.0);
        if self.original.is_none() {
            self.comparing = false;
        }
        self.made = Some(done.recipe);
        self.preview_wanted |= self.preview.is_some();
        Ok(())
    }

    /// Wait for the finished song to match the settings (building it here if
    /// need be). For exporting, where the result is needed now.
    pub fn ensure_mix(&mut self, settings: &Settings) -> Result<&(Arc<AudioBuffer>, MixReport)> {
        self.refresh(settings);
        while let Some(rx) = &self.build {
            match rx.recv() {
                Ok(message) => self.take_message(message)?,
                Err(_) => {
                    self.build = None;
                    return Err(Error::Invalid(tr("成品生成失败。").into()));
                }
            }
        }
        if !self.finished_current() {
            return Err(Error::Invalid(tr("成品生成失败。").into()));
        }
        self.mix.as_ref().ok_or_else(|| Error::Invalid(tr("还没有演唱录音").into()))
    }

    /// Wait only for the corrected take and its notes to match the
    /// settings; the rest of the finished song goes on being built in the
    /// background. For exporting the notes, which need nothing else.
    pub fn ensure_notes(&mut self, settings: &Settings) -> Result<()> {
        self.refresh(settings);
        loop {
            if let (Some(made), Some(wanted)) = (&self.tuned_recipe, &self.wanted) {
                if made.same_tuning(wanted) {
                    return Ok(());
                }
            }
            let Some(rx) = &self.build else { return Err(Error::Invalid(tr("成品生成失败。").into())) };
            match rx.recv() {
                Ok(message) => self.take_message(message)?,
                Err(_) => {
                    self.build = None;
                    return Err(Error::Invalid(tr("成品生成失败。").into()));
                }
            }
        }
    }

    /// Play the finished song from the start, as soon as it is ready.
    pub fn start_preview(&mut self, settings: &Settings) -> Result<()> {
        self.start_preview_at(settings, 0.0)
    }

    /// Play the finished song from `secs`, as soon as it is ready.
    pub fn start_preview_at(&mut self, settings: &Settings, secs: f64) -> Result<()> {
        if self.take.is_none() { return Err(Error::Invalid(tr("还没有演唱录音").into())); }
        self.deck.pause();
        self.refresh(settings);
        self.preview_from = secs.max(0.0);
        self.preview_wanted = true;
        self.audition.failed = false;
        self.poll_preview()
    }

    pub fn preview_pending(&self) -> bool {
        self.preview_wanted && self.preview.is_none()
    }

    /// Bring what is played in line with the newest that can be: the
    /// finished song, or the one before it with a change worked in.
    fn poll_preview(&mut self) -> Result<()> {
        let result = self.advance_preview();
        if result.is_err() {
            self.stop_preview();
        }
        result
    }

    pub(super) fn advance_preview(&mut self) -> Result<()> {
        let no_result = || Error::Invalid(tr("成品生成失败。").into());
        let rate = self.deck.sample_rate();
        self.take_converted()?;
        self.convert_finished(rate)?;
        if let Some(opening) = &self.audition.opening {
            let opened = match opening.rx.try_recv() {
                Ok(result) => result?,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => return Err(no_result()),
            };
            let Some(Opening { loaded, .. }) = self.audition.opening.take() else { return Ok(()) };
            let preview = opened();
            let span = self.work.span(preview.duration_secs());
            let from = self.preview_from;
            let (wet, dry) = self.balance(loaded.1.is_some());
            preview.preview_balance(wet, dry);
            preview.set_loop(span)?;
            preview.seek(span.filter(|(a, b)| from < *a || from >= *b).map_or(from, |s| s.0));
            self.deck.suspend_monitor_for_preview(true);
            preview.play();
            self.preview = Some(preview);
            self.audition.loaded = Some(loaded);
        }
        if !self.preview_wanted {
            return Ok(());
        }
        let Some((newest, exact)) = self.newest(rate) else {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return Ok(());
        };
        let Some(preview) = &self.preview else {
            self.audition.opening = Some(open_preview(newest, rate, self.ctx.clone())?);
            return Ok(());
        };
        let playing = self.audition.loaded.as_ref().is_some_and(|(mix, dry)| Arc::ptr_eq(mix, &newest.0) && dry.is_some() == newest.1.is_some() && dry.iter().zip(&newest.1).all(|(a, b)| Arc::ptr_eq(a, b)));
        if !playing {
            let (wet, dry) = self.balance(newest.1.is_some());
            let mut tracks = vec![(newest.0.clone(), wet)];
            tracks.extend(newest.1.clone().map(|raw| (raw, dry)));
            preview.replace_preview(tracks)?;
            self.update_loop()?;
            self.audition.loaded = Some(newest);
        }
        self.preview_wanted = !exact;
        Ok(())
    }

    /// Levels of the finished song and of the unprocessed one.
    fn balance(&self, with_dry: bool) -> (f32, f32) {
        let gain = if with_dry { self.match_gain } else { [1.0, 1.0] };
        if self.comparing { (0.0, gain[1]) } else { (gain[0], 0.0) }
    }

    /// The newest there is to play at the output's rate, and whether it is
    /// the finished song itself.
    fn newest(&self, rate: u32) -> Option<(Loaded, bool)> {
        let ready = self.audition.ready.as_ref().filter(|r| r.mix.0.sample_rate == rate)?;
        let dry = ready.dry.as_ref().filter(|_| self.original.is_some()).map(|d| d.0.clone());
        if self.finished_current() && self.converted(rate) {
            return Some(((ready.mix.0.clone(), dry), true));
        }
        let quick = self.audition.quick.as_ref().filter(|q| q.mix.sample_rate == rate && self.wanted.as_ref().is_some_and(|w| w.same_song(&q.recipe)))?;
        Some(((quick.mix.clone(), dry), false))
    }

    /// Whether the finished song at hand has been converted.
    fn converted(&self, rate: u32) -> bool {
        let (Some(basis), Some(ready)) = (&self.audition.basis, &self.audition.ready) else { return false };
        Arc::ptr_eq(basis, &ready.basis) && ready.mix.0.sample_rate == rate && (self.original.is_none() || ready.dry.is_some())
    }

    /// Convert the finished song at hand when it is played or may be soon.
    fn convert_finished(&mut self, rate: u32) -> Result<()> {
        let (Some(basis), Some((mix, _))) = (&self.audition.basis, &self.mix) else {
            self.audition.converting = None;
            return Ok(());
        };
        // A change on the way starts from it too.
        let useful = self.wanted.as_ref().is_some_and(|wanted| basis.recipe.same_but_tuning(wanted));
        if !useful {
            self.audition.converting = None;
            return Ok(());
        }
        let asked = self.preview_wanted || self.preview.is_some() || (self.compare && !self.audition.failed);
        let under_way = self.audition.converting.as_ref().is_some_and(|c| Arc::ptr_eq(&c.basis, basis) && c.rate == rate);
        if self.converted(rate) || under_way || !asked {
            return Ok(());
        }
        self.audition.converting = Some(start_converting(basis.clone(), mix.clone(), self.original.clone(), rate, self.audition.ready.as_ref(), self.ctx.clone())?);
        Ok(())
    }

    fn take_converted(&mut self) -> Result<()> {
        let Some(converting) = &self.audition.converting else { return Ok(()) };
        let result = match converting.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(Error::Invalid(tr("成品生成失败。").into())),
        };
        self.audition.converting = None;
        self.audition.failed = result.is_err();
        self.audition.ready = Some(result?);
        if self.finished_current() {
            self.audition.quick = None;
        } else {
            self.start_change();
        }
        Ok(())
    }

    pub fn stop_preview(&mut self) {
        self.audition.opening = None;
        self.audition.loaded = None;
        if let Some(deck) = self.preview.take() { deck.pause(); }
        self.deck.suspend_monitor_for_preview(false);
        self.preview_wanted = false;
    }

    /// Hear the unprocessed version (true) or the finished one, at once and
    /// at the same place. Both are brought to the same loudness, so the
    /// comparison is fair.
    pub fn set_comparing(&mut self, on: bool) {
        self.comparing = on && self.original.is_some();
        if let Some(preview) = &self.preview {
            let wet=if self.comparing {0.} else if self.original.is_some() {self.match_gain[0]} else {1.};
            preview.preview_balance(wet,if self.comparing {self.match_gain[1]} else {0.});
        }
    }

    /// Forget the finished song (the take is gone or replaced).
    pub(super) fn forget_finished(&mut self) {
        self.stop_preview();
        self.audition = Audition::default();
        self.work.looping = false;
        self.tuned = None;
        self.tuned_points.clear();
        self.tuned_pitch_score = None;
        self.tuned_recipe = None;
        self.sung_notes.clear();
        self.voice_report = None;
        self.mix = None;
        self.original = None;
        self.made = None;
        self.wanted = None;
        self.comparing = false;
    }

}

#[cfg(test)]
mod tuning_regressions {
    use super::*;
    use ams_sing::session::TuneTarget;

    #[test]
    fn auto_reference_survives_adjustment_reload_and_undo() {
        let mut s = Settings::default();
        s.use_tune_preset("auto");
        let initial = s.tune_spec().unwrap();
        s.studio.strength = 0.45;
        s.tune_edited();
        assert_eq!(s.tune_mode, "custom");
        let mut s: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        let spec = s.tune_spec().unwrap();
        assert_eq!(spec.target, TuneTarget::AutoMelody);
        assert_eq!(spec.options.strength, 0.45);
        s.studio.target = "chromatic".into();
        s.tune_edited();
        assert_eq!(s.tune_spec().unwrap().target, TuneTarget::Chromatic);
        s.studio.target = "melody".into();
        s.studio.strength = initial.options.strength;
        s.tune_edited();
        assert_eq!(s.tune_mode, "auto");
        s.use_tune_preset("natural");
        assert_eq!(s.tune_spec().unwrap().target, TuneTarget::Melody);
        assert!(!s.studio.auto_reference);
        s.use_tune_preset("off");
        assert!(s.tune_spec().is_none());
    }

    #[test]
    fn ab_keeps_processing_and_arrangement_but_shares_monitoring() {
        let mut a = Settings::default();
        let mut voices = super::super::voices::Voices::default();
        a.use_tune_preset("auto");
        a.studio.chain.denoise = true;
        a.use_voice_preset("clean");
        assert!(a.studio.chain.denoise);
        let mut banks = Banks::default();
        banks.switch(&mut a, &mut voices);
        assert!(banks.b_active && a.studio.auto_reference && a.studio.chain.denoise);
        a.use_tune_preset("off");
        a.use_voice_preset("off");
        assert!(!a.studio.chain.any());
        a.studio.chain.denoise = true;
        a.voice_edited();
        assert_eq!(a.studio.voice, "custom");
        a.vocal_trim_db = -4.;
        a.guide_gain = 0.6;
        voices.double = true;
        banks.switch(&mut a, &mut voices);
        assert_eq!(a.tune_mode, "auto");
        assert_eq!(a.studio.voice, "clean");
        assert!(a.studio.chain.denoise && !voices.double);
        assert_eq!((a.vocal_trim_db, a.guide_gain), (0., 0.6));
        banks.switch(&mut a, &mut voices);
        assert_eq!(a.tune_mode, "off");
        assert_eq!(a.vocal_trim_db, -4.);
        assert!(voices.double);
    }

    #[test]
    fn preview_shares_native_rate_samples_and_converts_other_rates() {
        let audio=Arc::new(AudioBuffer{sample_rate:48000,channels:2,samples:vec![0.12;96000]});
        let stop = std::sync::atomic::AtomicBool::new(false);
        let native=at_rate(&audio,48000,&stop).unwrap();
        assert!(Arc::ptr_eq(&native,&audio));
        let other=at_rate(&audio,44100,&stop).unwrap();
        assert_eq!((other.sample_rate,other.channels),(44100,2));
        assert!(other.frames().abs_diff(44100)<2);
        assert!(Deck::open_audio(vec![(other,1.)],48000).is_err());
        let root = tempfile::tempdir().unwrap();
        let (song, settings) = super::super::practice::tests::song_with_a_take(root.path());
        let basis = Arc::new(Basis { recipe: song.recipe(&settings).unwrap(), tuned: None, notes: Vec::new(), input_gain_db: 0.0, vocal_gain_db: 0.0, master_db: 0.0, limited_db: 0.0 });
        let start = |before: Option<&Ready>| start_converting(basis.clone(), audio.clone(), Some(Arc::new((*audio).clone())), 44100, before, egui::Context::default()).unwrap();
        let task = start(None);
        let ready = task.rx.recv_timeout(std::time::Duration::from_secs(8)).unwrap().unwrap();
        assert_eq!(ready.mix.0.samples, ready.dry.as_ref().unwrap().0.samples);
        let cancelled = task.stop.clone();
        drop(task);
        assert!(at_rate(&audio, 44100, &cancelled).is_err());
        // What has been converted already is used again.
        let again = start(Some(&ready)).rx.recv_timeout(std::time::Duration::from_secs(8)).unwrap().unwrap();
        assert!(Arc::ptr_eq(&again.mix.0, &ready.mix.0) && !Arc::ptr_eq(&again.dry.unwrap().0, &ready.dry.unwrap().0));
    }

    #[test]
    fn changing_a_note_keeps_where_a_short_one_was_joined_on() {
        // A note of 40 ms joined with the next, then the whole moved.
        let mut edits = vec![NoteEdit { start_secs: 1.0, gain_db: 2.0, ..Default::default() }, NoteEdit { start_secs: 1.04, joined: true, ..Default::default() }];
        replace_edit(&mut edits, NoteEdit { start_secs: 1.0, pitch: Some(62.0), ..Default::default() });
        assert_eq!(edits.len(), 2, "{edits:?}");
        assert!(edits[0].pitch == Some(62.0) && edits[0].gain_db == 0.0 && edits[1].joined, "{edits:?}");
        // Taken back: only the join is left.
        replace_edit(&mut edits, NoteEdit { start_secs: 1.0, ..Default::default() });
        assert!(edits.len() == 1 && edits[0].joined, "{edits:?}");
    }

    #[test]
    fn a_build_out_of_date_stops_and_what_it_stored_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let (mut song, mut settings) = super::super::practice::tests::song_with_a_take(root.path());
        if let Some(rx) = song.build.take() { for _ in rx {} }
        settings.use_tune_preset("custom");
        settings.studio.target = "chromatic".into();
        let notes = session::take_notes(&song.dir, song.take.as_ref().unwrap()).unwrap();
        let start = notes[0].start_secs - song.take.as_ref().unwrap().song_start_secs;
        song.edits = vec![NoteEdit { start_secs: start, pitch: Some(notes[0].sung + 2.0), ..Default::default() }];
        song.refresh(&settings);
        // The same settings again leave it alone; another edit stops it.
        song.refresh(&settings);
        assert!(!song.running.as_ref().unwrap().stop.load(Ordering::Relaxed));
        song.edits[0].pitch = Some(notes[0].sung + 3.0);
        song.refresh(&settings);
        assert!(song.running.as_ref().unwrap().stop.load(Ordering::Relaxed));
        // Taken back before it stopped: it may go on.
        song.edits[0].pitch = Some(notes[0].sung + 2.0);
        song.refresh(&settings);
        assert!(!song.running.as_ref().unwrap().stop.load(Ordering::Relaxed));
        song.edits[0].pitch = Some(notes[0].sung + 3.0);
        song.refresh(&settings);
        let messages: Vec<Built> = song.build.as_ref().unwrap().iter().collect();
        assert!(matches!(messages.last(), Some(Built::Stopped(_))), "it went on: {}", messages.len());
        for message in messages {
            song.take_message(message).unwrap();
        }
        assert!(song.build.is_some(), "the edit made last is being built");
        // Out of date only once its corrected take is stored: that is known
        // to the project all the same.
        let message = song.build.as_ref().unwrap().recv().unwrap();
        assert!(matches!(message, Built::Tuned(..)));
        song.take_message(message).unwrap();
        song.edits[0].pitch = Some(notes[0].sung + 4.0);
        song.refresh(&settings);
        let message = song.build.as_ref().unwrap().recv().unwrap();
        song.take_message(message).unwrap();
        let tuned: Vec<_> = song.dir.project.assets.iter().filter(|a| a.derived.as_ref().is_some_and(|d| d.process == "tune")).collect();
        assert_eq!(tuned.len(), 1);
        assert!(song.dir.asset_path(tuned[0]).exists());
        for _ in song.build.take().unwrap() {}
    }

    #[test]
    fn changes_to_notes_are_stored_whole_and_a_failure_is_noticed() {
        let root = tempfile::tempdir().unwrap();
        let (mut song, _) = super::super::practice::tests::song_with_a_take(root.path());
        let edit = NoteEdit { start_secs: 0.5, pitch: Some(61.0), ..Default::default() };
        song.set_edit(edit);
        assert!(song.edits_unsaved.is_none());
        song.load_edits();
        assert_eq!(song.edits, vec![edit]);
        // Something in the way of the file: said, not swallowed.
        let file = song.edits_file();
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        song.set_edit(NoteEdit { pitch: Some(62.0), ..edit });
        assert!(song.edits_unsaved.is_some());
        // Taking all of it back is no success either while the file stays,
        // and an earlier failure is not said of a later success.
        song.set_edits(Vec::new());
        assert!(song.edits_unsaved.is_some());
        std::fs::remove_dir(&file).unwrap();
        song.set_edits(Vec::new());
        assert!(song.edits_unsaved.is_none());
    }

    #[test]
    fn a_damaged_file_of_note_changes_is_kept_and_what_can_be_read_is_used() {
        let root = tempfile::tempdir().unwrap();
        let (mut song, _) = super::super::practice::tests::song_with_a_take(root.path());
        let edits = vec![NoteEdit { start_secs: 0.5, pitch: Some(61.0), ..Default::default() }, NoteEdit { start_secs: 1.5, gain_db: 2.0, ..Default::default() }];
        song.set_edits(edits.clone());
        let file = song.edits_file();
        let whole = std::fs::read_to_string(&file).unwrap();
        let copy = |name: &str| std::fs::read_to_string(song.dir.root.join(name)).unwrap();
        // Cut off in the middle: nothing can be read, and it is kept.
        let cut = &whole[..whole.len() / 2];
        std::fs::write(&file, cut).unwrap();
        assert_eq!(copy("note-edits.json"), cut);
        song.load_edits();
        assert!(song.edits.is_empty() && song.edits_unsaved.take().is_some_and(|said| said.contains("note-edits.damaged.json")));
        song.set_edit(edits[1]);
        assert_eq!(std::fs::read_to_string(song.dir.root.join("note-edits.damaged.json")).unwrap(), cut);
        // One entry spoilt, one that no voice can sing: the other is used.
        for spoilt in [whole.replace("61.0", "\"high\""), whole.replace("61.0", "1e30")] {
            std::fs::write(&file, &spoilt).unwrap();
            song.load_edits();
            assert_eq!(song.edits, edits[1..]);
            assert!(song.edits_unsaved.take().is_some());
            // Said once: what was read has been stored again.
            song.load_edits();
            assert!(song.edits == edits[1..] && song.edits_unsaved.is_none());
        }
        assert!(song.dir.root.join("note-edits.damaged-3.json").exists());
        // Another take's are left alone, without a word.
        std::fs::write(&file, whole.replace(&song.take.as_ref().unwrap().asset.id, "another")).unwrap();
        song.load_edits();
        assert!(song.edits.is_empty() && song.edits_unsaved.is_none());
    }

    /// How long a changed note takes to be heard and to be final on a long
    /// song: `AMS_LONG_SONG` is a folder with guide.wav, back.wav and
    /// take.f32 (mono at their rate), `AMS_DECK_RATE` the output's rate.
    #[test]
    #[ignore = "a measurement, run by hand on a long song"]
    fn how_soon_a_changed_note_is_heard() {
        use std::time::{Duration, Instant};
        ams_engine::silent_output_only();
        let from = PathBuf::from(std::env::var_os("AMS_LONG_SONG").expect("AMS_LONG_SONG"));
        let rate: u32 = std::env::var("AMS_DECK_RATE").ok().and_then(|r| r.parse().ok()).unwrap_or(44_100);
        let root = tempfile::tempdir().unwrap();
        let mut dir = ProjectDir::create(root.path(), "long", 44_100).unwrap();
        let (parts, melody) = session::prepare_pair(&mut dir, &from.join("guide.wav"), &from.join("back.wav")).unwrap();
        let samples: Vec<f32> = std::fs::read(from.join("take.f32")).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        let (take_rate, secs) = (dir.project.sample_rate, samples.len() as f64 / dir.project.sample_rate as f64);
        let backing = session::load_for_deck(&dir, &parts.accompaniment, rate).unwrap();
        let vocals = session::load_for_deck(&dir, &parts.vocals, rate).unwrap();
        let mut settings = Settings::default();
        settings.use_tune_preset(&std::env::var("AMS_TUNE").unwrap_or("natural".into()));
        settings.use_voice_preset("standard");
        let mut song = Song::from_loaded(crate::jobs::Loaded { dir, parts, melody, rate, backing, vocals, key: None }, &settings, &egui::Context::default()).unwrap();
        song.apply_take(super::super::RawTake { samples: samples.into(), rate: take_rate, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 }, &settings).unwrap();
        song.set_compare(true, &settings);
        let settle = |song: &mut Song| while song.building() || song.preview_wanted {
            song.tick(&settings).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        };
        settle(&mut song);
        song.start_preview_at(&settings, 60.0).unwrap();
        settle(&mut song);
        println!("{} notes, {secs:.0} s at {take_rate} Hz, output at {rate} Hz", song.sung_notes.len());
        for (i, at) in [0.25, 0.5, 0.75, 0.4, 0.6].into_iter().enumerate() {
            let note = song.sung_notes[(song.sung_notes.len() as f64 * at) as usize];
            let edit = song.edit_of(&note);
            let before = song.audition.loaded.as_ref().unwrap().0.clone();
            song.set_edit(match i {
                0 | 3 => NoteEdit { pitch: Some(note.placed + 2.0), ..edit },
                1 => NoteEdit { gain_db: 4.0, ..edit },
                2 => NoteEdit { formant: 2.0, vibrato: Some(0.2), ..edit },
                _ => NoteEdit { start_shift_ms: 40.0, ..edit },
            });
            let start = Instant::now();
            song.refresh(&settings);
            let (mut heard, mut early) = (None, None);
            while song.building() || song.preview_wanted {
                song.tick(&settings).unwrap();
                if heard.is_none() && song.audition.loaded.as_ref().is_some_and(|now| !Arc::ptr_eq(&now.0, &before)) {
                    heard = Some(start.elapsed());
                    early = song.audition.quick.as_ref().map(|q| q.mix.clone());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(song.finished_current());
            println!("edit {i} at {:.1} s: heard after {:.2?}, final after {:.2?}", note.start_secs, heard.unwrap_or(start.elapsed()), start.elapsed());
            let Some(early) = early else { continue };
            let last = song.audition.loaded.as_ref().unwrap().0.clone();
            let frames = early.samples.len().min(last.samples.len()) / 2;
            let level = |x: &mut dyn Iterator<Item = f32>| { let (n, sum) = x.fold((0usize, 0.0f64), |(n, sum), s| (n + 1, sum + s as f64 * s as f64)); 10.0 * (sum / n as f64).log10() };
            let at = |secs: f64| (secs.max(0.0) * rate as f64) as usize;
            for (what, part) in [("around the note", at(note.start_secs - 1.0)..at(note.end_secs + 2.0).min(frames)), ("whole song", 0..frames)] {
                let part = part.start * 2..part.end * 2;
                let own = level(&mut last.samples[part.clone()].iter().copied());
                let before = level(&mut before.samples[part.clone()].iter().zip(&last.samples[part.clone()]).map(|(a, b)| a - b));
                let off = level(&mut early.samples[part.clone()].iter().zip(&last.samples[part]).map(|(a, b)| a - b));
                println!("    {what}: early against final {:.1} dB (the change itself {:.1} dB)", off - own, before - own);
            }
        }
    }

    #[test]
    fn dry_comparison_cache_obeys_track_changes() {
        let base = Recipe {
            take: "take-1".into(), take_start: 0., take_key: 0,
            tune: None, edits: vec![], chain: ChainSettings::off(),
            mix: MixSettings::default(), voices: Default::default(), compare: true, arrangement: Default::default(),
        };
        let mut changed = base.clone();
        changed.compare = false;
        assert!(base.same_song(&changed));
        changed.chain = ChainSettings::standard();
        assert!(base.same_original(&changed) && !base.same_song(&changed));
        changed.mix.mute_vocal = true;
        assert!(!base.same_original(&changed));
        changed.mix = base.mix;
        changed.take_start += 0.035;
        assert!(!base.same_original(&changed));
    }
}
