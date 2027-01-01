//! Where the singer has stopped and only the room goes on.
//!
//! The reverb on a voice holds the last pitch, so to a pitch tracker the
//! note goes on until the reverb is lost in the noise: for half a second in
//! a large hall. As a reference that asks for notes nobody sang, and leaves
//! no rest to breathe in. What tells the two apart is the level: a room
//! dies away by the same share in every fifth of a second, from well below
//! the voice down to nothing, and a singer hardly ever does.
use ams_dsp::pitch::PitchTrack;
use std::ops::Range;

/// Falling is being below `FALLING` of the level `LAG_SECS` before, which a
/// room does with a reverb time of up to four seconds (15 dB a second).
const LAG_SECS: f64 = 0.2;
const FALLING: f32 = 0.7;
/// Share of a tail that falls: rooms flutter.
const MOSTLY: f32 = 0.75;
/// A tail lies this far below the singing before it (8 dB). The end of the
/// note itself, or a phrase fading out, is above that.
const BELOW: f32 = 0.4;
const SINGING_SECS: f64 = 0.5;
/// Where the voice comes in again before the room is quiet, its level
/// rises by this much in `ONSET_SECS`. What fell before it for a shorter
/// time than `REST_SECS` is a consonant.
const AGAIN: f32 = 1.5;
/// A rise within the tail this large is a sound of its own and no flutter.
const SOUND: f32 = 2.0;
const ONSET_SECS: f64 = 0.06;
const REST_SECS: f64 = 0.12;
/// A soft note after a loud one can lie as far below it as a room. But it is
/// another note than the last `JUST_SECS` of singing before it, held this long.
const NOTE_SECS: f64 = 0.08;
const JUST_SECS: f64 = 0.15;

/// Take the tails out of `track`, whose frames have these `levels`.
pub(super) fn cut(track: &mut PitchTrack, levels: &[f32]) {
    let frames = |secs: f64| (secs / track.hop_secs).round() as usize;
    let room = Room { level: smooth(levels, frames(0.03)), lag: frames(LAG_SECS).max(1), onset: frames(ONSET_SECS).max(1), before: frames(SINGING_SECS).max(1), note: frames(NOTE_SECS), just: frames(JUST_SECS) };
    let rest = frames(REST_SECS);
    let mut tails = Vec::new();
    let mut start = 0;
    for run in track.midi.chunk_by(|a, b| (*a > 0.0) == (*b > 0.0)) {
        let (from, to) = (start, start + run.len());
        start = to;
        if run[0] <= 0.0 { continue; }
        // Not only at the end of what is voiced: the next phrase can begin
        // while the room still sounds.
        for end in (from..to.saturating_sub(room.onset)).filter(|i| room.rises_after(*i, AGAIN)) {
            let tail = room.tail(end + 1);
            if end + 1 - tail >= rest { tails.push(tail.max(from)..end + 1); }
        }
        tails.push(room.tail(to).max(from)..to);
    }
    for tail in &mut tails {
        tail.start = room.after_new_notes(&track.midi, tail);
    }
    for tail in tails {
        track.midi[tail].fill(0.0);
    }
}

struct Room {
    level: Vec<f32>,
    /// The times above, in frames.
    lag: usize,
    onset: usize,
    before: usize,
    note: usize,
    just: usize,
}

impl Room {
    /// Whether the level is at its lowest at `i` and rises from there.
    fn rises_after(&self, i: usize, by: f32) -> bool {
        let near = &self.level[i.saturating_sub(self.onset)..=(i + self.onset).min(self.level.len() - 1)];
        self.level[i] <= near.iter().copied().fold(f32::MAX, f32::min) && near[near.len() - 1] > by * self.level[i]
    }

    /// Where the room begins in `tail`, which may start with soft notes: a
    /// room holds the notes it got, it sings no others.
    fn after_new_notes(&self, midi: &[f32], tail: &Range<usize>) -> usize {
        let second = &midi[tail.start.saturating_sub(2 * self.before)..tail.start];
        let sung: Vec<f32> = second.iter().rev().copied().filter(|s| *s > 0.0).take(self.just).collect();
        let apart = |a: f32, b: f32| ((a - b + 6.0).rem_euclid(12.0) - 6.0).abs();
        let new = |midi: &f32| *midi > 0.0 && !sung.iter().any(|s| apart(*s, *midi) < 0.7);
        let (mut start, mut at) = (tail.start, tail.start);
        for run in midi[tail.clone()].chunk_by(|a, b| new(a) == new(b)) {
            at += run.len();
            if new(&run[0]) && run.len() >= self.note { start = at; }
        }
        start
    }

    /// From where on only the room is heard up to `end`; `end` when the
    /// singer is heard to the last.
    fn tail(&self, end: usize) -> usize {
        let (level, lag) = (&self.level, self.lag);
        // Back to where the level no longer falls, or to where the last
        // sound began: a soft word after a loud one is not its tail.
        let (mut tail, mut began, mut falling) = (end, 0, 0usize);
        for i in (lag..end).rev() {
            let length = end - i;
            falling += usize::from(level[i] < FALLING * level[i - lag]);
            if falling as f32 >= MOSTLY * length as f32 {
                tail = i;
            } else if length > lag && falling * 2 < length {
                break;
            }
            if i + self.onset < end && self.rises_after(i, SOUND) {
                began = i + self.onset;
                break;
            }
        }
        if tail == end { return end; }
        let tail = tail.max(began);
        let mut singing = level[tail.saturating_sub(self.before).max(began)..tail].to_vec();
        if singing.is_empty() { return end; }
        let middle = singing.len() / 2;
        let limit = BELOW * *singing.select_nth_unstable_by(middle, f32::total_cmp).1;
        (tail..end).find(|i| level[*i] <= limit).unwrap_or(end)
    }
}

/// The level of the power over `reach` frames either side.
fn smooth(levels: &[f32], reach: usize) -> Vec<f32> {
    (0..levels.len()).map(|i| {
        let near = &levels[i.saturating_sub(reach)..(i + reach + 1).min(levels.len())];
        (near.iter().map(|l| l * l).sum::<f32>() / near.len() as f32).sqrt()
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{score_take, ScoreOptions};
    use ams_dsp::fx::{process_vocal, ChainSettings};
    use ams_dsp::pitch::{track_pitch, HOP_SECS};
    use ams_media::{write_wav, BitDepth, MediaReader};

    /// Notes of 0.3 s in phrases of four, 0.6 s of rest between them.
    fn phrases(rate: u32) -> Vec<f32> {
        let mut out = Vec::new();
        for (p, notes) in [[60i32, 62, 64, 67], [65, 64, 62, 60], [67, 69, 67, 64], [62, 64, 65, 62]].iter().enumerate() {
            for note in notes {
                let hz = 440.0 * 2f64.powf((note - 69 - 12 * (p as i32 % 2)) as f64 / 12.0);
                let n = rate as usize * 3 / 10;
                out.extend((0..n).map(|i| {
                    let edge = (i.min(n - i) as f64 / (rate as f64 * 0.015)).min(1.0);
                    let t = i as f64 / rate as f64;
                    (edge * (1..=12).map(|h| 0.67f64.powi(h - 1) * (std::f64::consts::TAU * hz * h as f64 * t).sin()).sum::<f64>() * 0.15) as f32
                }));
            }
            out.extend(vec![0.0; rate as usize * 6 / 10]);
        }
        out.extend(vec![0.0; rate as usize]);
        out
    }

    fn melody_of(voice: &[f32], channels: usize, rate: u32) -> PitchTrack {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("voice.wav");
        write_wav(&file, &ams_core::AudioBuffer { sample_rate: rate, channels, samples: voice.to_vec() }, BitDepth::F32, false).unwrap();
        super::super::analyse_stem(MediaReader::open(&file).unwrap()).unwrap().track
    }

    #[test]
    fn notes_end_with_the_singer_and_not_with_the_reverb() {
        let rate = 44_100;
        let dry = phrases(rate);
        let take = track_pitch(&dry, rate, HOP_SECS).unwrap();
        for (size, mix) in [(0.3, 0.2), (0.6, 0.25), (0.8, 0.3)] {
            let room = ChainSettings { reverb: true, reverb_size: size, reverb_mix: mix, ..ChainSettings::off() };
            let (wet, _) = process_vocal(&dry, rate, &room, 0.0);
            let melody = melody_of(&wet, 2, rate);
            // From 50 ms after a phrase to 50 ms before the next one.
            let after = |p: usize| (0..50).map(move |i| 1.25 + 1.8 * p as f64 + 0.01 * i as f64);
            let ringing = (0..4).flat_map(after).filter(|t| melody.at(*t).is_some()).count();
            let sung = (0..4).flat_map(|p| (5..115).map(move |i| 1.8 * p as f64 + 0.01 * i as f64)).filter(|t| melody.at(*t).is_some()).count();
            let score = score_take(&melody, &take, None, ScoreOptions::default()).total.unwrap();
            println!("size {size}, mix {mix}: {ringing} of 200 frames of the rests, {sung} of 440 sung, a perfect take {score:.1}");
            assert!(ringing < 30, "size {size}, mix {mix}: {ringing} of 200 frames of the rests");
            assert!(sung > 420, "size {size}, mix {mix}: {sung} of 440 frames sung");
            assert!(score > 96.0, "size {size}, mix {mix}: a perfect take scores {score}");
        }
    }

    /// A run down that gets softer: the last notes lie as far below the
    /// first as a room does, and fall as fast.
    #[test]
    fn soft_notes_at_the_end_of_a_run_are_sung() {
        let level = |db: f32| 0.2 * 10f32.powf(db / 20.0);
        let cut_from = |notes: &[f32], fall: f32| {
            let frames = notes.len() * 30;
            let levels: Vec<f32> = (0..100 + frames).map(|i| if i < 100 { level(0.0) } else { level(-12.0 - fall * (i - 100) as f32) }).collect();
            let midi: Vec<f32> = (0..100 + frames).map(|i| if i < 100 { 67.0 } else { notes[(i - 100) / 30] }).collect();
            let mut track = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi };
            cut(&mut track, &levels);
            assert!(track.midi[..95].iter().all(|m| *m > 0.0));
            (0..track.len()).find(|i| track.midi[*i] == 0.0).unwrap_or(track.len())
        };
        // The room holds the note, or the one before it an octave wrong.
        assert!(cut_from(&[67.0, 67.0], 0.3) <= 103);
        assert!(cut_from(&[67.2, 55.0], 0.3) <= 103);
        // Other notes: sung to the last.
        assert_eq!(cut_from(&[64.0, 60.0], 0.3), 160);
        assert_eq!(cut_from(&[64.0, 60.0, 60.0], 0.3), 190);
    }

    #[test]
    fn only_what_dies_away_is_cut() {
        // Levels in dB, a frame each; the note is held throughout.
        let rest = |shape: Vec<f32>| {
            let levels: Vec<f32> = shape.iter().map(|db| 0.2 * 10f32.powf(db / 20.0)).collect();
            let mut track = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, midi: vec![60.0; levels.len()], confidence: vec![1.0; levels.len()] };
            cut(&mut track, &levels);
            (0..track.len()).filter(|i| track.midi[*i] == 0.0).collect::<Vec<_>>()
        };
        let held = vec![0.0; 100];
        let falling = |from: f32, per_frame: f32, n: usize| (0..n).map(|i| from - per_frame * i as f32).collect::<Vec<_>>();
        // A room after the note, 12 dB under it and 30 dB a second.
        let gone = rest([held.clone(), falling(-12.0, 0.3, 60)].concat());
        assert!(gone.len() >= 57 && gone[0] <= 103 && gone[gone.len() - 1] == 159, "{gone:?}");
        // The same, and the singer comes in again before it is over.
        let gone = rest([held.clone(), falling(-12.0, 0.3, 40), held.clone()].concat());
        assert!(gone.len() >= 34 && gone.iter().all(|i| (98..142).contains(i)), "{gone:?}");
        let nothing = Vec::<usize>::new();
        // A consonant, a note that swells and fades, a soft phrase after a
        // loud one, and one that fades out slowly: all sung.
        assert_eq!(rest([held.clone(), falling(-6.0, 3.0, 7), held.clone()].concat()), nothing);
        assert_eq!(rest((0..300).map(|i| -9.0 * (i as f32 * 0.03).cos()).collect()), nothing);
        assert_eq!(rest([held.clone(), vec![-15.0; 100]].concat()), nothing);
        assert_eq!(rest([held.clone(), falling(0.0, 0.1, 200)].concat()), nothing);
        assert_eq!(rest([held, vec![-40.0; 8], vec![-12.0; 15]].concat()), nothing);
    }
}
