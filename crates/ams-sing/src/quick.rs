//! What a change to the corrected voice does to a finished song, worked out
//! from the changed stretches alone, so that it can be heard long before the
//! song has been made again: the voice through its effects before and after
//! the change. The difference, at the level the voice has in the song, is
//! what there is to add to it.
//!
//! This is for listening only. The levels set from the whole take (how loud
//! it is into the effects, in the mix, and the mix as a whole) are the ones
//! of the song at hand, and backing voices made from the lead stay as they
//! were until the song itself is made again.

use crate::session::{ChainSettings, StoredTake};
use std::ops::Range;

/// Sound worked on before a change, for the dynamics to settle, and after
/// it, for them to come back to where they were.
const LEAD_SECS: f64 = 1.5;
const SETTLE_SECS: f64 = 1.2;
/// The voice is compared in blocks of this many samples.
const BLOCK: usize = 2048;

/// The voice through its effects around one change: stereo, at the voice's
/// rate, both as long. The first and the last frames are (all but) the same
/// in both.
pub struct Change {
    /// Frame of the voice where it begins.
    pub from: usize,
    /// The frames of the voice that are different, and what lies between.
    pub touched: Range<usize>,
    pub before: Vec<f32>,
    pub after: Vec<f32>,
}

/// Where `a` and `b` differ, and the sound to work on around it. Changes
/// near each other are one.
fn stretches(a: &[f32], b: &[f32], rate: u32) -> Vec<(Range<usize>, Range<usize>)> {
    let (lead, settle) = ((LEAD_SECS * rate as f64) as usize, (SETTLE_SECS * rate as f64) as usize);
    let mut found: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for (i, (x, y)) in a.chunks(BLOCK).zip(b.chunks(BLOCK)).enumerate() {
        if x == y {
            continue;
        }
        let (start, end) = (i * BLOCK, i * BLOCK + x.len());
        let (from, to) = (start.saturating_sub(lead), (end + settle).min(a.len()));
        match found.last_mut() {
            Some((touched, part)) if from <= part.end => (touched.end, part.end) = (end, to),
            _ => found.push((start..end, from..to)),
        }
    }
    found
}

/// The changes between two versions of the voice of `take` (mono, at
/// `rate`), through `chain` as [`crate::session::voice_through_chain`] makes
/// it, with the level into the effects it found (`input_gain_db`). Each
/// begins a whole number of `step` frames after `origin`. `None` when there
/// is more than `most_secs` of it to work on: then making the song is as
/// quick, or when `stop` says so.
#[allow(clippy::too_many_arguments)]
pub fn changes(before: &[f32], after: &[f32], rate: u32, take: &StoredTake, chain: &ChainSettings, pan: f32, input_gain_db: f32, (origin, step): (usize, usize), most_secs: f64, stop: impl Fn() -> bool + Sync) -> Option<Vec<Change>> {
    if before.len() != after.len() {
        return None;
    }
    let parts = stretches(before, after, rate);
    if parts.iter().map(|(_, part)| part.len()).sum::<usize>() as f64 > most_secs * rate as f64 {
        return None;
    }
    let singing = take.pitch_from_its_start();
    let mut made = Vec::new();
    for (touched, part) in parts {
        if stop() {
            return None;
        }
        let through = |voice: &[f32]| ams_dsp::fx::process_part(voice, part.clone(), rate, chain, pan, Some(&singing), input_gain_db);
        let (mut a, mut b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| through(before));
            let b = through(after);
            (a.join().unwrap_or_else(|e| std::panic::resume_unwind(e)), b)
        });
        let longest = a.len().max(b.len());
        a.resize(longest, 0.0);
        b.resize(longest, 0.0);
        // On the grid, and nothing before the origin.
        let from = origin + part.start.saturating_sub(origin).div_ceil(step.max(1)) * step.max(1);
        let skip = ((from - part.start) * 2).min(longest);
        a.drain(..skip);
        b.drain(..skip);
        made.push(Change { from, touched, before: a, after: b });
    }
    Some(made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_dsp::pitch::track_pitch;
    use std::f32::consts::TAU;

    const RATE: u32 = 44_100;

    /// Six phrases with pauses; phrase `other` a third higher and louder.
    fn voice(other: Option<usize>) -> Vec<f32> {
        let mut cycle = 0.0f32;
        (0..RATE as usize * 24)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let (phrase, at) = ((t / 4.0) as usize, t % 4.0);
                let changed = other == Some(phrase);
                if i % (4 * RATE as usize) == 0 {
                    cycle = 0.0;
                }
                let hz = [220.0, 262.0, 247.0, 294.0, 233.0, 196.0][phrase] * if changed { 1.26 } else { 1.0 };
                cycle = (cycle + hz / RATE as f32).fract();
                let edge = (at.min(3.2 - at) * 20.0).clamp(0.0, 1.0);
                let level = edge * (0.10 + 0.05 * (t * 1.7).sin()) * if changed { 1.4 } else { 1.0 };
                level * (1..=10).map(|h| (h as f32 * cycle * TAU).sin() / h as f32).sum::<f32>()
            })
            .collect()
    }

    fn take(x: &[f32]) -> StoredTake {
        let pitch = track_pitch(x, RATE, ams_dsp::pitch::HOP_SECS).unwrap();
        let media = serde_json::json!({ "codec": "pcm", "sample_rate": RATE, "channels": 1, "lossless": true });
        let asset = serde_json::from_value(serde_json::json!({ "id": "a", "original_name": "a.wav", "path": "a.wav", "kind": "recording", "media": media, "added_ms": 0 })).unwrap();
        StoredTake { asset, track_id: String::new(), song_start_secs: 0.0, pitch }
    }

    #[test]
    fn adding_the_changes_gives_the_voice_through_the_effects_as_a_whole() {
        let (old, new) = (voice(None), voice(Some(3)));
        let take = take(&old);
        for chain in [ChainSettings::off(), ChainSettings::standard(), ChainSettings { denoise: true, ..ChainSettings::spacious() }] {
            let whole = |x: &[f32]| ams_dsp::fx::process_vocal_with(x, RATE, &chain, 0.2, Some(&take.pitch_from_its_start()));
            let ((mut sum, report), (wanted, louder)) = (whole(&old), whole(&new));
            let found = changes(&old, &new, RATE, &take, &chain, 0.2, report.input_gain_db, (100, 147), 60.0, || false).unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!((found[0].from - 100) % 147, 0);
            for change in &found {
                sum.resize(sum.len().max((change.from * 2) + change.after.len()), 0.0);
                for (s, (a, b)) in sum[change.from * 2..].iter_mut().zip(change.before.iter().zip(&change.after)) {
                    *s += b - a;
                }
            }
            // The whole take sets its own level into the effects: compared
            // where the change is, at the level both agree on.
            let level = |x: &[f32]| (x.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
            let there = 12 * RATE as usize * 2..16 * RATE as usize * 2;
            let k = 10f32.powf((report.input_gain_db - louder.input_gain_db) / 20.0);
            let off: Vec<f32> = sum[there.clone()].iter().zip(&wanted[there.clone()]).map(|(a, b)| a - b * k).collect();
            let db = 20.0 * (level(&off) / level(&wanted[there])).log10();
            assert!(db < if chain.any() { -25.0 } else { -120.0 }, "{db:.1} dB of difference with {chain:?}");
        }
    }

    #[test]
    fn only_the_changed_stretch_is_worked_on_and_not_too_much() {
        let (old, new) = (voice(None), voice(Some(3)));
        let parts = stretches(&old, &new, RATE);
        assert_eq!(parts.len(), 1);
        let secs = |s: usize| s as f64 / RATE as f64;
        assert!((10.4..11.0).contains(&secs(parts[0].1.start)) && (16.0..16.8).contains(&secs(parts[0].1.end)), "{parts:?}");
        assert!((11.9..12.1).contains(&secs(parts[0].0.start)) && (15.0..15.3).contains(&secs(parts[0].0.end)), "{parts:?}");
        assert!(stretches(&old, &old, RATE).is_empty());
        let take = take(&old);
        assert!(changes(&old, &new, RATE, &take, &ChainSettings::off(), 0.0, 0.0, (0, 1), 3.0, || false).is_none());
        assert!(changes(&old, &new, RATE, &take, &ChainSettings::off(), 0.0, 0.0, (0, 1), 60.0, || true).is_none());
        assert!(changes(&old, &old[1..], RATE, &take, &ChainSettings::off(), 0.0, 0.0, (0, 1), 60.0, || false).is_none());
    }
}
