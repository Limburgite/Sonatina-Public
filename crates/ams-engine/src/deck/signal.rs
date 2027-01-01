//! Says honestly when the microphone is open and next to nothing comes in.
//! Runs on the capture worker, from what it gets anyway.
//!
//! A pause proves nothing: between two phrases every good microphone is
//! quiet, and one with a noise reduction delivers plain zeros. So "faint" is
//! said only of sound that is sung (it has a pitch and stands out from the
//! room), and "nothing" only of a stream that has been empty for long and
//! does not fall silent by itself between two words.

use ams_dsp::pitch::{PitchFrame, HOP_SECS, VOICED_CONFIDENCE};

/// What arrives from the open microphone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum MicSignal {
    /// Too early to say, or nobody has sung yet.
    #[default]
    Unknown = 0,
    /// A voice of a usable level has been heard.
    Working = 1,
    /// Somebody sings, and it is almost too quiet to use.
    Faint = 2,
    /// Not even noise: muted, covered or switched off somewhere.
    Nothing = 3,
}
impl MicSignal {
    pub(super) fn from_id(id: u32) -> Self {
        match id { 1 => Self::Working, 2 => Self::Faint, 3 => Self::Nothing, _ => Self::Unknown }
    }
}

/// Sung sound below this (RMS, -50 dBFS) is too quiet: nothing is tuned
/// below -56 dBFS and the scores get unsure.
const LOW: f32 = 0.0032;
/// A stream below this (-90 dBFS) carries nothing at all.
const EMPTY: f32 = 3.2e-5;
/// Sung sound to have heard before anything is said about its level, and
/// how far back it counts (seconds of singing).
const ENOUGH: f32 = 1.5;
const BACK: f32 = 4.0;
/// Seconds without anything: at the beginning, and after a voice.
const EMPTY_AT_FIRST: f64 = 5.0;
const EMPTY_LATER: f64 = 12.0;

pub(super) struct Signal {
    rate: u32,
    empty: f64,
    /// Plain silence between two words: this microphone does that by itself.
    gates: bool,
    room: f32,
    weak: f32,
    clear: f32,
    worked: bool,
}

impl Signal {
    pub(super) fn new(rate: u32) -> Self {
        Signal { rate: rate.max(1), empty: 0.0, gates: false, room: 1.0, weak: 0.0, clear: 0.0, worked: false }
    }

    /// The stream as it came in, before anything was taken out of it.
    pub(super) fn arrived(&mut self, block: &[f32]) {
        if block.is_empty() { return; }
        // Some converters do not rest at zero.
        let mean = block.iter().sum::<f32>() / block.len() as f32;
        let rms = (block.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / block.len() as f32).sqrt();
        if rms < EMPTY { self.empty += block.len() as f64 / self.rate as f64; return; }
        // Something again after a moment of nothing.
        self.gates |= self.worked && self.empty > 0.3 && self.empty < EMPTY_LATER;
        self.empty = 0.0;
    }

    /// The pitch analysis of the same sound.
    pub(super) fn sung(&mut self, frames: &[PitchFrame]) {
        for f in frames {
            let level = f.rms.max(1e-6);
            // The room is the quietest there was lately; it may rise 1 dB a second.
            self.room = level.min(self.room * 1.00115);
            if f.f0 <= 0.0 || f.confidence < VOICED_CONFIDENCE || level < self.room * 3.2 { continue; }
            let hop = HOP_SECS as f32;
            let keep = 1.0 - hop / BACK;
            (self.weak, self.clear) = (self.weak * keep, self.clear * keep);
            if level < LOW { self.weak += hop; } else { self.clear += hop; }
            self.worked |= self.clear > 0.2;
        }
    }

    pub(super) fn state(&self) -> MicSignal {
        if self.empty > if self.worked { EMPTY_LATER } else { EMPTY_AT_FIRST } && !self.gates { return MicSignal::Nothing; }
        if self.weak + self.clear > ENOUGH && self.clear < 0.1 * self.weak { return MicSignal::Faint; }
        if self.worked { MicSignal::Working } else { MicSignal::Unknown }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_dsp::pitch::PitchStream;
    use std::f32::consts::TAU;

    const RATE: u32 = 48_000;

    struct Bench { signal: Signal, pitch: PitchStream, noise: u32, at: usize }
    impl Bench {
        fn new() -> Self { Bench { signal: Signal::new(RATE), pitch: PitchStream::new(RATE, HOP_SECS).unwrap(), noise: 1, at: 0 } }
        /// `secs` of a phrase at `hz` (0: a pause) with the RMS `level` over a
        /// room of `room`; says what was reported after each 10 ms.
        fn hear(&mut self, secs: f32, hz: f32, level: f32, room: f32) -> Vec<MicSignal> {
            (0..(secs * 100.0) as usize).map(|_| {
                let block: Vec<f32> = (0..480).map(|_| {
                    self.noise ^= self.noise << 13;
                    self.noise ^= self.noise >> 17;
                    self.noise ^= self.noise << 5;
                    self.at += 1;
                    let phase = TAU * (hz as f64 * self.at as f64 / RATE as f64).fract() as f32;
                    let voice = if hz > 0.0 { (phase.sin() + 0.5 * (2.0 * phase).sin() + 0.3 * (3.0 * phase).sin()) / 0.82 * level } else { 0.0 };
                    voice + room * 1.73 * (self.noise as f32 / u32::MAX as f32 * 2.0 - 1.0)
                }).collect();
                let mut frames = Vec::new();
                self.signal.arrived(&block);
                self.pitch.push(&block, &mut frames);
                self.signal.sung(&frames);
                self.signal.state()
            }).collect()
        }
        fn song(&mut self, phrases: usize, pause: f32, level: f32, room: f32) -> Vec<MicSignal> {
            (0..phrases).flat_map(|n| { let mut said = self.hear(pause, 0.0, 0.0, room); said.extend(self.hear(1.2, 180.0 + 20.0 * (n % 5) as f32, level, room)); said }).collect()
        }
    }

    #[test]
    fn a_singer_who_pauses_is_not_told_that_the_microphone_is_silent() {
        for (level, room) in [(0.05, 0.0005), (0.01, 0.0003), (0.05, 0.0)] {
            let mut b = Bench::new();
            let mut said = b.song(8, 1.0, level, room);
            assert_eq!(*said.last().unwrap(), MicSignal::Working, "{level} {room}");
            // A long interlude, also with a microphone that is silent between words.
            said.extend(b.hear(60.0, 0.0, 0.0, room));
            assert!(said.iter().all(|s| matches!(s, MicSignal::Unknown | MicSignal::Working)), "{level} {room}: {:?}", said.last());
        }
    }

    #[test]
    fn somebody_waiting_in_a_quiet_or_humming_room_is_told_nothing() {
        let said = Bench::new().hear(60.0, 0.0, 0.0, 0.0002);
        assert!(said.iter().all(|s| *s == MicSignal::Unknown));
        // Mains hum has a pitch, but does not stand out from itself.
        let said = Bench::new().hear(60.0, 100.0, 0.0015, 0.0002);
        assert!(said.iter().all(|s| *s == MicSignal::Unknown), "{:?}", said.iter().position(|s| *s != MicSignal::Unknown));
    }

    #[test]
    fn singing_into_an_almost_silent_microphone_is_reported_within_a_few_phrases() {
        for (level, room) in [(0.001, 0.0001), (0.0004, 0.00005), (0.002, 0.0)] {
            let said = Bench::new().song(4, 0.6, level, room);
            let first = said.iter().position(|s| *s == MicSignal::Faint);
            assert!(first.is_some_and(|at| at < 500), "{level}: {first:?}");
            assert_eq!(*said.last().unwrap(), MicSignal::Faint);
        }
    }

    #[test]
    fn an_empty_stream_is_reported_and_forgotten_once_there_is_a_voice() {
        let mut b = Bench::new();
        let said = b.hear(7.0, 0.0, 0.0, 0.0);
        assert_eq!((said[300], *said.last().unwrap()), (MicSignal::Unknown, MicSignal::Nothing));
        assert_eq!(*b.song(2, 0.5, 0.05, 0.0005).last().unwrap(), MicSignal::Working);
        // Unplugged in the middle of a song.
        assert_eq!(*b.hear(14.0, 0.0, 0.0, 0.0).last().unwrap(), MicSignal::Nothing);
    }
}
