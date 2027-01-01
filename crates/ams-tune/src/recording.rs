//! A take kept at hand while it is being corrected. Listening to it (where
//! its pitch is, what is a consonant) does not depend on how it is
//! corrected, and most of it stays as it is from one change to the next, so
//! only what changed is worked on again.

use crate::{analyse_heard, correct_heard, grains, unvoiced, Corrected, Note, NoteEdit, Target, TuneOptions};
use ams_core::{Error, Result};
use ams_dsp::pitch::{default_level_floor, PitchStream, PitchTrack, HOP_SECS};
use std::sync::{Arc, Mutex, OnceLock};

/// A note's frame its correction is carried past: (frame, pitch there,
/// frame of the note).
type Held = Vec<(usize, f32, usize)>;

/// What there is to hear in a take, whatever is done to it.
#[derive(Debug)]
pub(crate) struct Heard {
    /// Its pitch, cleaned.
    pub track: PitchTrack,
    /// Level per frame, and the highest.
    pub levels: Vec<f32>,
    pub loudest: f32,
    /// Its length in seconds.
    pub secs: f64,
    /// Consonants and breaths.
    pub unvoiced: unvoiced::Spans,
    /// The samples without their constant offset, when they have one: a
    /// voice riding on an offset looks alike everywhere, and its peaks all
    /// look high.
    pub centred: Option<Vec<f32>>,
    /// Frames where a note goes on past its found end, stopping at the
    /// unvoiced spans or not.
    held: [OnceLock<Held>; 2],
}

/// An offset this small against the level is no matter.
const OFFSET_SHARE: f64 = 0.02;

impl Heard {
    /// `None` when there is too little to find a note in.
    pub fn of(samples: &[f32], rate: u32) -> Result<Option<Self>> {
        if rate < 8_000 {
            return Err(Error::Invalid("pitch correction needs at least 8 kHz".into()));
        }
        if samples.len() < rate as usize / 10 {
            return Ok(None);
        }
        let mut stream = PitchStream::new(rate, HOP_SECS)?;
        let mut frames = Vec::new();
        for block in samples.chunks(1 << 16) {
            stream.push(block, &mut frames);
        }
        let mut track = PitchTrack { hop_secs: HOP_SECS, offset_secs: stream.frame_time(0), ..Default::default() };
        let loudest = frames.iter().map(|f| f.rms).fold(0.0f32, f32::max);
        let floor = default_level_floor().max(loudest * 10f32.powf(-35.0 / 20.0));
        for f in &frames {
            track.push_frame(f, floor);
        }
        let track = track.cleaned(0.06);
        let (sum, power) = samples.iter().fold((0.0f64, 0.0f64), |(sum, power), s| (sum + *s as f64, power + *s as f64 * *s as f64));
        let offset = sum / samples.len() as f64;
        let centred = (offset.abs() > OFFSET_SHARE * (power / samples.len() as f64).sqrt()).then(|| samples.iter().map(|s| s - offset as f32).collect());
        Ok(Some(Heard {
            unvoiced: unvoiced::spans(samples, rate, &track),
            track,
            levels: frames.iter().map(|f| f.rms).collect(),
            loudest,
            secs: samples.len() as f64 / rate as f64,
            centred,
            held: Default::default(),
        }))
    }

    /// Where the notes of the take (`samples`) go on past their ends.
    pub fn held(&self, samples: &[f32], rate: u32, protects: bool) -> &Held {
        self.held[protects as usize].get_or_init(|| {
            let hop = self.track.hop_secs;
            let consonant = |t: f64| protects && self.unvoiced.iter().any(|(a, b)| (a - hop..=b + hop).contains(&t));
            grains::held(self.centred.as_deref().unwrap_or(samples), rate, &self.track.midi, |k| self.track.time(k), consonant)
        })
    }
}

/// A take with what is known about it and the last correction made of it.
pub struct Recording {
    samples: Arc<Vec<f32>>,
    rate: u32,
    heard: Option<Heard>,
    last: Mutex<Option<Arc<Corrected>>>,
}

impl Recording {
    pub fn new(samples: impl Into<Arc<Vec<f32>>>, rate: u32) -> Result<Self> {
        let samples = samples.into();
        let heard = Heard::of(&samples, rate)?;
        Ok(Recording { samples, rate, heard, last: Mutex::new(None) })
    }

    pub fn samples(&self) -> &Arc<Vec<f32>> {
        &self.samples
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// [`crate::analyse`] of this take.
    pub fn analyse(&self, target: Target, opts: &TuneOptions, edits: &[NoteEdit]) -> (Vec<Note>, unvoiced::Spans) {
        self.heard.as_ref().map_or_else(Default::default, |heard| analyse_heard(heard, target, opts, edits))
    }

    /// [`crate::correct`] of this take. What stays the same is taken from
    /// the correction before, so after a change to one note it takes a
    /// moment; the result is the same, sample for sample. Asked for twice at
    /// once, the second waits and then has nothing left to do.
    pub fn correct(&self, target: Target, opts: &TuneOptions, edits: &[NoteEdit]) -> Arc<Corrected> {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let made = Arc::new(match &self.heard {
            Some(heard) => correct_heard(&self.samples, self.rate, heard, target, opts, edits, last.as_deref()),
            None => Corrected::unchanged(&self.samples),
        });
        *last = Some(made.clone());
        made
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::correct;

    const RATE: u32 = 44_100;

    /// Sung phrases with a hiss before each and a pause after it, none of
    /// them quite in tune.
    fn phrases(pitches: &[&[f32]]) -> Vec<f32> {
        let mut seed = 7u32;
        let mut noise = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 - 0.5
        };
        let mut x = vec![0.0f32; RATE as usize / 5];
        for phrase in pitches {
            x.extend((0..RATE as usize / 12).map(|_| 0.1 * noise()));
            let mut cycle = 0.0f32;
            let n = RATE as usize * 45 / 100;
            for (k, pitch) in phrase.iter().enumerate() {
                for i in 0..n {
                    let hz = 440.0 * 2f32.powf((pitch + 0.2 * (i as f32 * 5.0 * std::f32::consts::TAU / RATE as f32).sin() - 69.0) / 12.0);
                    cycle = (cycle + hz / RATE as f32).fract();
                    let (first, last) = (k == 0, k + 1 == phrase.len());
                    let edge = (if first { i } else { n }).min(if last { n - i } else { n }) as f32 / 800.0;
                    let tone: f32 = (1..=12).map(|h| (h as f32 * cycle * std::f32::consts::TAU).sin() / h as f32).sum();
                    x.push(edge.min(1.0) * (0.12 * tone + 0.004 * noise()));
                }
            }
            x.extend((0..RATE as usize * 3 / 10).map(|_| 0.0002 * noise()));
        }
        x
    }

    #[test]
    fn a_change_to_one_note_gives_the_same_sound_as_making_all_of_it() {
        let x = phrases(&[&[57.3, 60.2], &[62.3], &[59.7, 57.4, 55.3], &[64.2], &[60.3, 62.4]]);
        let take = Recording::new(x.clone(), RATE).unwrap();
        let opts = TuneOptions::natural();
        let notes = take.analyse(Target::Chromatic, &opts, &[]).0;
        assert_eq!(notes.len(), 9, "{notes:?}");
        let on = |k: usize| NoteEdit { start_secs: notes[k].start_secs, ..Default::default() };
        let steps: Vec<(&str, Vec<NoteEdit>)> = vec![
            ("nothing", vec![]),
            ("pitch", vec![NoteEdit { pitch: Some(64.0), ..on(2) }]),
            ("level", vec![NoteEdit { pitch: Some(64.0), gain_db: 4.0, ..on(2) }]),
            ("timbre and vibrato", vec![NoteEdit { pitch: Some(64.0), ..on(2) }, NoteEdit { formant: 2.0, vibrato: Some(0.0), ..on(4) }]),
            ("as sung", vec![NoteEdit { bypass: true, ..on(4) }]),
            ("first timing", vec![NoteEdit { bypass: true, ..on(4) }, NoteEdit { end_shift_ms: 90.0, ..on(6) }]),
            ("another timing", vec![NoteEdit { end_shift_ms: 90.0, ..on(6) }, NoteEdit { start_shift_ms: -60.0, end_shift_ms: -50.0, ..on(2) }]),
            ("split", vec![NoteEdit { start_secs: notes[6].start_secs + 0.2, split: true, pitch: Some(66.0), ..Default::default() }]),
            ("joined", vec![NoteEdit { joined: true, ..on(8) }]),
            ("nothing again", vec![]),
        ];
        let mut heard = Vec::new();
        for (what, edits) in &steps {
            let whole = correct(&x, RATE, Target::Chromatic, &opts, edits).unwrap();
            let changed = take.correct(Target::Chromatic, &opts, edits);
            assert_eq!(changed.audio.len(), x.len());
            let different = changed.audio.iter().zip(whole.audio.iter()).filter(|(a, b)| a.to_bits() != b.to_bits()).count();
            assert_eq!(different, 0, "{what}: samples not the same as in the whole take made afresh");
            assert_eq!((&changed.notes, &changed.unvoiced), (&whole.notes, &whole.unvoiced), "{what}");
            heard.push(changed);
        }
        assert_ne!(heard[1].audio, heard[0].audio);
        assert_eq!(heard[9].audio, heard[0].audio);
        // Other settings, and back.
        for opts in [TuneOptions::electronic(), TuneOptions { protect_unvoiced: false, ..opts.clone() }, opts] {
            let whole = correct(&x, RATE, Target::Shift(1.0), &opts, &[]).unwrap();
            assert!(take.correct(Target::Shift(1.0), &opts, &[]).audio == whole.audio);
        }
    }

    #[test]
    fn a_change_stays_between_the_pauses_around_it() {
        let x = phrases(&[&[57.3, 60.2], &[62.3], &[59.7, 57.4]]);
        let take = Recording::new(x, RATE).unwrap();
        let opts = TuneOptions::natural();
        let before = take.correct(Target::Chromatic, &opts, &[]);
        let note = before.notes[2].clone();
        let edit = NoteEdit { start_secs: note.start_secs, pitch: Some(65.0), formant: -1.0, ..Default::default() };
        let after = take.correct(Target::Chromatic, &opts, &[edit]);
        let changed: Vec<usize> = (0..after.audio.len()).filter(|i| after.audio[*i] != before.audio[*i]).collect();
        let (from, to) = (changed[0] as f64 / RATE as f64, changed[changed.len() - 1] as f64 / RATE as f64);
        assert!(from > before.notes[1].end_secs + 0.05 && to < before.notes[3].start_secs - 0.05, "changed from {from:.2} to {to:.2} s for {note:?}");
        assert!(from < note.start_secs + 0.05 && to > note.end_secs - 0.05);
    }

    /// How long one change takes in a long take: AMS_LONG_SONG is a folder
    /// with take.f32 (mono, 44.1 kHz).
    #[test]
    #[ignore = "measuring; needs a long take"]
    fn one_change_in_a_long_take() {
        let Some(folder) = std::env::var_os("AMS_LONG_SONG") else { return };
        let x: Vec<f32> = std::fs::read(std::path::Path::new(&folder).join("take.f32")).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect();
        let timed = |what: &str, start: std::time::Instant| println!("{what}: {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
        let opts = TuneOptions::natural();
        let start = std::time::Instant::now();
        let take = Recording::new(x.clone(), RATE).unwrap();
        timed("listening", start);
        let start = std::time::Instant::now();
        let first = take.correct(Target::Chromatic, &opts, &[]);
        timed("first correction", start);
        let mut edits: Vec<NoteEdit> = Vec::new();
        let long: Vec<_> = first.notes.iter().enumerate().filter(|(_, n)| n.end_secs - n.start_secs > 0.3).collect();
        for (k, note) in long.iter().step_by(long.len() / 12) {
            let on = NoteEdit { start_secs: note.start_secs, ..Default::default() };
            edits.push(match edits.len() % 4 {
                0 => NoteEdit { pitch: Some(note.sung.round() + 2.0), ..on },
                1 => NoteEdit { gain_db: 4.0, formant: 2.0, ..on },
                2 => NoteEdit { end_shift_ms: 60.0, ..on },
                _ => NoteEdit { vibrato: Some(0.0), bypass: false, pitch: Some(note.sung.round() - 1.0), ..on },
            });
            let start = std::time::Instant::now();
            let changed = take.correct(Target::Chromatic, &opts, &edits);
            timed(&format!("change to note {k}"), start);
            let start = std::time::Instant::now();
            let whole = correct(&x, RATE, Target::Chromatic, &opts, &edits).unwrap();
            timed("  all of it afresh", start);
            assert!(changed.audio == whole.audio, "not the same after a change to note {k}");
        }
        println!("{} notes, {} edits: every sample the same", first.notes.len(), edits.len());
    }
}
