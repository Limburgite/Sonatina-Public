//! The unvoiced parts of a voice: s, sh, ch, t, f and breaths. They have
//! no steady pitch, so pitch and formant correction can only damage them
//! (noise cut into grains a pitch period apart turns buzzy and smeared),
//! and the correction leaves them as they were.
//!
//! A part counts as unvoiced when it is loud enough to matter and sounds
//! like noise: many zero crossings or most of its energy high up, with no
//! pitch found or, where the pitch tracker (which listens only below
//! 2.5 kHz) still heard one, little repetition at that period across the
//! whole band, as in a voiced "z" or a breathy onset.

use ams_dsp::pitch::{midi_to_hz, PitchTrack};

/// Each side of a frame's centre that is measured.
const WINDOW_SECS: f64 = 0.01;
/// Zero crossings per second above which a frame sounds like noise...
const NOISY_CROSSINGS: f32 = 2000.0;
/// ... or this "mean frequency" (from how fast the signal changes
/// against its level: the square root of the second spectral moment).
const NOISY_HZ: f32 = 2500.0;
/// With a pitch present, require clearly dominant noise before switching
/// back to the dry take. Keep a fricative dry until periodic energy
/// recovers. The gap prevents a noisy sustained vowel toggling every few
/// frames as its harmonics fluctuate around a single threshold.
const NOISE_ENTER: f32 = 0.33;
const NOISE_LEAVE: f32 = 0.50;
/// Quieter than this under the loudest part: silence, not a consonant.
const FLOOR_DB: f32 = -45.0;
/// Shortest span kept, and the longest gap closed between two.
const MIN_SPAN_SECS: f64 = 0.02;
const BRIDGE_SECS: f64 = 0.01;
/// Between corrected and untouched sound: a crossfade this long, centred
/// on each edge of a span.
pub const FADE_SECS: f64 = 0.006;

/// Unvoiced spans: start and end, in seconds from the first sample.
pub type Spans = Vec<(f64, f64)>;

/// What one frame sounds like.
#[derive(Clone, Copy, Debug)]
struct Frame {
    level: f32,
    crossings: f32,
    mean_hz: f32,
    /// Correlation with itself one pitch period later; 0 without a pitch.
    repeats: f32,
}

fn measure(samples: &[f32], rate: u32, centre: usize, half: usize, midi: f32) -> Frame {
    let n = samples.len();
    let (a, b) = (centre.saturating_sub(half), (centre + half).min(n));
    if b < a + 4 {
        return Frame { level: 0.0, crossings: 0.0, mean_hz: 0.0, repeats: 0.0 };
    }
    let x = &samples[a..b];
    let mean = x.iter().sum::<f32>() / x.len() as f32;
    let (mut energy, mut change, mut crossings) = (0.0f64, 0.0f64, 0usize);
    for i in 0..x.len() {
        let v = (x[i] - mean) as f64;
        energy += v * v;
        if i > 0 {
            let u = (x[i - 1] - mean) as f64;
            change += (v - u) * (v - u);
            if (v >= 0.0) != (u >= 0.0) {
                crossings += 1;
            }
        }
    }
    let level = (energy / x.len() as f64).sqrt() as f32;
    let secs = x.len() as f32 / rate as f32;
    let mean_hz = if energy > 0.0 { (rate as f32 / std::f32::consts::PI) * ((change / energy).sqrt() as f32 / 2.0).min(1.0).asin() } else { 0.0 };
    let repeats = if midi > 0.0 {
        let period = (rate as f32 / midi_to_hz(midi)).round() as usize;
        (period.saturating_sub(1)..=period + 1)
            .filter(|lag| *lag > 0 && a + lag < n)
            .map(|lag| {
                let end = b.min(n - lag);
                let (mut xy, mut xx, mut yy) = (0.0f64, 0.0f64, 0.0f64);
                for i in a..end {
                    let (p, q) = ((samples[i] - mean) as f64, (samples[i + lag] - mean) as f64);
                    xy += p * q;
                    xx += p * p;
                    yy += q * q;
                }
                if xx > 0.0 && yy > 0.0 { (xy / (xx * yy).sqrt()) as f32 } else { 0.0 }
            })
            .fold(0.0, f32::max)
    } else {
        0.0
    };
    Frame { level, crossings: crossings as f32 / secs, mean_hz, repeats }
}

/// The unvoiced spans of a mono recording (seconds from its first sample),
/// judged frame by frame on the grid of `track` (its pitch, cleaned as the
/// correction uses it).
pub fn spans(samples: &[f32], rate: u32, track: &PitchTrack) -> Vec<(f64, f64)> {
    if samples.is_empty() || track.is_empty() {
        return Vec::new();
    }
    let half = ((rate as f64 * WINDOW_SECS).round() as usize).max(2);
    let frames: Vec<Frame> = (0..track.len())
        .map(|k| {
            let centre = (track.time(k) * rate as f64).round().max(0.0) as usize;
            measure(samples, rate, centre, half, track.midi[k])
        })
        .collect();
    let loudest = frames.iter().map(|f| f.level).fold(0.0f32, f32::max);
    let floor = (loudest * 10f32.powf(FLOOR_DB / 20.0)).max(10f32.powf(-65.0 / 20.0));
    let mut protecting = false;
    let unvoiced: Vec<bool> = frames
        .iter()
        .zip(&track.midi)
        .map(|(f, m)| {
            let threshold = if protecting { NOISE_LEAVE } else { NOISE_ENTER };
            protecting = f.level >= floor && (f.crossings >= NOISY_CROSSINGS || f.mean_hz >= NOISY_HZ)
                && (*m <= 0.0 || f.repeats < threshold);
            protecting
        })
        .collect();
    let hop = track.hop_secs;
    let end = samples.len() as f64 / rate as f64;
    let mut found: Vec<(f64, f64)> = Vec::new();
    let mut k = 0;
    while k < unvoiced.len() {
        if !unvoiced[k] {
            k += 1;
            continue;
        }
        let first = k;
        while k < unvoiced.len() && unvoiced[k] {
            k += 1;
        }
        let span = ((track.time(first) - hop / 2.0).max(0.0), (track.time(k - 1) + hop / 2.0).min(end));
        match found.last_mut() {
            Some(last) if span.0 - last.1 <= BRIDGE_SECS + 1e-9 => last.1 = span.1,
            _ => found.push(span),
        }
    }
    found.retain(|(a, b)| b - a >= MIN_SPAN_SECS - 1e-9);
    found
}

/// Per sample, how much of the original sound is kept: 1 inside the spans,
/// 0 away from them, with raised-cosine crossfades [`FADE_SECS`] long
/// centred on the edges.
pub fn mask(spans: &[(f64, f64)], rate: u32, len: usize) -> Vec<f32> {
    let mut mask = vec![0.0f32; len];
    for (from, to, keep) in reach(spans, rate, len) {
        for (i, m) in mask.iter_mut().enumerate().take(to).skip(from) {
            *m = m.max(keep(i));
        }
    }
    mask
}

/// Puts the original sound back over the spans, crossfaded as [`mask`]
/// says, touching only the samples near them (a long take needs no mask
/// as long as itself).
pub fn restore(out: &mut [f32], original: &[f32], spans: &[(f64, f64)], rate: u32) {
    restore_part(out, 0, original, spans, rate, 0..original.len(), |_, _| Some(0));
}

/// [`restore`] in the part of a take sung in `part` (samples of
/// `original`), where `out` begins at sample `start` of what is heard and
/// the timing may be changed: `offset(from, to)` is how many samples the
/// original samples `from..to` are moved, when they are only moved (`None`
/// where they are stretched: such a span is left to the resynthesis).
pub(crate) fn restore_part(out: &mut [f32], start: usize, original: &[f32], spans: &[(f64, f64)], rate: u32, part: std::ops::Range<usize>, offset: impl Fn(usize, usize) -> Option<isize>) {
    for (from, to, keep) in reach(spans, rate, original.len()) {
        let (from, to) = (from.max(part.start), to.min(part.end));
        if from >= to {
            continue;
        }
        let Some(moved) = offset(from, to) else { continue };
        for (i, sample) in original.iter().enumerate().take(to).skip(from) {
            let j = i as isize + moved - start as isize;
            if j < 0 || j as usize >= out.len() {
                continue;
            }
            let keep = keep(i);
            let j = j as usize;
            out[j] = out[j] * (1.0 - keep) + sample * keep;
        }
    }
}

/// For each span, the samples it reaches (fades included) and how much of
/// the original each of them keeps. Spans are further apart than two fades
/// (see [`BRIDGE_SECS`]), so they never overlap.
fn reach(spans: &[(f64, f64)], rate: u32, len: usize) -> impl Iterator<Item = (usize, usize, impl Fn(usize) -> f32)> + '_ {
    let fade = FADE_SECS * rate as f64;
    spans.iter().map(move |(start, end)| {
        let (a, b) = (start * rate as f64 - fade / 2.0, end * rate as f64 + fade / 2.0);
        let from = (a.floor().max(0.0) as usize).min(len);
        let to = (b.ceil().max(0.0) as usize).min(len);
        (from, to, move |i: usize| {
            let x = i as f64;
            crate::shape::glide_curve(((x - a) / fade) as f32).min(crate::shape::glide_curve(((b - x) / fade) as f32))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_dsp::pitch::{track_pitch, HOP_SECS};
    use std::f32::consts::TAU;

    const RATE: u32 = 44_100;

    fn tone(secs: f32, midi: f32, level: f32) -> Vec<f32> {
        let f0 = midi_to_hz(midi);
        let n = (RATE as f32 * secs) as usize;
        (0..n)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let s: f32 = (1..=10).map(|h| (TAU * h as f32 * f0 * t).sin() / (1.0 + ((h as f32 * f0 - 700.0) / 300.0).powi(2))).sum();
                let edge = (i.min(n - i) as f32 / (RATE as f32 * 0.01)).min(1.0);
                level * edge * s
            })
            .collect()
    }

    /// Noise, brightened (each sample minus the one before): like an "s".
    fn hiss(secs: f32, level: f32, seed: &mut u32) -> Vec<f32> {
        let mut last = 0.0f32;
        (0..(RATE as f32 * secs) as usize)
            .map(|_| {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                let white = *seed as f32 / u32::MAX as f32 - 0.5;
                let bright = white - last;
                last = white;
                level * bright
            })
            .collect()
    }

    fn find(x: &[f32]) -> Vec<(f64, f64)> {
        let track = track_pitch(x, RATE, HOP_SECS).unwrap().cleaned(0.06);
        spans(x, RATE, &track)
    }

    #[test]
    fn a_tone_has_no_unvoiced_part() {
        let mut x = tone(0.8, 57.0, 0.2);
        x.extend(vec![0.0; RATE as usize / 4]);
        x.extend(tone(0.8, 76.0, 0.2));
        assert!(find(&x).is_empty(), "{:?}", find(&x));
    }

    #[test]
    fn hiss_between_two_tones_is_found_where_it_is() {
        let mut seed = 7u32;
        let mut x = tone(0.5, 60.0, 0.2);
        x.extend(hiss(0.15, 0.25, &mut seed));
        x.extend(tone(0.5, 62.0, 0.2));
        let found = find(&x);
        assert_eq!(found.len(), 1, "{found:?}");
        let (a, b) = found[0];
        assert!((a - 0.5).abs() < 0.025 && (b - 0.65).abs() < 0.025, "{found:?}");
        // Quiet noise (room tone) is silence, not a consonant.
        let mut quiet = tone(0.5, 60.0, 0.2);
        quiet.extend(hiss(0.3, 0.001, &mut seed));
        quiet.extend(tone(0.5, 60.0, 0.2));
        assert!(find(&quiet).is_empty(), "{:?}", find(&quiet));
    }

    #[test]
    fn noise_the_pitch_tracker_calls_voiced_is_found_too() {
        // A tone with louder hiss on top (a voiced fricative, a breathy
        // onset): below 2.5 kHz it is the tone, so the tracker hears a pitch.
        let mut seed = 3u32;
        let mut x = tone(0.5, 60.0, 0.2);
        let noisy: Vec<f32> = tone(0.3, 60.0, 0.2).iter().zip(hiss(0.3, 0.9, &mut seed)).map(|(t, h)| t + h).collect();
        x.extend(noisy);
        x.extend(tone(0.5, 60.0, 0.2));
        let track = track_pitch(&x, RATE, HOP_SECS).unwrap().cleaned(0.06);
        let voiced = (0..track.len()).filter(|k| (0.55..0.75).contains(&track.time(*k)) && track.midi[*k] > 0.0).count();
        assert!(voiced > 15, "the tracker hears a pitch in it ({voiced} frames)");
        let found = spans(&x, RATE, &track);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!((found[0].0 - 0.5).abs() < 0.03 && (found[0].1 - 0.8).abs() < 0.03, "{found:?}");
    }

    #[test]
    fn sustained_noisy_vowel_does_not_toggle_between_dry_and_tuned() {
        let duration = 1.8;
        let mut x = tone(duration, 60., 0.2);
        // A steady pitch with fluctuating high-band mic noise around
        // the voiced/fricative threshold, not a series of consonants.
        for (i, (v, h)) in x.iter_mut().zip(hiss(duration, 0.5, &mut 3)).enumerate() {
            *v += h * (1. + 0.09 * (TAU * 8. * i as f32 / RATE as f32).sin());
        }
        let track = track_pitch(&x, RATE, HOP_SECS).unwrap().cleaned(0.06);
        assert!(track.voiced_frames() * 10 > track.len() * 9);
        let parts: Vec<_> = spans(&x, RATE, &track).into_iter()
            .filter(|(a,b)| *b > 0.08 && *a < 1.72).collect();
        assert!(parts.is_empty(), "{} dry interruptions: {parts:?}", parts.len());
    }

    #[test]
    fn the_mask_fades_in_and_out_around_each_span() {
        let mask = mask(&[(0.1, 0.2)], 1000, 300);
        assert_eq!(mask[50], 0.0);
        assert_eq!(mask[150], 1.0);
        assert!((mask[100] - 0.5).abs() < 0.1 && (mask[200] - 0.5).abs() < 0.1, "{} {}", mask[100], mask[200]);
        assert!(mask[90..=110].windows(2).all(|w| w[1] >= w[0]));
        assert_eq!((mask[96], mask[204]), (0.0, 0.0));
    }
}
