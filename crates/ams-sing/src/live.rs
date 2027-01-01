//! Scoring while singing: a line as soon as it is over, and the take up to
//! there.
//!
//! What a line gets while singing should be what it gets in the end. So it
//! is heard the way the finished take is, from the recording itself with
//! the loudspeakers taken out of it, and all lines sung so far are judged
//! together, the delay they share included.

use crate::score::{score_spans, Score, ScoreOptions};
use ams_core::Result;
use ams_dsp::pitch::{track_pitch, PitchTrack, HOP_SECS};
use ams_dsp::{remove_bleed, Bleed};

/// How much of the recording is listened to again when a line is over: the
/// way from the loudspeakers to the microphone is found from it.
pub const WINDOW_SECS: f64 = 20.0;
/// Playback that leaked into a take is taken out before judging when it
/// makes up at least this share of the recording (about 23 dB down).
const BLEED_WORTH_REMOVING: f32 = 0.005;
/// Where less than this share of the power (-20 dB) survives taking the
/// playback out, it is the remains of the playback. A soft voice under a
/// loud beat has more; what else is left scores nothing for not following
/// the melody.
const REMAINS: f32 = 0.01;
const SHORTEST_SUNG_SECS: f64 = 0.04;

/// A recording with the playback that leaked into it taken out, when there
/// is enough of it to matter. Where hardly anything is left, what is left is
/// the remains of the playback and no voice.
pub fn without_playback(mic: &[f32], played: &[f32], rate: u32) -> Result<Option<(Vec<f32>, Bleed)>> {
    let (mut clean, bleed) = remove_bleed(mic, played, rate)?;
    if bleed.share < BLEED_WORTH_REMOVING {
        return Ok(None);
    }
    let power = |x: &[f32]| x.iter().map(|s| s * s).sum::<f32>();
    let block = (rate as usize / 25).max(1);
    for (left, all) in clean.chunks_mut(block).zip(mic.chunks(block)) {
        if power(left) < REMAINS * power(all) {
            left.fill(0.0);
        }
    }
    Ok(Some((clean, bleed)))
}

/// The pitch of a stretch of the recording, sung from song second `start`
/// on, while `played` came out of the speakers (both mono at `rate`).
pub fn hear(mic: &[f32], played: &[f32], rate: u32, start: f64) -> Result<PitchTrack> {
    let mut pitch = match without_playback(mic, played, rate)? {
        Some((voice, _)) => pitch_of_rest(&voice, rate)?,
        None => track_pitch(mic, rate, HOP_SECS)?,
    };
    pitch.offset_secs += start;
    Ok(pitch)
}

/// The pitch of what [`without_playback`] left. The remains of the playback
/// sound like a note for a moment here and there; what is sung lasts.
pub fn pitch_of_rest(voice: &[f32], rate: u32) -> Result<PitchTrack> {
    let mut pitch = track_pitch(voice, rate, HOP_SECS)?;
    let shortest = (SHORTEST_SUNG_SECS / pitch.hop_secs).round() as usize;
    pitch.midi.chunk_by_mut(|a, b| (*a > 0.0) == (*b > 0.0)).filter(|run| run.len() < shortest).for_each(|run| run.fill(0.0));
    Ok(pitch)
}

/// The pitch of the take in progress, put together line by line.
#[derive(Clone, Debug)]
pub struct LiveTake {
    pitch: PitchTrack,
}

impl Default for LiveTake {
    fn default() -> Self {
        LiveTake::starting(0.0)
    }
}

impl LiveTake {
    /// A take whose recording begins at song second `start`.
    pub fn starting(start: f64) -> Self {
        LiveTake { pitch: PitchTrack { hop_secs: HOP_SECS, offset_secs: (start / HOP_SECS).round() * HOP_SECS, ..Default::default() } }
    }

    /// Take over what `part` heard from song second `from` up to `to`.
    pub fn keep(&mut self, part: &PitchTrack, from: f64, to: f64) {
        let frame = |t: f64| ((t - self.pitch.offset_secs).max(0.0) / HOP_SECS).round() as usize;
        let (from, to) = (frame(from), frame(to));
        if self.pitch.len() < to {
            self.pitch.midi.resize(to, 0.0);
            self.pitch.confidence.resize(to, 0.0);
        }
        for i in from..to {
            let heard = part.at(self.pitch.time(i));
            self.pitch.midi[i] = heard.unwrap_or(0.0);
            self.pitch.confidence[i] = f32::from(u8::from(heard.is_some()));
        }
    }

    /// The notes heard so far, each with its song second.
    pub fn points(&self) -> Vec<(f64, f32)> {
        self.pitch.midi.iter().enumerate().filter(|(_, midi)| **midi > 0.0).map(|(i, midi)| (self.pitch.time(i), *midi)).collect()
    }

    /// The score of the lines that are over.
    pub fn score(&self, reference: &PitchTrack, over: &[(f64, f64, String)], options: ScoreOptions) -> Score {
        score_spans(reference, &self.pitch, over, options)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_original_out_of_the_loudspeakers_is_not_the_singer() {
        let rate = 16_000u32;
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed as i32 as f32 / i32::MAX as f32
        };
        // A sung original over a noisy backing, heard 12 ms later through a
        // small room; for the second half somebody sings along.
        let tone = |i: usize, hz: f32| (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin();
        let played: Vec<f32> = (0..8 * rate as usize).map(|i| 0.3 * tone(i, if (i / 8_000) % 2 == 0 { 262.0 } else { 330.0 }) + 0.1 * noise()).collect();
        let at = |i: usize, back: usize| i.checked_sub(back).map_or(0.0, |j| played[j]);
        let mic: Vec<f32> = (0..played.len()).map(|i| {
            let voice = if i >= played.len() / 2 { 0.2 * tone(i, 220.0) } else { 0.0 };
            0.12 * at(i, 192) + 0.04 * at(i, 310) + 0.02 * at(i, 455) + voice + 0.0002 * noise()
        }).collect();
        let pitch = hear(&mic, &played, rate, 3.0).unwrap();
        let voiced = |a: f64, b: f64| (0..pitch.len()).filter(|i| (a..b).contains(&pitch.time(*i)) && pitch.midi[*i] > 0.0).count();
        assert!(voiced(3.0, 6.9) < 20, "{} frames of the loudspeakers", voiced(3.0, 6.9));
        assert!(voiced(7.1, 10.9) > 340, "{} frames of the singer", voiced(7.1, 10.9));
        assert!((pitch.at(9.0).unwrap() - 57.0).abs() < 0.2);
        // Sung softly, 17 dB under the loudspeakers: that is a voice still.
        let level = |x: &[f32]| x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32;
        let loud = &mic[..played.len() / 2];
        let soft = (level(loud) * 0.02 * 2.0).sqrt();
        let quiet: Vec<f32> = loud.iter().enumerate().map(|(i, s)| s + soft * tone(i, 220.0)).collect();
        let left = hear(&quiet, &played[..quiet.len()], rate, 0.0).unwrap();
        let sung = (0..left.len()).filter(|i| (left.midi[*i] - 57.0).abs() < 0.3).count();
        assert!(sung > left.len() * 8 / 10, "{sung} of {} frames of a soft voice", left.len());
        // Small loudspeakers distort: what taking the playback out leaves
        // then is no voice either.
        let distorted: Vec<f32> = played.iter().map(|x| 0.12 * (x + 5.0 * x * x * x)).collect();
        let left = hear(&distorted, &played, rate, 0.0).unwrap().voiced_frames();
        assert!(left < 20, "{left} frames of distortion");
        // Headphones: nothing to take out, nothing changed.
        assert!(without_playback(&mic[4 * rate as usize..], &vec![0.0; 4 * rate as usize], rate).unwrap().is_none());
    }
}
