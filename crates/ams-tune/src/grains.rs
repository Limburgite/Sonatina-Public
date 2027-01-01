//! What the resynthesis needs to know about the sound itself: where each
//! glottal cycle is, whether the voice goes on past the note the pitch
//! tracker found, and how to read and lay down grains without losing the
//! air of the voice.

use ams_dsp::pitch::{hz_to_midi, midi_to_hz};
use std::sync::OnceLock;

/// The sum of `a` times `b`, eight at a time.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (a, b) = (a[..n].chunks_exact(8), b[..n].chunks_exact(8));
    let rest: f32 = a.remainder().iter().zip(b.remainder()).map(|(a, b)| a * b).sum();
    let mut sums = [0.0f32; 8];
    for (a, b) in a.zip(b) {
        for i in 0..8 {
            sums[i] += a[i] * b[i];
        }
    }
    sums.iter().sum::<f32>() + rest
}

/// How much a high peak counts against likeness when a mark is placed: it
/// only settles which of two equally like places is taken.
const PEAK_SHARE: f32 = 0.1;

/// A mark stays on a peak at least this high next to the highest: grains
/// fade out away from their mark, and around a lesser peak the loud part of
/// the cycle would fade with them.
const PEAK_FLOOR: f32 = 0.8;

/// The next cycle's mark, in `from..to`: where the sound is most like that
/// around the mark before, on one of the high peaks there.
///
/// The highest peak alone is not enough: a voice often has two peaks of
/// nearly the same height in each cycle, and where they take turns the
/// marks jump between them. Every jump is laid down as a wrong period,
/// heard as roughness.
pub(crate) fn next_mark(samples: &[f32], last: usize, from: usize, to: usize, period: usize) -> usize {
    let n = samples.len();
    let half = (period / 2).min(last);
    let (from, to) = (from.max(half).min(n - 1), to.min(n));
    let before = &samples[last - half..(last + half).min(n)];
    let own = dot(before, before);
    let top = samples[from..to.max(from + 1)].iter().fold(1e-9f32, |top, s| top.max(*s));
    let likeness = |at: usize| {
        let here = &samples[at - half..(at - half + before.len()).min(n)];
        dot(before, here) / (own * dot(here, here)).sqrt().max(1e-12) + PEAK_SHARE * samples[at] / top
    };
    // Every third place: the peak next to the best is found below.
    let highest = (from..to).max_by(|a, b| samples[*a].total_cmp(&samples[*b])).unwrap_or(from);
    let mut mark = (from..to).step_by(3).filter(|at| samples[*at] >= PEAK_FLOOR * top).chain([highest]).map(|at| (at, likeness(at))).max_by(|a, b| a.1.total_cmp(&b.1)).map_or(from, |m| m.0);
    // The place between samples is measured on a peak.
    for _ in 0..(period / 16).max(1) {
        if mark + 1 < n && samples[mark + 1] > samples[mark] {
            mark += 1;
        } else if mark > 0 && samples[mark - 1] > samples[mark] {
            mark -= 1;
        } else {
            break;
        }
    }
    mark
}

/// Furthest a note's correction is held past its found end (frames)...
const HELD_FRAMES: usize = 12;
/// ...while each cycle is this much like the next...
const HELD_LIKENESS: f32 = 0.85;
/// ...within this many semitones of where the pitch just was.
const HELD_SEMITONES: f32 = 1.0;

/// Frames next to a note where the voice still has its pitch although the
/// tracker let go of it (the last of a decay, the first of an attack): each
/// frame, its pitch, and the frame of the note it belongs to. Left alone
/// they fall back to the pitch as sung while the note is moved, heard as a
/// blip at its edge. `blocked` frames (consonants, breaths) end the search.
pub(crate) fn held(samples: &[f32], rate: u32, midi: &[f32], time: impl Fn(usize) -> f64, blocked: impl Fn(f64) -> bool) -> Vec<(usize, f32, usize)> {
    let mut found: Vec<(usize, f32, usize)> = Vec::new();
    // Where in `found` each frame is.
    let mut place = vec![usize::MAX; midi.len()];
    for note in (0..midi.len()).filter(|k| midi[*k] > 0.0) {
        for back in [false, true] {
            let mut pitch = midi[note];
            for step in 1..=HELD_FRAMES {
                let frame = if back { note.checked_sub(step) } else { Some(note + step) };
                let Some(frame) = frame.filter(|k| *k < midi.len() && midi[*k] <= 0.0 && !blocked(time(*k))) else { break };
                let Some(heard) = pitch_near(samples, rate, (time(frame) * rate as f64) as usize, pitch) else { break };
                pitch = heard;
                // Between two notes, the nearer one's.
                match found.get_mut(place[frame]) {
                    Some(f) if f.0.abs_diff(f.2) <= step => {}
                    Some(f) => *f = (frame, pitch, note),
                    None => {
                        place[frame] = found.len();
                        found.push((frame, pitch, note));
                    }
                }
            }
        }
    }
    found
}

/// The pitch at sample `centre` when the voice repeats itself there at
/// nearly `midi`.
fn pitch_near(samples: &[f32], rate: u32, centre: usize, midi: f32) -> Option<f32> {
    let lag = |m: f32| (rate as f32 / midi_to_hz(m)) as usize;
    let (mut best, mut period) = (0.0f32, 0usize);
    for lag in lag(midi + HELD_SEMITONES).max(2)..=lag(midi - HELD_SEMITONES) + 1 {
        let Some(from) = centre.checked_sub(lag) else { break };
        let Some(span) = samples.get(from..from + 2 * lag) else { break };
        let (a, b) = span.split_at(lag);
        let alike = dot(a, b) / (dot(a, a) * dot(b, b)).sqrt().max(1e-12);
        if alike > best {
            (best, period) = (alike, lag);
        }
    }
    (best >= HELD_LIKENESS).then(|| hz_to_midi(rate as f32 / period as f32))
}

const TAPS: usize = 16;
const PHASES: usize = 256;

/// Windowed sinc filters for reading between samples.
fn filters() -> &'static [[f32; TAPS]] {
    static FILTERS: OnceLock<Vec<[f32; TAPS]>> = OnceLock::new();
    FILTERS.get_or_init(|| {
        use std::f64::consts::PI;
        (0..=PHASES)
            .map(|p| {
                let mut row = [0.0f64; TAPS];
                for (k, r) in row.iter_mut().enumerate() {
                    let x = k as f64 - (TAPS / 2 - 1) as f64 - p as f64 / PHASES as f64;
                    let sinc = if x.abs() < 1e-9 { 1.0 } else { (PI * x).sin() / (PI * x) };
                    *r = sinc * (PI * x / TAPS as f64).cos().powi(2);
                }
                let sum: f64 = row.iter().sum();
                row.map(|r| (r / sum) as f32)
            })
            .collect()
    })
}

/// `samples` at `at + part` (`part` from 0 to 1), up to the highest
/// frequencies: a curve through four samples dulls everything above about
/// 8 kHz.
pub(crate) fn read(samples: &[f32], at: usize, part: f32) -> f32 {
    let row = &filters()[(part * PHASES as f32).round() as usize];
    match (at + 1).checked_sub(TAPS / 2).and_then(|from| samples.get(from..from + TAPS)) {
        Some(near) => dot(near, row),
        None => (0..TAPS).map(|k| row[k] * samples[(at + k + 1).saturating_sub(TAPS / 2).min(samples.len() - 1)]).sum(),
    }
}

/// Above this the voice is mostly breath, different in every cycle.
const AIR_HZ: f64 = 5000.0;

/// What `range` of `samples` has above [`AIR_HZ`], in step with it.
pub(crate) fn air(samples: &[f32], range: std::ops::Range<usize>, rate: u32) -> Vec<f32> {
    use std::f64::consts::PI;
    const HALF: usize = 32;
    let cut = AIR_HZ / rate as f64;
    if cut >= 0.45 {
        return vec![0.0; range.len()];
    }
    let mut low: Vec<f64> = (0..=2 * HALF)
        .map(|k| {
            let x = k as f64 - HALF as f64;
            let sinc = if x == 0.0 { 2.0 * cut } else { (2.0 * PI * cut * x).sin() / (PI * x) };
            sinc * (0.5 + 0.5 * (PI * x / (HALF + 1) as f64).cos())
        })
        .collect();
    let sum: f64 = low.iter().sum();
    low.iter_mut().for_each(|h| *h /= sum);
    let low: Vec<f32> = low.into_iter().map(|h| h as f32).collect();
    range
        .map(|i| {
            let below: f32 = match i.checked_sub(HALF).and_then(|from| samples.get(from..from + low.len())) {
                Some(near) => dot(near, &low),
                None => low.iter().enumerate().filter_map(|(k, h)| (i + k).checked_sub(HALF).and_then(|j| samples.get(j)).map(|s| s * h)).sum(),
            };
            samples[i] - below
        })
        .collect()
}

/// How alike `air` is around `a` and around `b` over the `span` samples
/// before each: 1 the same, 0 (or less, taken as 0) nothing in common.
pub(crate) fn alike(air: &[f32], a: isize, b: isize, span: usize) -> f32 {
    let before = |x: isize| usize::try_from(x - span as isize).ok().and_then(|from| air.get(from..=from + span));
    match (before(a), before(b)) {
        (Some(a), Some(b)) => (dot(a, b) / (dot(a, a) * dot(b, b)).sqrt().max(1e-12)).clamp(0.0, 1.0),
        _ => 1.0,
    }
}
