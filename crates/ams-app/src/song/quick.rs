//! Hearing a changed note at once. Making the finished song again takes
//! seconds on a long one. After a change to notes (or to the correction)
//! only the stretches of the voice that are different are worked on here, on
//! a thread of their own, and put into a copy of the song at hand at the
//! output's rate; the exact song replaces it as soon as it is made.
//!
//! What is made here is only ever played. It never becomes [`Song::mix`],
//! so nothing of it can be exported, stored or measured.

use super::finish::{by_hand_only, convert, Recipe, Tuned};
use super::{points, Song};
use ams_core::{db_to_lin, AudioBuffer, Error, Result};
use ams_dsp::pitch::{track_pitch, PitchTrack, HOP_SECS};
use ams_project::{Project, ProjectDir};
use ams_sing::session::{self, Listened, Note as SungNote, StoredTake};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

/// More than this is not worked on early: for its memory, not its time (all
/// of a 4.5 minute song takes about a second, a fifth of the exact one).
const MOST_SECS: f64 = 420.0;

/// How hard the limiter may have worked. At 2.8 dB what is heard early is off
/// by 22 dB less than the change itself, at 9.5 dB only by 6.
const MOST_LIMITED_DB: f64 = 3.0;

/// The voice in a finished song and the levels it was made with.
pub(super) struct Basis {
    pub recipe: Recipe,
    /// The corrected take (`None`: as sung) and its notes.
    pub tuned: Option<Tuned>,
    pub notes: Vec<SungNote>,
    /// Into the effects, in the mix, and the mix as a whole.
    pub input_gain_db: f32,
    pub vocal_gain_db: f32,
    pub master_db: f64,
    /// The most the limiter took off.
    pub limited_db: f64,
}

/// Sound at the output's rate, and what it was converted from.
pub(super) type Converted = (Arc<AudioBuffer>, Arc<AudioBuffer>);

/// A finished song at the output's rate.
#[derive(Clone)]
pub(super) struct Ready {
    pub basis: Arc<Basis>,
    pub mix: Converted,
    /// The unprocessed one, to compare with.
    pub dry: Option<Converted>,
}

/// The notes and the curve of a change that is not made in full yet are
/// shown: whose they are, and the exact ones they stand in for.
pub(super) struct Early {
    pub recipe: Recipe,
    notes: Vec<SungNote>,
    points: Vec<(f64, f32)>,
}

/// The song at hand with a change worked in.
pub(super) struct Changed {
    pub recipe: Recipe,
    pub mix: Arc<AudioBuffer>,
    basis: Arc<Basis>,
    notes: Vec<SungNote>,
    /// The new curve of the voice where it changed: from, to, points.
    curves: Vec<(f64, f64, Vec<(f64, f32)>)>,
}

/// The change being worked in; dropping it stops the work.
pub(super) struct Changing {
    recipe: Recipe,
    rx: Receiver<Result<Option<Changed>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Changing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Inputs {
    root: PathBuf,
    project: Project,
    take: StoredTake,
    melody: PitchTrack,
    recipe: Recipe,
    ready: Ready,
    listened: Arc<Listened>,
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn work(inputs: Inputs, stop: &AtomicBool) -> Result<Option<Changed>> {
    let Inputs { root, project, take, melody, recipe, ready, listened } = inputs;
    let dir = ProjectDir { root, project };
    let stopped = || stop.load(Ordering::Relaxed);
    let recording = listened.to(&dir, &take.asset)?;
    let (voice, notes) = match recipe.tune.or_else(|| (!recipe.edits.is_empty()).then(by_hand_only)) {
        None => (recording.samples().clone(), session::take_notes_heard(&dir, &take, &listened)?),
        Some(spec) => {
            let made = session::correct_take(&dir, &take, &melody, spec, recipe.take_key as f32, &recipe.edits, &listened)?;
            (made.voice().clone(), made.notes(&take))
        }
    };
    if stopped() {
        return Ok(None);
    }
    let before = ready.basis.tuned.as_ref().map_or(recording.samples(), |t| &t.0.voice);
    let clip = dir.project.tracks.iter().find(|t| t.id == take.track_id).and_then(|t| t.clips.first()).ok_or_else(|| Error::Project("the take is not on its track".into()))?;
    // Everything is converted on whole frames of both rates, as it is in
    // the song as a whole.
    let (rate, song_rate, out_rate) = (recording.rate(), dir.project.sample_rate, ready.mix.0.sample_rate);
    let step = (rate / gcd(rate, song_rate)) as usize;
    let skipped = clip.source_offset as usize;
    let Some(changes) = ams_sing::quick::changes(before, &voice, rate, &take, &recipe.chain, recipe.mix.vocal_pan, ready.basis.input_gain_db, (skipped, step), MOST_SECS, stopped) else { return Ok(None) };
    let level = db_to_lin(ready.basis.vocal_gain_db + clip.gain_db);
    let master = db_to_lin(ready.basis.master_db as f32);
    let mut mix = (*ready.mix.0).clone();
    let mut curves = Vec::new();
    for change in changes {
        let secs = |frame: usize| frame as f64 / rate as f64;
        let near = change.touched.start.saturating_sub(rate as usize / 4)..(change.touched.end + rate as usize / 4).min(voice.len());
        let mut pitch = track_pitch(&voice[near.clone()], rate, HOP_SECS)?;
        pitch.offset_secs += secs(near.start) + take.song_start_secs;
        let (from, to) = (secs(change.touched.start) + take.song_start_secs, secs(change.touched.end) + take.song_start_secs);
        curves.push((from, to, points(&pitch).into_iter().filter(|p| (from..to).contains(&p.0)).collect()));

        let leveled = |x: Vec<f32>| -> Result<Vec<f32>> { Ok(convert(&x, rate, song_rate, stop)?.into_iter().map(|s| s * level).collect()) };
        let first = clip.start as usize + (change.from - skipped) / step * (song_rate / gcd(rate, song_rate)) as usize;
        let mut added = recipe.arrangement.change(leveled(change.before)?, leveled(change.after)?, first, song_rate);
        added.iter_mut().for_each(|s| *s *= master);
        let (step, out_step) = ((song_rate / gcd(song_rate, out_rate)) as usize, (out_rate / gcd(song_rate, out_rate)) as usize);
        added.splice(0..0, std::iter::repeat_n(0.0, first % step * 2));
        let added = convert(&added, song_rate, out_rate, stop)?;
        let at = first / step * out_step * 2;
        add(&mut mix, &added, at, db_to_lin(recipe.mix.ceiling_dbtp as f32));
        if stopped() {
            return Ok(None);
        }
    }
    Ok(Some(Changed { recipe, mix: Arc::new(mix), basis: ready.basis, notes, curves }))
}

/// Add stereo sound to `mix` at sample `at`; what gets louder by it than it
/// was and than `ceiling` is limited, as the master would.
fn add(mix: &mut AudioBuffer, added: &[f32], at: usize, ceiling: f32) {
    if mix.samples.len() < at + added.len() {
        mix.samples.resize(at + added.len(), 0.0);
    }
    let part = &mut mix.samples[at..at + added.len()];
    let ceiling = part.iter().fold(ceiling, |m, s| m.max(s.abs()));
    part.iter_mut().zip(added).for_each(|(s, a)| *s += a);
    ams_dsp::fx::limit(part, 2, mix.sample_rate, ceiling);
}

impl Song {
    /// Work the change to the correction into the song at hand, when that is
    /// all that changed since it was made.
    pub(super) fn start_change(&mut self) {
        let audition = &mut self.audition;
        let wanted = self.wanted.as_ref().filter(|w| !w.mix.mute_vocal && w.arrangement.extra_solo.is_none() && !w.arrangement.voice.muted);
        let (Some(wanted), Some(take), Some(ready)) = (wanted, &self.take, &audition.ready) else {
            audition.changing = None;
            return;
        };
        if audition.changing.as_ref().is_some_and(|c| c.recipe.same_song(wanted)) || audition.quick.as_ref().is_some_and(|c| c.recipe.same_song(wanted)) {
            return;
        }
        audition.changing = None;
        // A voice made from the take (a harmony, a double) would go on with
        // the note as it was; and where the limiter works hard, what was
        // there cannot be taken out of what it left. Both leave the old note
        // behind the new one: the exact song is waited for.
        if wanted.voices.any() || ready.basis.limited_db > MOST_LIMITED_DB {
            return;
        }
        let useful = ready.mix.0.sample_rate == self.deck.sample_rate() && ready.basis.recipe.same_but_tuning(wanted) && !ready.basis.recipe.same_song(wanted);
        if !useful {
            return;
        }
        let inputs = Inputs { root: self.dir.root.clone(), project: self.dir.project.clone(), take: take.clone(), melody: self.melody.clone(), recipe: wanted.clone(), ready: ready.clone(), listened: audition.listened.clone().unwrap_or_default() };
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (stops, ctx) = (stop.clone(), self.ctx.clone());
        let started = std::thread::Builder::new().name("changed-note".into()).spawn(move || {
            if tx.send(work(inputs, &stops)).is_ok() {
                ctx.request_repaint();
            }
        });
        // Without the thread the exact song is waited for.
        audition.changing = started.ok().map(|_| Changing { recipe: wanted.clone(), rx, stop });
    }

    /// Take in a change that has been worked in.
    pub(super) fn poll_change(&mut self) {
        let Some(changing) = &self.audition.changing else { return };
        let done = match changing.rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            done => done,
        };
        self.audition.changing = None;
        // When it did not work, making the exact song says why.
        let Ok(Ok(Some(mut changed))) = done else { return };
        let Some(wanted) = self.wanted.as_ref().filter(|w| w.same_song(&changed.recipe)) else { return };
        // The notes and the curve are known too, unless the exact ones
        // already are.
        if !self.tuned_recipe.as_ref().is_some_and(|r| r.same_tuning(wanted)) {
            let mut points = changed.basis.tuned.as_ref().map_or_else(Vec::new, |t| t.1.clone());
            for (from, to, curve) in changed.curves.drain(..) {
                points.retain(|p| !(from..to).contains(&p.0));
                let at = points.partition_point(|p| p.0 < from);
                points.splice(at..at, curve);
            }
            let notes = std::mem::replace(&mut self.sung_notes, std::mem::take(&mut changed.notes));
            let points = std::mem::replace(&mut self.tuned_points, points);
            let recipe = changed.recipe.clone();
            match &mut self.audition.early {
                Some(early) => early.recipe = recipe,
                None => self.audition.early = Some(Early { recipe, notes, points }),
            }
        }
        self.audition.quick = Some(changed);
        self.preview_wanted |= self.preview.is_some();
    }

    /// Show the exact notes and curve again when they are those wanted now:
    /// a change was taken back before it was made in full.
    pub(super) fn show_exact_notes(&mut self) {
        let Some(wanted) = &self.wanted else { return };
        if self.tuned_recipe.as_ref().is_some_and(|r| r.same_tuning(wanted)) {
            if let Some(early) = self.audition.early.take() {
                (self.sung_notes, self.tuned_points) = (early.notes, early.points);
            }
            return;
        }
        let Some(basis) = self.audition.basis.clone().filter(|b| b.recipe.same_tuning(wanted)) else { return };
        self.audition.early = None;
        self.sung_notes = basis.notes.clone();
        self.tuned_points = basis.tuned.as_ref().map_or_else(Vec::new, |t| t.1.clone());
        self.tuned_pitch_score = basis.tuned.as_ref().map(|t| t.2);
        self.tuned = basis.tuned.as_ref().map(|t| t.0.clone());
        // Its file goes when a newer correction by hand is stored; then it
        // is made again.
        let stored = self.tuned.as_ref().is_none_or(|t| self.dir.project.asset(&t.asset.id).is_some());
        self.tuned_recipe = stored.then(|| basis.recipe.clone());
    }

    /// Whose notes `sung_notes` are.
    pub(super) fn notes_recipe(&self) -> Option<&Recipe> {
        self.audition.early.as_ref().map(|e| &e.recipe).or(self.tuned_recipe.as_ref())
    }

    /// Whether what is heard is the newest change, not made in full yet.
    pub fn heard_early(&self) -> bool {
        !self.finished_current() && self.audition.quick.as_ref().zip(self.wanted.as_ref()).is_some_and(|(quick, wanted)| quick.recipe.same_song(wanted))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::env::Settings;
    use session::NoteEdit;
    use std::time::Duration;

    const RATE: u32 = 44_100;
    const NOTES: [f32; 12] = [60.0, 62.0, 64.0, 65.0, 67.0, 65.0, 64.0, 62.0, 60.0, 62.0, 64.0, 60.0];

    /// One note a second from 1 s on, each followed by a pause.
    fn voice(sharp: f32, level: f32) -> Vec<f32> {
        let mut phase = 0.0f64;
        (0..14 * RATE as usize)
            .map(|i| {
                let t = i as f64 / RATE as f64 - 1.0;
                let Some(midi) = (t >= 0.0).then(|| NOTES.get(t as usize)).flatten() else { return 0.0 };
                phase += 440.0 * 2f64.powf((midi + sharp - 69.0) as f64 / 12.0) / RATE as f64;
                let within = t.fract();
                let loud = (within / 0.03).min((0.7 - within) / 0.03).clamp(0.0, 1.0);
                let wave: f64 = (1..=12).map(|h| (std::f64::consts::TAU * h as f64 * phase).sin() / h as f64).sum();
                level * (loud * wave) as f32
            })
            .collect()
    }

    /// The backing.
    fn hum() -> Vec<f32> {
        (0..14 * RATE as usize).map(|i| 0.1 * (std::f64::consts::TAU * 110.0 * i as f64 / RATE as f64).sin() as f32).collect()
    }

    /// A song of 14 s with a take a little sharp, on a deck that plays into
    /// nothing.
    pub(crate) fn song(root: &std::path::Path) -> (Song, Settings) {
        ams_engine::silent_output_only();
        let wav = |name: &str, samples: Vec<f32>| {
            let path = root.join(name);
            ams_media::write_wav(&path, &AudioBuffer { sample_rate: RATE, channels: 1, samples }, ams_media::BitDepth::F32, false).unwrap();
            path
        };
        let (guide, back) = (wav("guide.wav", voice(0.0, 0.15)), wav("back.wav", hum()));
        let mut dir = ams_project::ProjectDir::create(root, "early", RATE).unwrap();
        let (parts, melody) = session::prepare_pair(&mut dir, &guide, &back).unwrap();
        let backing = session::load_for_deck(&dir, &parts.accompaniment, RATE).unwrap();
        let vocals = session::load_for_deck(&dir, &parts.vocals, RATE).unwrap();
        let mut settings = Settings::default();
        settings.use_tune_preset("natural");
        settings.use_voice_preset("standard");
        let mut song = Song::from_loaded(crate::jobs::Loaded { dir, parts, melody, rate: RATE, backing, vocals, key: None }, &settings, &eframe::egui::Context::default()).unwrap();
        song.apply_take(super::super::RawTake { samples: voice(0.3, 0.2).into(), rate: RATE, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 }, &settings).unwrap();
        // As in the console: kept ready to compare and to be changed.
        song.set_compare(true, &settings);
        settle(&mut song, &settings);
        while song.audition.ready.is_none() || song.audition.converting.is_some() {
            song.tick(&settings).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        (song, settings)
    }

    fn settle(song: &mut Song, settings: &Settings) {
        while song.building() || song.preview_wanted {
            song.tick(settings).unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait for the change to be worked in, whatever the exact build does.
    fn worked_in(song: &mut Song) {
        assert!(song.audition.changing.is_some(), "nothing is worked in");
        while song.audition.changing.is_some() {
            song.poll_change();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn raise(song: &mut Song, settings: &Settings, i: usize, by: f32) {
        let note = song.sung_notes[i];
        let edit = NoteEdit { pitch: Some(note.placed + by), ..song.edit_of(&note) };
        song.set_edit(edit);
        song.refresh(settings);
    }

    fn rms(x: impl Iterator<Item = f32>) -> f32 {
        let (n, sum) = x.fold((0, 0.0), |(n, sum), s| (n + 1, sum + s * s));
        (sum / n as f32).sqrt()
    }

    #[test]
    fn a_changed_note_is_heard_first_and_the_exact_song_takes_its_place() {
        let (root, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (mut song, settings) = song(root.path());
        assert_eq!(song.sung_notes.len(), NOTES.len());
        song.start_preview_at(&settings, 2.0).unwrap();
        settle(&mut song, &settings);
        let made = song.mix.as_ref().unwrap().0.clone();
        raise(&mut song, &settings, 5, 2.0);
        worked_in(&mut song);
        // Heard, with its note shown; the song that is exported is not
        // touched, and not taken for finished.
        assert!(song.heard_early() && song.notes_current() && !song.finished_current());
        assert!(Arc::ptr_eq(&song.mix.as_ref().unwrap().0, &made));
        assert!((song.sung_notes[5].placed - NOTES[5] - 2.0).abs() < 0.1, "{}", song.sung_notes[5].placed);
        let early = song.audition.quick.as_ref().unwrap().mix.clone();
        while !song.audition.loaded.as_ref().is_some_and(|l| Arc::ptr_eq(&l.0, &early)) {
            song.advance_preview().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(song.preview.is_some());

        settle(&mut song, &settings);
        assert!(song.finished_current() && !song.heard_early() && song.audition.quick.is_none());
        let exact = song.mix.as_ref().unwrap().0.clone();
        assert!(Arc::ptr_eq(&song.audition.loaded.as_ref().unwrap().0, &exact), "the exact song is the one heard at the end");
        let n = early.samples.len().min(exact.samples.len());
        let level = rms(exact.samples.iter().copied());
        // The voice's level and the loudness of the whole are measured anew
        // for the exact song, which moves voice and backing by a hair each;
        // with that taken out nothing else differs.
        let (heard, exact_part, hum) = (&early.samples[..n], &exact.samples[..n], hum());
        let hum: Vec<f32> = (0..n).map(|i| hum.get(i / 2).copied().unwrap_or(0.0)).collect();
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| *a as f64 * *b as f64).sum::<f64>();
        let (vv, vh, hh) = (dot(heard, heard), dot(heard, &hum), dot(&hum, &hum));
        let (v, h) = (dot(heard, exact_part), dot(&hum, exact_part));
        let det = vv * hh - vh * vh;
        let (all, backing) = (((v * hh - h * vh) / det) as f32, ((h * vv - v * vh) / det) as f32);
        assert!((all - 1.0).abs() < 0.01 && backing.abs() < 0.03, "{all} {backing}");
        let off = rms((0..n).map(|i| all * heard[i] + backing * hum[i] - exact_part[i]));
        let change = rms((0..n).map(|i| made.samples[i] - exact_part[i]));
        assert!(off < 0.0003 * level && off < 0.001 * change, "early {off}, change {change}, mix {level}");

        // And it is the song made from nothing with the same edit.
        let (mut again, _) = self::song(other.path());
        again.set_edits(song.edits.clone());
        again.audition = Default::default();
        again.refresh(&settings);
        settle(&mut again, &settings);
        assert!(again.mix.as_ref().unwrap().0.samples == exact.samples);
    }

    #[test]
    fn an_edit_taken_back_brings_its_notes_back_at_every_stage() {
        let root = tempfile::tempdir().unwrap();
        let (mut song, settings) = song(root.path());
        let (notes, points, made) = (song.sung_notes.clone(), song.tuned_points.clone(), song.mix.as_ref().unwrap().0.clone());
        let placed = |notes: &[SungNote]| notes.iter().map(|n| n.placed).collect::<Vec<_>>();
        let back = |song: &mut Song| {
            song.set_edits(Vec::new());
            song.refresh(&settings);
            assert!(song.finished_current() && song.notes_current());
            assert_eq!(placed(&song.sung_notes), placed(&notes));
            assert!(song.tuned_points == points);
        };
        // While it is only heard early, two edits deep.
        raise(&mut song, &settings, 5, 2.0);
        worked_in(&mut song);
        raise(&mut song, &settings, 7, 1.0);
        worked_in(&mut song);
        assert!(song.tuned_points != points && placed(&song.sung_notes) != placed(&notes));
        back(&mut song);
        settle(&mut song, &settings);
        assert!(song.finished_current() && Arc::ptr_eq(&song.mix.as_ref().unwrap().0, &made), "nothing was made anew");
        assert!(song.audition.quick.as_ref().is_none_or(|q| !q.recipe.edits.is_empty()) && !song.heard_early());

        // Once its corrected take is there, before its song is.
        let corrected = |song: &mut Song, edits: &[NoteEdit]| loop {
            let message = song.build.as_ref().unwrap().recv().unwrap();
            song.take_message(message).unwrap();
            if song.tuned_recipe.as_ref().is_some_and(|r| r.edits == edits) { break; }
        };
        // The notes can be exported again: the take they are read from is there.
        let complete = |song: &Song| {
            assert!(song.finished_current() && song.tuned_recipe.as_ref().is_some_and(|r| r.same_tuning(song.wanted.as_ref().unwrap())));
            assert!(song.tuned.as_ref().is_some_and(|t| song.dir.asset_path(&t.asset).exists() && song.dir.project.asset(&t.asset.id).is_some()));
        };
        raise(&mut song, &settings, 5, 2.0);
        let one = song.edits.clone();
        corrected(&mut song, &one);
        back(&mut song);
        settle(&mut song, &settings);
        complete(&song);
        assert!(song.mix.as_ref().unwrap().0.samples == made.samples);

        // Of the corrections by hand only the newest is kept on disk: going
        // back to the one before it, that is made again.
        song.set_edits(one.clone());
        song.refresh(&settings);
        settle(&mut song, &settings);
        let made = song.mix.as_ref().unwrap().0.clone();
        raise(&mut song, &settings, 7, 1.0);
        let two = song.edits.clone();
        corrected(&mut song, &two);
        song.set_edits(one);
        song.refresh(&settings);
        settle(&mut song, &settings);
        complete(&song);
        assert!(song.mix.as_ref().unwrap().0.samples == made.samples);
    }

    #[test]
    fn a_song_closed_or_a_voice_muted_leaves_nothing_running() {
        let root = tempfile::tempdir().unwrap();
        let (mut song, settings) = song(root.path());
        raise(&mut song, &settings, 5, 2.0);
        let (early, exact) = (song.audition.changing.as_ref().unwrap().stop.clone(), song.running.as_ref().unwrap().stop.clone());
        song.solo_vocal = Some(false);
        song.refresh(&settings);
        assert!(early.load(Ordering::Relaxed) && song.audition.changing.is_none() && !song.heard_early());
        drop(song);
        assert!(exact.load(Ordering::Relaxed));
    }
}
