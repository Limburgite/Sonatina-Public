//! Backing voices made from one sung (and usually corrected) vocal: a
//! harmony a third or a fifth away in the song's key, and a double.
//!
//! The harmony moves every sung note to the scale note two (a third) or
//! four (a fifth) steps away, so the interval is major or minor as the key
//! wants it (a note outside the key gets a third or fifth of the chord it
//! belongs to, see [`diatonic_target`]), through the same formant-preserving pitch shifting as the
//! correction ([`tune_notes`] with every note placed by hand): it sounds
//! like the same singer higher or lower, not like a sped-up tape. It keeps
//! half of the lead's vibrato (backing singers sing straighter, and two
//! voices with identical vibrato fuse into one) and each note is off by a
//! few cents of its own.
//!
//! The double is the lead itself, sung "again": read through a slowly
//! wandering delay, the classic automatic double tracking. The wander makes
//! the slowly varying detune (a delay that shrinks by 4 ms a second plays
//! about 7 cents sharp), so it needs no pitch shifting at all.
//!
//! Both come in a little behind the lead, by an amount chosen afresh for
//! every phrase and changed only in the pauses between phrases, and their
//! level drifts slowly by a dB or so: a second singer is never exactly on
//! time or exactly as loud. Breaths and consonants are left to the lead
//! (held 20 dB down in the backing voices), as a producer would cut them
//! from backing tracks, so the copies do not stutter "s" and "t" sounds.
//! The result has exactly the input's length; the same input always gives
//! the same voice.

use crate::{find_notes, tune_notes, Note, NoteEdit, Scale, ScaleKind, Target, TuneOptions};
use ams_core::{Error, Result};

/// Which harmony: how many scale steps from the sung note.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Interval {
    ThirdAbove,
    ThirdBelow,
    FifthAbove,
}

impl Interval {
    pub const ALL: [Interval; 3] = [Interval::ThirdAbove, Interval::ThirdBelow, Interval::FifthAbove];

    pub fn key(self) -> &'static str {
        match self {
            Interval::ThirdAbove => "third-above",
            Interval::ThirdBelow => "third-below",
            Interval::FifthAbove => "fifth-above",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|i| i.key() == key)
    }

    /// Scale steps from the sung note (a third is two steps, a fifth four).
    fn steps(self) -> i32 {
        match self {
            Interval::ThirdAbove => 2,
            Interval::ThirdBelow => -2,
            Interval::FifthAbove => 4,
        }
    }
}

/// The seven notes harmonies are built from. A pentatonic key has gaps
/// where a third would fall, so its harmonies use the major scale on the
/// same root (which contains it).
fn diatonic_steps(kind: ScaleKind) -> [i32; 7] {
    match kind {
        ScaleKind::Minor => [0, 2, 3, 5, 7, 8, 10],
        ScaleKind::Major | ScaleKind::Pentatonic => [0, 2, 4, 5, 7, 9, 11],
    }
}

/// The note (MIDI number) `interval` away from `note` in `scale`: counted in
/// scale steps, so on C in C major a third above is E (four semitones) and
/// on D it is F (three). A note outside the key gets a real third or fifth
/// that lands in the key, see [`outside_offsets`].
pub fn diatonic_target(scale: Scale, note: i32, interval: Interval) -> i32 {
    let steps = diatonic_steps(scale.kind);
    let class = (note - scale.root as i32).rem_euclid(12);
    let Some(degree) = steps.iter().position(|s| *s == class) else {
        let in_key = |n: i32| steps.contains(&(n - scale.root as i32).rem_euclid(12));
        let offsets = outside_offsets(scale, note, interval);
        return note + offsets.iter().copied().find(|o| in_key(note + o)).unwrap_or(offsets[0]);
    };
    let to = degree as i32 + interval.steps();
    note - steps[degree] + steps[to.rem_euclid(7) as usize] + 12 * to.div_euclid(7)
}

/// Semitones from a sung note outside the key to its harmony, best first.
///
/// Counting scale steps from the nearest scale note would turn many of
/// these into a second or a tritone against the singer. A note outside the
/// key is nearly always part of a chord from outside it, so the harmony
/// sings another note of that chord instead: always a real third (three or
/// four semitones), and a perfect fifth, or where that leaves the key the
/// chord's root above (a sixth: the "fifth" voice of a three-part stack
/// over the third of a chord).
///
/// Which chord depends on how the note is usually spelled in the key. In C
/// major (and A minor, which has its notes) these are C♯, F♯ and G♯, the
/// raised notes of the major chords on A, D and E that lead to D minor, G
/// and A minor (G♯ is also the leading note of A minor): each is the third
/// of its chord, so a third above is a minor third (the chord's fifth) and
/// a third below a major third (its root). And E♭ and B♭, the blue third
/// and seventh borrowed from C minor: a third above is a major third, a
/// third below a minor third. Every first choice lies in the key; the
/// others are there for any scale where it would not.
fn outside_offsets(scale: Scale, note: i32, interval: Interval) -> &'static [i32] {
    // Semitones above the tonic of the major key with these notes.
    let major_root = match scale.kind {
        ScaleKind::Minor => scale.root as i32 + 3,
        ScaleKind::Major | ScaleKind::Pentatonic => scale.root as i32,
    };
    let raised = matches!((note - major_root).rem_euclid(12), 1 | 6 | 8);
    match (interval, raised) {
        (Interval::ThirdAbove, true) => &[3, 4],
        (Interval::ThirdAbove, false) => &[4, 3],
        (Interval::ThirdBelow, true) => &[-4, -3],
        (Interval::ThirdBelow, false) => &[-3, -4],
        (Interval::FifthAbove, true) => &[7, 8, 9],
        (Interval::FifthAbove, false) => &[7, 9, 8],
    }
}

/// How a backing voice differs from a copy of the lead.
struct Feel {
    /// The delay behind the lead is picked from this range for each phrase,
    /// in seconds.
    delay: (f64, f64),
    /// The delay also wanders slowly by up to this much either way (s)...
    drift: f64,
    /// ...turning round about this often (s).
    drift_every: f64,
    /// Level drifts by up to this much either way, dB.
    level_db: f32,
    /// Cents each harmony note is off by, at most, either way.
    note_cents: f32,
    seed: u32,
}

const HARMONY: Feel = Feel { delay: (0.008, 0.026), drift: 0.0008, drift_every: 2.0, level_db: 1.5, note_cents: 4.0, seed: 0x9e37_79b9 };
/// A 2.2 ms wander turning every 1.6 s detunes by up to about 7 cents.
const DOUBLE: Feel = Feel { delay: (0.014, 0.032), drift: 0.0022, drift_every: 1.6, level_db: 1.0, note_cents: 0.0, seed: 0x85eb_ca6b };

/// The longest a backing voice lags the lead, seconds.
pub const MAX_DELAY_SECS: f64 = 0.032 + 0.0022;

/// Level of breaths, consonants and silence in a backing voice (−20 dB).
const UNVOICED_LEVEL: f32 = 0.1;
/// How far the voice is held open around a note's detected ends, and how
/// long it then takes to close (s).
const NOTE_MARGIN: f64 = 0.02;
const NOTE_RAMP: f64 = 0.03;
/// Notes closer than this are one stretch of singing; stretches further
/// apart than [`PHRASE_GAP`] are separate phrases.
const LEGATO_GAP: f64 = 0.08;
const PHRASE_GAP: f64 = 0.25;
/// Vibrato the harmony keeps of the lead's.
const HARMONY_VIBRATO: f32 = 0.5;

/// Changes nothing by itself: notes move only where an edit puts them.
/// Anything else (such as how breaths and consonants are treated) is as
/// the natural correction has it.
#[allow(clippy::needless_update)]
fn by_hand() -> TuneOptions {
    TuneOptions { strength: 0.0, retune_ms: 40.0, max_correction: 0.25, vibrato: 1.0, ..TuneOptions::natural() }
}

fn check(samples: &[f32], rate: u32) -> Result<bool> {
    if rate < 8_000 {
        return Err(Error::Invalid("backing voices need at least 8 kHz".into()));
    }
    Ok(samples.len() >= rate as usize / 10)
}

/// A harmony to `samples` (mono), `interval` away in `scale`. Silence where
/// nothing was sung.
pub fn harmony(samples: &[f32], rate: u32, scale: Scale, interval: Interval) -> Result<Vec<f32>> {
    if !check(samples, rate)? {
        return Ok(vec![0.0; samples.len()]);
    }
    let opts = by_hand();
    let notes = find_notes(samples, rate, Target::Chromatic, &opts, &[])?;
    if notes.is_empty() {
        return Ok(vec![0.0; samples.len()]);
    }
    let mut rng = Rng(HARMONY.seed ^ interval.steps() as u32);
    let edits: Vec<NoteEdit> = notes
        .iter()
        .map(|note| {
            let sung = note.sung.round() as i32;
            let to = diatonic_target(scale, sung, interval);
            // The lead's own deviation from the semitone is kept, so the
            // two stay in tune with each other.
            let cents = rng.signed() * HARMONY.note_cents;
            NoteEdit { start_secs: note.start_secs, pitch: Some(note.sung + (to - sung) as f32 + cents / 100.0), vibrato: Some(HARMONY_VIBRATO), ..Default::default() }
        })
        .collect();
    let (moved, _, _) = tune_notes(samples, rate, Target::Chromatic, &opts, &edits)?;
    Ok(perform(&moved, rate, &notes, &HARMONY, &mut rng))
}

/// A double of `samples` (mono): the same singing a little later, slowly
/// and slightly detuned, at a slowly varying level. Silence where nothing
/// was sung.
pub fn double(samples: &[f32], rate: u32) -> Result<Vec<f32>> {
    if !check(samples, rate)? {
        return Ok(vec![0.0; samples.len()]);
    }
    let notes = find_notes(samples, rate, Target::Chromatic, &by_hand(), &[])?;
    if notes.is_empty() {
        return Ok(vec![0.0; samples.len()]);
    }
    let mut rng = Rng(DOUBLE.seed);
    Ok(perform(samples, rate, &notes, &DOUBLE, &mut rng))
}

/// A small deterministic random source (xorshift).
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        let mut x = self.0.max(1);
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    /// Uniform in −1 ..= 1.
    fn signed(&mut self) -> f32 {
        self.next() as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// Uniform in `lo ..= hi`.
    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * (self.next() as f64 / u32::MAX as f64)
    }
}

/// A slow random curve: values at turning points `every` seconds apart,
/// joined by half cosines (so it, and its slope, never jump).
struct Wander {
    every: f64,
    points: Vec<f64>,
}

impl Wander {
    fn new(rng: &mut Rng, secs: f64, every: f64, size: f64) -> Self {
        let count = (secs / every).ceil() as usize + 2;
        Wander { every, points: (0..count).map(|_| rng.signed() as f64 * size).collect() }
    }

    fn at(&self, secs: f64) -> f64 {
        let x = (secs / self.every).max(0.0);
        let i = (x.floor() as usize).min(self.points.len() - 2);
        let f = (x - i as f64).min(1.0);
        let (a, b) = (self.points[i], self.points[i + 1]);
        a + (b - a) * (1.0 - (std::f64::consts::PI * f).cos()) / 2.0
    }
}

/// Stretches of singing (notes closer than `gap` joined), in seconds.
fn stretches(notes: &[Note], gap: f64) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::new();
    for note in notes {
        match out.last_mut() {
            Some(last) if note.start_secs - last.1 < gap => last.1 = last.1.max(note.end_secs),
            _ => out.push((note.start_secs, note.end_secs)),
        }
    }
    out
}

/// How open the voice is at each sample: 1 while singing, easing down to
/// [`UNVOICED_LEVEL`] around it.
fn openness(len: usize, rate: u32, notes: &[Note]) -> Vec<f32> {
    let mut open = vec![UNVOICED_LEVEL; len];
    let at = |secs: f64| (secs * rate as f64).round().clamp(0.0, len as f64) as usize;
    for (start, end) in stretches(notes, LEGATO_GAP) {
        let (from, to) = (start - NOTE_MARGIN, end + NOTE_MARGIN);
        for i in at(from - NOTE_RAMP)..at(to + NOTE_RAMP) {
            let secs = i as f64 / rate as f64;
            let outside = (from - secs).max(secs - to).max(0.0) / NOTE_RAMP;
            let shape = (0.5 * (1.0 + (std::f64::consts::PI * outside.min(1.0)).cos())) as f32;
            open[i] = open[i].max(UNVOICED_LEVEL + (1.0 - UNVOICED_LEVEL) * shape);
        }
    }
    open
}

/// The delay behind the lead at each moment (output time): one value per
/// phrase, moving to the next one only in the pause before it (where the
/// voice is held down), plus a slow wander.
struct Lag {
    /// (end of a phrase, start of the next, delay of the next).
    changes: Vec<(f64, f64, f64)>,
    first: f64,
    wander: Wander,
}

impl Lag {
    fn new(notes: &[Note], secs: f64, feel: &Feel, rng: &mut Rng) -> Self {
        let phrases = stretches(notes, PHRASE_GAP);
        let delays: Vec<f64> = phrases.iter().map(|_| rng.between(feel.delay.0, feel.delay.1)).collect();
        let changes = phrases.windows(2).zip(&delays[1..]).map(|(p, d)| (p[0].1, p[1].0, *d)).collect();
        Lag { changes, first: delays.first().copied().unwrap_or(feel.delay.0), wander: Wander::new(rng, secs, feel.drift_every, feel.drift) }
    }

    /// The delay at `secs`; `cursor` keeps the place between calls with
    /// rising `secs`.
    fn at(&self, secs: f64, cursor: &mut usize) -> f64 {
        while *cursor < self.changes.len() && secs >= self.changes[*cursor].1 {
            *cursor += 1;
        }
        let mut delay = if *cursor == 0 { self.first } else { self.changes[*cursor - 1].2 };
        if let Some(&(end, start, next)) = self.changes.get(*cursor) {
            // The output is behind its input, so the last of a phrase is
            // heard up to a delay later than it was sung: wait that long.
            let from = end + MAX_DELAY_SECS + 0.015;
            if secs > from {
                let f = ((secs - from) / (start - from).max(1e-3)).clamp(0.0, 1.0);
                delay += (next - delay) * (1.0 - (std::f64::consts::PI * f).cos()) / 2.0;
            }
        }
        delay + self.wander.at(secs)
    }
}

/// `voice` (sung as the lead was) held down outside its notes, given a
/// drifting level, and read through the phrase-by-phrase delay.
fn perform(voice: &[f32], rate: u32, notes: &[Note], feel: &Feel, rng: &mut Rng) -> Vec<f32> {
    let n = voice.len();
    let secs = n as f64 / rate as f64;
    let open = openness(n, rate, notes);
    let level = Wander::new(rng, secs, 1.3, feel.level_db as f64);
    let shaped: Vec<f32> = voice
        .iter()
        .zip(&open)
        .enumerate()
        .map(|(i, (s, o))| s * o * 10f32.powf(level.at(i as f64 / rate as f64) as f32 / 20.0))
        .collect();
    let lag = Lag::new(notes, secs, feel, rng);
    let sample = |k: isize| if k >= 0 && (k as usize) < n { shaped[k as usize] } else { 0.0 };
    let mut cursor = 0;
    (0..n)
        .map(|i| {
            let x = i as f64 - lag.at(i as f64 / rate as f64, &mut cursor) * rate as f64;
            // Catmull-Rom between the four nearest samples.
            let k = x.floor() as isize;
            let t = (x - k as f64) as f32;
            let (p0, p1, p2, p3) = (sample(k - 1), sample(k), sample(k + 1), sample(k + 2));
            p1 + 0.5 * t * (p2 - p0 + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3 + t * (3.0 * (p1 - p2) + p3 - p0)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_dsp::pitch::{midi_to_hz, track_pitch, HOP_SECS};
    use std::f32::consts::TAU;

    const RATE: u32 = 44_100;

    fn c(kind: ScaleKind) -> Scale {
        Scale { root: 0, kind }
    }

    #[test]
    fn every_degree_of_a_major_key_gets_its_own_third_and_fifth() {
        let key = c(ScaleKind::Major);
        // C D E F G A B, middle octave.
        let degrees = [60, 62, 64, 65, 67, 69, 71];
        let above: Vec<i32> = degrees.iter().map(|n| diatonic_target(key, *n, Interval::ThirdAbove) - n).collect();
        assert_eq!(above, [4, 3, 3, 4, 4, 3, 3], "C-E D-F E-G F-A G-B A-C B-D");
        let below: Vec<i32> = degrees.iter().map(|n| diatonic_target(key, *n, Interval::ThirdBelow) - n).collect();
        assert_eq!(below, [-3, -3, -4, -3, -3, -4, -4], "C-A D-B E-C F-D G-E A-F B-G");
        let fifth: Vec<i32> = degrees.iter().map(|n| diatonic_target(key, *n, Interval::FifthAbove) - n).collect();
        assert_eq!(fifth, [7, 7, 7, 7, 7, 7, 6], "B-F is the diminished fifth of the key");
        // The notes themselves, across the octave.
        assert_eq!(diatonic_target(key, 71, Interval::ThirdAbove), 74, "B4 to D5");
        assert_eq!(diatonic_target(key, 60, Interval::ThirdBelow), 57, "C4 to A3");
        assert_eq!(diatonic_target(key, 67, Interval::FifthAbove), 74, "G4 to D5");
        // Any octave, any root: E flat major is C major moved up three.
        let e_flat = Scale { root: 3, kind: ScaleKind::Major };
        for (i, n) in degrees.iter().enumerate() {
            for octave in [-24, -12, 0, 12] {
                for interval in Interval::ALL {
                    let expect = diatonic_target(key, *n, interval) - n;
                    assert_eq!(diatonic_target(e_flat, n + 3 + octave, interval) - (n + 3 + octave), expect, "degree {i} {interval:?}");
                }
            }
        }
    }

    #[test]
    fn every_degree_of_a_minor_key_gets_its_own_third_and_fifth() {
        let a_minor = Scale { root: 9, kind: ScaleKind::Minor };
        // A B C D E F G (natural minor).
        let degrees = [57, 59, 60, 62, 64, 65, 67];
        let above: Vec<i32> = degrees.iter().map(|n| diatonic_target(a_minor, *n, Interval::ThirdAbove) - n).collect();
        assert_eq!(above, [3, 3, 4, 3, 3, 4, 4], "A-C B-D C-E D-F E-G F-A G-B");
        let below: Vec<i32> = degrees.iter().map(|n| diatonic_target(a_minor, *n, Interval::ThirdBelow) - n).collect();
        assert_eq!(below, [-4, -4, -3, -3, -4, -3, -3], "A-F B-G C-A D-B E-C F-D G-E");
        let fifth: Vec<i32> = degrees.iter().map(|n| diatonic_target(a_minor, *n, Interval::FifthAbove) - n).collect();
        assert_eq!(fifth, [7, 6, 7, 7, 7, 7, 7], "B-F is the diminished fifth of the key");
        // C minor: C D Eb F G Ab Bb.
        let c_minor = c(ScaleKind::Minor);
        let degrees = [60, 62, 63, 65, 67, 68, 70];
        let above: Vec<i32> = degrees.iter().map(|n| diatonic_target(c_minor, *n, Interval::ThirdAbove) - n).collect();
        assert_eq!(above, [3, 3, 4, 3, 3, 4, 4], "C-Eb D-F Eb-G F-Ab G-Bb Ab-C Bb-D");
        let fifth: Vec<i32> = degrees.iter().map(|n| diatonic_target(c_minor, *n, Interval::FifthAbove) - n).collect();
        assert_eq!(fifth, [7, 6, 7, 7, 7, 7, 7], "D-Ab is the diminished fifth of C minor");
    }

    #[test]
    fn notes_outside_the_key_get_a_real_third_or_fifth_inside_it() {
        let key = c(ScaleKind::Major);
        let from = |n: i32| [Interval::ThirdAbove, Interval::ThirdBelow, Interval::FifthAbove].map(|i| diatonic_target(key, n, i) - n);
        // C sharp, F sharp, G sharp: the thirds of A, D and E major.
        assert_eq!(from(61), [3, -4, 8], "C# to E, A, A");
        assert_eq!(from(66), [3, -4, 8], "F# to A, D, D");
        assert_eq!(from(68), [3, -4, 8], "G# to B, E, E");
        // E flat and B flat, the blue third and seventh.
        assert_eq!(from(63), [4, -3, 9], "Eb to G, C, C");
        assert_eq!(from(70), [4, -3, 7], "Bb to D, G, F");
        // A minor has C major's notes, so the same harmonies: G sharp (the
        // leading note) sings in the E major chord.
        let a_minor = Scale { root: 9, kind: ScaleKind::Minor };
        assert_eq!(diatonic_target(a_minor, 68, Interval::ThirdAbove), 71, "G# to B");
        assert_eq!(diatonic_target(a_minor, 68, Interval::ThirdBelow), 64, "G# to E");
        assert_eq!(diatonic_target(a_minor, 68, Interval::FifthAbove), 76, "G# to E above");
        // In every key, major and minor, at any height: a note outside the
        // key gets a third of three or four semitones, a perfect fifth or a
        // sixth, never a second or a tritone, and always a note of the key.
        // Notes in the key keep their scale-step harmony.
        for root in 0..12u8 {
            for kind in [ScaleKind::Major, ScaleKind::Minor, ScaleKind::Pentatonic] {
                let scale = Scale { root, kind };
                let steps = diatonic_steps(kind);
                let in_key = |n: i32| steps.contains(&(n - root as i32).rem_euclid(12));
                for n in 36..96 {
                    for interval in Interval::ALL {
                        let to = diatonic_target(scale, n, interval);
                        assert!(in_key(to), "{scale:?} {n} {interval:?}: {to} is outside the key");
                        if in_key(n) {
                            continue;
                        }
                        let allowed: &[i32] = match interval {
                            Interval::ThirdAbove => &[3, 4],
                            Interval::ThirdBelow => &[-3, -4],
                            Interval::FifthAbove => &[7, 8, 9],
                        };
                        assert!(allowed.contains(&(to - n)), "{scale:?} {n} {interval:?}: {} semitones", to - n);
                    }
                }
            }
        }
        // Pentatonic keys harmonise in their major scale.
        let penta = c(ScaleKind::Pentatonic);
        assert_eq!(diatonic_target(penta, 62, Interval::ThirdAbove), 65);
        assert_eq!(diatonic_target(penta, 71, Interval::ThirdAbove), 74);
        for interval in Interval::ALL {
            assert_eq!(Interval::from_key(interval.key()), Some(interval));
        }
    }

    /// A voice-like tone (harmonics under one formant) sung at `midi_at(t)`.
    fn voice(secs: f32, midi_at: impl Fn(f32) -> f32) -> Vec<f32> {
        let n = (RATE as f32 * secs) as usize;
        let mut phase = 0.0f32;
        (0..n)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let f0 = midi_to_hz(midi_at(t));
                phase = (phase + TAU * f0 / RATE as f32) % TAU;
                let mut s = 0.0;
                for h in 1..=14 {
                    let gain = 1.0 / (1.0 + ((h as f32 * f0 - 900.0) / 220.0).powi(2)) + 0.03;
                    s += gain * (h as f32 * phase).sin();
                }
                let edge = (i.min(n - i) as f32 / (RATE as f32 * 0.03)).min(1.0);
                0.2 * edge * s
            })
            .collect()
    }

    /// C4, E4 and G4 with pauses: three notes of C major.
    fn arpeggio() -> Vec<f32> {
        let mut x = vec![0.0; RATE as usize / 5];
        for midi in [60.0, 64.0, 67.0] {
            x.extend(voice(0.7, |_| midi));
            x.extend(vec![0.0; RATE as usize * 3 / 10]);
        }
        x
    }

    /// Start of each note of [`arpeggio`], seconds.
    const NOTES_AT: [f32; 3] = [0.2, 1.2, 2.2];

    fn median_midi(x: &[f32]) -> f32 {
        let track = track_pitch(x, RATE, HOP_SECS).unwrap();
        let mut v: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
        assert!(v.len() > 20, "expected a pitched signal");
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    }

    fn part(x: &[f32], from: f32, to: f32) -> &[f32] {
        &x[(from * RATE as f32) as usize..(to * RATE as f32) as usize]
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Where a note begins in `x`: the first 1 ms block above a quarter of
    /// the note's level, searched from 0.15 s before `near`.
    fn onset(x: &[f32], near: f32) -> f64 {
        let block = RATE as usize / 1000;
        let from = ((near - 0.15) * RATE as f32) as usize;
        let level = rms(part(x, near + 0.2, near + 0.5));
        (from..from + RATE as usize / 2).step_by(block).find(|i| rms(&x[*i..*i + block]) > level / 4.0).unwrap() as f64 / RATE as f64
    }

    #[test]
    fn the_harmony_sings_the_scale_notes_a_third_or_a_fifth_away() {
        let x = arpeggio();
        let key = c(ScaleKind::Major);
        for (interval, expect) in [(Interval::ThirdAbove, [64.0, 67.0, 71.0]), (Interval::ThirdBelow, [57.0, 60.0, 64.0]), (Interval::FifthAbove, [67.0, 71.0, 74.0])] {
            let y = harmony(&x, RATE, key, interval).unwrap();
            assert_eq!(y.len(), x.len());
            for (at, want) in NOTES_AT.iter().zip(expect) {
                let got = median_midi(part(&y, at + 0.15, at + 0.6));
                // Each note may be off by up to 4 cents on purpose.
                assert!((got - want).abs() < 0.08, "{interval:?}: note at {at} s sung at {got:.3}, wanted {want}");
                let level = 20.0 * (rms(part(&y, at + 0.15, at + 0.6)) / rms(part(&x, at + 0.15, at + 0.6))).log10();
                // The level drifts by up to 1.5 dB on purpose, and a moved
                // note meets the formant with other harmonics; the mix sets
                // the voice's level from its measured loudness anyway.
                assert!(level.abs() < 4.0, "{interval:?}: level {level:.2} dB against the lead");
                // A little behind the lead, never ahead and never far.
                let lag = onset(&y, *at) - onset(&x, *at);
                assert!((0.004..0.04).contains(&lag), "{interval:?}: {lag:.4} s behind the lead");
            }
            // Silence stays silent, and the same input gives the same voice.
            assert!(part(&y, 0.0, 0.12).iter().all(|s| *s == 0.0));
            assert_eq!(harmony(&x, RATE, key, interval).unwrap(), y);
        }
        // In A flat major the third above E flat (the fifth of the key) is G.
        let e_flat = voice(1.0, |_| 63.0);
        let y = harmony(&e_flat, RATE, Scale { root: 8, kind: ScaleKind::Major }, Interval::ThirdAbove).unwrap();
        assert!((median_midi(part(&y, 0.2, 0.8)) - 67.0).abs() < 0.08, "{}", median_midi(part(&y, 0.2, 0.8)));
        // In A minor the leading note G sharp (outside the natural minor)
        // gets B, a minor third, not a second.
        let g_sharp = voice(1.0, |_| 68.0);
        let y = harmony(&g_sharp, RATE, Scale { root: 9, kind: ScaleKind::Minor }, Interval::ThirdAbove).unwrap();
        assert!((median_midi(part(&y, 0.2, 0.8)) - 71.0).abs() < 0.08, "{}", median_midi(part(&y, 0.2, 0.8)));
    }

    #[test]
    fn the_double_is_late_by_a_little_and_detuned_by_a_few_cents() {
        // A long held note: the detune has time to wander.
        let mut x = vec![0.0; RATE as usize / 5];
        x.extend(voice(6.0, |_| 62.0));
        x.extend(vec![0.0; RATE as usize / 5]);
        let y = double(&x, RATE).unwrap();
        assert_eq!(y.len(), x.len());
        let lag = onset(&y, 0.2) - onset(&x, 0.2);
        assert!((0.01..0.04).contains(&lag), "{lag:.4} s behind the lead");
        // Pitch over the note, a quarter second at a time, in cents from D4.
        let cents: Vec<f32> = (0..20).map(|i| 0.5 + i as f32 * 0.28).map(|t| (median_midi(part(&y, t, t + 0.25)) - 62.0) * 100.0).collect();
        let lead: Vec<f32> = (0..20).map(|i| 0.5 + i as f32 * 0.28).map(|t| (median_midi(part(&x, t, t + 0.25)) - 62.0) * 100.0).collect();
        let worst = cents.iter().zip(&lead).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 12.0, "detuned by up to {worst:.1} cents: {cents:?}");
        assert!(worst > 1.5, "not detuned at all: {cents:?}");
        let level = 20.0 * (rms(part(&y, 1.0, 5.0)) / rms(part(&x, 1.0, 5.0))).log10();
        assert!(level.abs() < 1.6, "level {level:.2} dB against the lead");
        assert_eq!(double(&x, RATE).unwrap(), y);
    }

    #[test]
    fn breaths_are_left_to_the_lead_and_silence_gives_silence() {
        let mut seed = 7u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            0.05 * (seed as f32 / u32::MAX as f32 - 0.5)
        };
        let mut x: Vec<f32> = (0..RATE as usize / 2).map(|_| noise()).collect();
        x.extend(voice(1.0, |_| 64.0));
        let y = double(&x, RATE).unwrap();
        // The breath before the note, well clear of it, is 20 dB down.
        let down = 20.0 * (rms(part(&y, 0.1, 0.35)) / rms(part(&x, 0.1, 0.35))).log10();
        assert!((down + 20.0).abs() < 1.5, "breath at {down:.1} dB");
        // Nothing sung: nothing to back.
        let quiet = vec![0.0; RATE as usize];
        assert!(double(&quiet, RATE).unwrap().iter().all(|s| *s == 0.0));
        assert!(harmony(&quiet, RATE, c(ScaleKind::Major), Interval::ThirdAbove).unwrap().iter().all(|s| *s == 0.0));
        assert_eq!(harmony(&[0.1; 100], RATE, c(ScaleKind::Major), Interval::ThirdAbove).unwrap().len(), 100);
        assert!(double(&x, 4_000).is_err());
    }
}
