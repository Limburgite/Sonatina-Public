//! Changing the key of finished music (the karaoke key change).
//!
//! A phase vocoder stretches the audio in time without changing its pitch,
//! and a resampler then brings it back to its original length, which moves
//! the pitch. Length and timing stay the same.
//!
//! Details that matter for how it sounds:
//! * phases are locked around spectral peaks (Laroche and Dolson's identity
//!   locking), which avoids most of the hollow, "phasey" vocoder sound;
//! * the shared vocoder tracks each channel's phase advance before combining
//!   them, preserving stereo width and pitch even in anti-phase.
//!
//! What it does not do: it has no transient detection, so drum hits get
//! slightly softer the further the key moves, and unlike vocal correction
//! it moves formants along with the pitch. A few semitones either way is
//! what it is meant for.

use ams_core::{Error, Result};
#[cfg(test)]
use std::f32::consts::TAU;

/// The furthest the key may move, in semitones.
pub const MAX_SHIFT_SEMITONES: f32 = 12.0;

/// Move interleaved audio up (+) or down (-) by `semitones`, keeping its
/// length. Zero returns the input unchanged.
pub fn pitch_shift(samples: &[f32], channels: usize, rate: u32, semitones: f32) -> Result<Vec<f32>> {
    if channels == 0 || rate == 0 || samples.len() % channels != 0 {
        return Err(Error::Invalid("pitch shift needs frame-aligned audio".into()));
    }
    if !(semitones.abs() <= MAX_SHIFT_SEMITONES) {
        return Err(Error::Invalid(format!("the key can move at most {MAX_SHIFT_SEMITONES} semitones")));
    }
    if semitones == 0.0 || samples.is_empty() {
        return Ok(samples.to_vec());
    }
    Ok(crate::stretch::change_tempo_and_key_while(samples, channels, rate, 1.0, semitones, &|| true)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pitch::track_pitch;

    fn tone(hz: f32, rate: u32, secs: f32) -> Vec<f32> {
        // A fundamental with two harmonics, like a simple instrument.
        (0..(rate as f32 * secs) as usize)
            .map(|i| {
                let t = i as f32 / rate as f32;
                0.4 * (TAU * hz * t).sin() + 0.2 * (TAU * 2.0 * hz * t).sin() + 0.1 * (TAU * 3.0 * hz * t).sin()
            })
            .collect()
    }

    fn median_midi(samples: &[f32], rate: u32) -> f32 {
        let track = track_pitch(samples, rate, 0.01).unwrap();
        let mut voiced: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
        assert!(voiced.len() > 50, "the shifted tone should still be pitched");
        voiced.sort_by(f32::total_cmp);
        voiced[voiced.len() / 2]
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn moves_the_pitch_by_the_requested_semitones_and_keeps_length_and_level() {
        let rate = 44_100;
        let input = tone(220.0, rate, 2.0);
        let before = median_midi(&input, rate);
        for semitones in [-5.0f32, -2.0, 1.0, 3.0, 7.0] {
            let shifted = pitch_shift(&input, 1, rate, semitones).unwrap();
            assert_eq!(shifted.len(), input.len());
            let moved = median_midi(&shifted, rate) - before;
            assert!((moved - semitones).abs() < 0.05, "asked for {semitones}, measured {moved}");
            // The middle of the signal keeps its level (edges fade in and out).
            let (a, b) = (input.len() / 4, input.len() * 3 / 4);
            let change_db = 20.0 * (rms(&shifted[a..b]) / rms(&input[a..b])).log10();
            assert!(change_db.abs() < 1.0, "{semitones} semitones changed the level by {change_db} dB");
        }
    }

    #[test]
    fn keeps_events_where_they_were_in_time() {
        // Two bursts of tone with silence between: after shifting, the
        // silence must still be silent and the bursts still loud.
        let rate = 48_000;
        let mut input = tone(330.0, rate, 0.5);
        input.extend(std::iter::repeat(0.0).take(rate as usize / 2));
        input.extend(tone(330.0, rate, 0.5));
        let shifted = pitch_shift(&input, 1, rate, 4.0).unwrap();
        let r = rate as usize;
        let burst_one = rms(&shifted[r / 8..r * 3 / 8]);
        let gap = rms(&shifted[r * 5 / 8..r * 7 / 8]);
        let burst_two = rms(&shifted[r + r / 8..r + r * 3 / 8]);
        assert!(burst_one > 0.2 && burst_two > 0.2, "bursts {burst_one} {burst_two}");
        assert!(gap < burst_one * 0.02, "the gap should stay silent, got {gap}");
    }

    #[test]
    fn stereo_balance_is_preserved() {
        // A tone only on the left stays only on the left.
        let rate = 44_100;
        let mono = tone(262.0, rate, 1.0);
        let stereo: Vec<f32> = mono.iter().flat_map(|s| [*s, 0.0]).collect();
        let shifted = pitch_shift(&stereo, 2, rate, -3.0).unwrap();
        let left: Vec<f32> = shifted.chunks_exact(2).map(|f| f[0]).collect();
        let right: Vec<f32> = shifted.chunks_exact(2).map(|f| f[1]).collect();
        assert!(rms(&left) > 0.2);
        assert!(rms(&right) < 1e-4, "right channel leaked {}", rms(&right));
    }

    #[test]
    fn zero_is_a_copy_and_out_of_range_is_refused() {
        let input = tone(200.0, 44_100, 0.2);
        assert_eq!(pitch_shift(&input, 1, 44_100, 0.0).unwrap(), input);
        assert!(pitch_shift(&input, 1, 44_100, 30.0).is_err());
        assert!(pitch_shift(&input, 2, 44_100, 1.0).is_ok());
        assert!(pitch_shift(&input[..input.len() - 1], 2, 44_100, 1.0).is_err());
    }
}
