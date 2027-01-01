//! Monophonic pitch tracking with the YIN algorithm (de Cheveigné & Kawahara,
//! 2002). Classical DSP, no model: it runs in real time on a phone and is
//! what the live "how am I singing" display and the scoring use.
//!
//! The same [`PitchStream`] serves live input and offline analysis, so a
//! recording analysed afterwards gives exactly the curve that was shown
//! while singing.

use ams_core::{Error, Result};
use serde::{Deserialize, Serialize};

/// Lowest and highest fundamental searched: C2 to about C6, which covers
/// bass to soprano with room to spare.
pub const F0_MIN: f32 = 65.0;
pub const F0_MAX: f32 = 1100.0;
/// Default time between pitch estimates.
pub const HOP_SECS: f64 = 0.01;

/// YIN's "absolute threshold": the first dip of the normalised difference
/// function below this is taken as the period.
const THRESHOLD: f32 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PitchFrame {
    /// Fundamental in Hz, or 0 when no periodicity was found.
    pub f0: f32,
    /// 1 minus the normalised difference at the chosen period: about 1 for a
    /// clean tone, near 0 for noise.
    pub confidence: f32,
    /// RMS level of the analysed block (linear).
    pub rms: f32,
}

impl PitchFrame {
    /// Pitch as a (fractional) MIDI note number; 69 = A4 = 440 Hz.
    pub fn midi(&self) -> Option<f32> {
        (self.f0 > 0.0).then(|| hz_to_midi(self.f0))
    }
}

pub fn hz_to_midi(hz: f32) -> f32 {
    69.0 + 12.0 * (hz / 440.0).log2()
}

pub fn midi_to_hz(midi: f32) -> f32 {
    440.0 * 2f32.powf((midi - 69.0) / 12.0)
}

pub struct PitchDetector {
    sample_rate: u32,
    window: usize,
    tau_min: usize,
    tau_max: usize,
    diff: Vec<f32>,
    // The difference function is computed from a cross-correlation done
    // with FFTs: about ten times faster than the direct double loop, which
    // matters when a whole song is analysed.
    fft: std::sync::Arc<dyn realfft::RealToComplex<f32>>,
    ifft: std::sync::Arc<dyn realfft::ComplexToReal<f32>>,
    time_a: Vec<f32>,
    time_b: Vec<f32>,
    spec_a: Vec<realfft::num_complex::Complex32>,
    spec_b: Vec<realfft::num_complex::Complex32>,
    energy: Vec<f64>,
}

impl PitchDetector {
    pub fn new(sample_rate: u32) -> Result<Self> {
        // 25 ms integration window.
        Self::with_window(sample_rate, 0.025)
    }

    fn with_window(sample_rate: u32, secs: f64) -> Result<Self> {
        if sample_rate < 8_000 {
            return Err(Error::Invalid("pitch detection needs at least 8 kHz".into()));
        }
        let tau_max = (sample_rate as f32 / F0_MIN).ceil() as usize;
        let window = (sample_rate as f64 * secs).round() as usize;
        let size = (window + tau_max + 2).next_power_of_two();
        let mut planner = realfft::RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(size);
        let ifft = planner.plan_fft_inverse(size);
        Ok(PitchDetector {
            sample_rate,
            window,
            tau_min: ((sample_rate as f32 / F0_MAX).floor() as usize).max(2),
            tau_max,
            diff: vec![0.0; tau_max + 2],
            time_a: vec![0.0; size],
            time_b: vec![0.0; size],
            spec_a: fft.make_output_vec(),
            spec_b: fft.make_output_vec(),
            energy: vec![0.0; window + tau_max + 2],
            fft,
            ifft,
        })
    }

    /// The normalised difference function of the frame last given to
    /// `detect`, by period in samples: 0 where it repeats perfectly.
    pub(crate) fn difference(&self) -> &[f32] {
        &self.diff
    }

    /// Samples `detect` needs per call.
    pub fn frame_len(&self) -> usize {
        self.window + self.tau_max + 1
    }

    pub fn detect(&mut self, frame: &[f32]) -> PitchFrame {
        assert!(frame.len() >= self.frame_len(), "frame too short");
        let w = self.window;
        let rms = (frame[..w].iter().map(|s| s * s).sum::<f32>() / w as f32).sqrt();
        if rms < 1e-5 {
            return PitchFrame { f0: 0.0, confidence: 0.0, rms };
        }
        // Difference function d(tau) = sum_j (x[j] - x[j+tau])^2 over the
        // window, expanded as E(0) + E(tau) - 2 r(tau): the two energies come
        // from a running sum of squares and the cross term r(tau) from one
        // FFT cross-correlation of the window with the whole frame.
        let span = w + self.tau_max + 1;
        let size = self.time_a.len();
        self.time_a[..w].copy_from_slice(&frame[..w]);
        self.time_a[w..].fill(0.0);
        self.time_b[..span].copy_from_slice(&frame[..span]);
        self.time_b[span..].fill(0.0);
        self.energy[0] = 0.0;
        for j in 0..span {
            self.energy[j + 1] = self.energy[j] + (frame[j] as f64) * (frame[j] as f64);
        }
        let ok = self.fft.process(&mut self.time_a, &mut self.spec_a).is_ok() && self.fft.process(&mut self.time_b, &mut self.spec_b).is_ok();
        for (a, b) in self.spec_a.iter_mut().zip(&self.spec_b) {
            *a = a.conj() * b;
        }
        if !ok || self.ifft.process(&mut self.spec_a, &mut self.time_a).is_err() {
            return PitchFrame { f0: 0.0, confidence: 0.0, rms };
        }
        let d = &mut self.diff;
        d[0] = 1.0;
        let mut running = 0.0f64;
        let e0 = self.energy[w];
        for tau in 1..=self.tau_max + 1 {
            let cross = self.time_a[tau] as f64 / size as f64;
            let sum = (e0 + (self.energy[tau + w] - self.energy[tau]) - 2.0 * cross).max(0.0);
            running += sum;
            d[tau] = if running > 0.0 { (sum * tau as f64 / running) as f32 } else { 1.0 };
        }
        // First dip under the threshold, followed down to its minimum;
        // failing that, the deepest dip overall (reported with the low
        // confidence it deserves).
        let mut best = 0usize;
        let mut tau = self.tau_min;
        while tau <= self.tau_max {
            if d[tau] < THRESHOLD {
                while tau + 1 <= self.tau_max && d[tau + 1] < d[tau] {
                    tau += 1;
                }
                best = tau;
                break;
            }
            tau += 1;
        }
        if best == 0 {
            best = (self.tau_min..=self.tau_max).min_by(|a, b| d[*a].total_cmp(&d[*b])).unwrap();
        }
        // A dominant second harmonic can cross YIN's first threshold at
        // half a period. Require a substantially cleaner double period,
        // with a real residual at the first (avoid halving pure tones).
        if (0.023..THRESHOLD).contains(&d[best]) && 2 * best <= self.tau_max {
            let lo = 2 * best - 1;
            let hi = (2 * best + 1).min(self.tau_max);
            let longer = (lo..=hi).min_by(|a, b| d[*a].total_cmp(&d[*b])).unwrap();
            if d[longer] < d[best] * 0.18 {
                best = longer;
            }
        }
        self.dip(best, rms)
    }

    /// The pitch belonging to the dip at `best`.
    fn dip(&self, best: usize, rms: f32) -> PitchFrame {
        // Parabolic interpolation around the minimum for sub-sample periods.
        let (a, b, c) = (self.diff[best - 1], self.diff[best], self.diff[best + 1]);
        let denom = a - 2.0 * b + c;
        let shift = if denom.abs() > 1e-12 { (0.5 * (a - c) / denom).clamp(-1.0, 1.0) } else { 0.0 };
        let period = best as f32 + shift;
        PitchFrame {
            f0: self.sample_rate as f32 / period,
            confidence: (1.0 - b).clamp(0.0, 1.0),
            rms,
        }
    }
}

/// Everything above this is removed before the period search. A sung
/// fundamental never goes higher than about 1.1 kHz, and its first few
/// harmonics are enough to pin the period; what lies above is mostly hiss,
/// breath and consonant noise, which only blurs the dips being looked for.
pub(crate) const BAND_LIMIT_HZ: f32 = 2_500.0;

/// One second-order low-pass section.
#[derive(Clone, Copy)]
pub(crate) struct LowPass {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl LowPass {
    pub(crate) fn new(sample_rate: u32, corner: f32, q: f32) -> Self {
        let w = std::f32::consts::TAU * corner / sample_rate as f32;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        LowPass { b: [(1.0 - cos) / 2.0 / a0, (1.0 - cos) / a0, (1.0 - cos) / 2.0 / a0], a: [-2.0 * cos / a0, (1.0 - alpha) / a0], z: [0.0; 2] }
    }

    pub(crate) fn run(&mut self, x: f32) -> f32 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// The band limit in front of the period search, a fourth-order Butterworth;
/// only where there is something above the corner to remove.
fn band_limit(sample_rate: u32) -> Option<[LowPass; 2]> {
    (sample_rate as f32 > 4.0 * BAND_LIMIT_HZ).then(|| [LowPass::new(sample_rate, BAND_LIMIT_HZ, 0.541_196_1), LowPass::new(sample_rate, BAND_LIMIT_HZ, 1.306_563)])
}

/// Feeds a [`PitchDetector`] from a stream of arbitrary-sized blocks and
/// yields one estimate per hop.
pub struct PitchStream {
    detector: PitchDetector,
    hop: usize,
    /// Fourth-order Butterworth band limit, as two sections.
    band: Option<[LowPass; 2]>,
    buf: Vec<f32>,
    /// Frames emitted so far.
    emitted: u64,
}

impl PitchStream {
    pub fn new(sample_rate: u32, hop_secs: f64) -> Result<Self> {
        let hop = (sample_rate as f64 * hop_secs).round() as usize;
        if hop == 0 {
            return Err(Error::Invalid("hop is shorter than one sample".into()));
        }
        Ok(PitchStream { detector: PitchDetector::new(sample_rate)?, hop, band: band_limit(sample_rate), buf: Vec::new(), emitted: 0 })
    }

    pub fn sample_rate(&self) -> u32 {
        self.detector.sample_rate
    }

    /// Time of frame `index`, in seconds from the first sample pushed: the
    /// middle of the block it was estimated from.
    pub fn frame_time(&self, index: u64) -> f64 {
        (index as f64 * self.hop as f64 + self.detector.frame_len() as f64 / 2.0) / self.detector.sample_rate as f64
    }

    /// Push mono samples; estimates that became available are appended.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<PitchFrame>) {
        match &mut self.band {
            Some([first, second]) => self.buf.extend(samples.iter().map(|s| second.run(first.run(*s)))),
            None => self.buf.extend_from_slice(samples),
        }
        let need = self.detector.frame_len();
        let mut start = 0;
        while self.buf.len() - start >= need {
            out.push(self.detector.detect(&self.buf[start..start + need]));
            self.emitted += 1;
            start += self.hop;
        }
        self.buf.drain(..start);
    }

    pub fn frames_emitted(&self) -> u64 {
        self.emitted
    }
}

/// The pitch of the newest sound, for correcting a voice while it is heard.
/// [`PitchStream`] compares the oldest 25 ms of its frame with what follows,
/// so its answer is some 25 ms old when it arrives; for a score that does
/// not matter. Here the window is the newest 16 ms, compared with what came
/// before: about 8 ms old, at the price of a little more unrest.
pub struct FreshPitch {
    detector: PitchDetector,
    hop: usize,
    band: Option<[LowPass; 2]>,
    buf: Vec<f32>,
    /// The newest frame, latest sample first.
    turned: Vec<f32>,
    /// The last period believed, in samples (0: none), and for how many
    /// estimates it has been kept against what the search said.
    period: f32,
    kept: u32,
}

impl FreshPitch {
    const WINDOW_SECS: f64 = 0.016;
    pub const HOP_SECS: f64 = 0.005;
    /// About how long ago the pitch it reports was sung.
    pub const AGE_SECS: f64 = 0.010;
    /// A voice does not leap this far (in octaves) from one estimate to the
    /// next without a consonant; a search that lost its place does.
    const LEAP: f32 = 0.3;
    const KEEP: u32 = 4;

    pub fn new(sample_rate: u32) -> Result<Self> {
        let detector = PitchDetector::with_window(sample_rate, Self::WINDOW_SECS)?;
        let turned = vec![0.0; detector.frame_len()];
        let hop = ((sample_rate as f64 * Self::HOP_SECS).round() as usize).max(1);
        Ok(FreshPitch { detector, hop, band: band_limit(sample_rate), buf: Vec::with_capacity(4 * turned.len()), turned, period: 0.0, kept: 0 })
    }

    /// Push mono samples; estimates that became available are appended.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<PitchFrame>) {
        match &mut self.band {
            Some([first, second]) => self.buf.extend(samples.iter().map(|s| second.run(first.run(*s)))),
            None => self.buf.extend_from_slice(samples),
        }
        let need = self.turned.len();
        let mut start = 0;
        while self.buf.len() - start >= need {
            for (t, s) in self.turned.iter_mut().zip(self.buf[start..start + need].iter().rev()) {
                *t = *s;
            }
            let found = self.detector.detect(&self.turned);
            out.push(self.steadied(found));
            start += self.hop;
        }
        self.buf.drain(..start);
    }

    /// A short window now and then takes a formant or two periods for the
    /// pitch. Where the estimate leaps and the last period still explains
    /// the sound nearly as well, that one is kept, for 20 ms at most.
    fn steadied(&mut self, found: PitchFrame) -> PitchFrame {
        if found.confidence < VOICED_CONFIDENCE || found.f0 <= 0.0 {
            self.kept += 1;
            if self.kept > Self::KEEP {
                self.period = 0.0;
            }
            return found;
        }
        let period = self.detector.sample_rate as f32 / found.f0;
        let leap = (period / self.period).log2().abs();
        if self.period > 0.0 && leap > Self::LEAP && self.kept < Self::KEEP {
            let lo = ((self.period * 0.94) as usize).max(self.detector.tau_min);
            let hi = ((self.period * 1.06).ceil() as usize).min(self.detector.tau_max);
            let d = self.detector.difference();
            let near = (lo..=hi).min_by(|a, b| d[*a].total_cmp(&d[*b])).unwrap_or(lo);
            // Twice or three times the period, or a half or a third of it,
            // is the usual mistake.
            let usual = (leap - 1.0).abs() < 0.1 || (leap - 1.585).abs() < 0.1;
            if d[near] < 1.0 - found.confidence + if usual { 0.2 } else { 0.1 } {
                let kept = self.detector.dip(near, found.rms);
                self.period = self.detector.sample_rate as f32 / kept.f0;
                self.kept += 1;
                return PitchFrame { confidence: kept.confidence.max(VOICED_CONFIDENCE), ..kept };
            }
        }
        self.period = period;
        self.kept = 0;
        found
    }
}

/// A pitch curve on a fixed time grid: `time(i) = offset_secs + i * hop_secs`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PitchTrack {
    pub hop_secs: f64,
    pub offset_secs: f64,
    /// MIDI note number per frame; 0 where unvoiced.
    pub midi: Vec<f32>,
    pub confidence: Vec<f32>,
}

/// Minimum confidence and level for a frame to count as sung.
pub const VOICED_CONFIDENCE: f32 = 0.75;
const VOICED_FLOOR_DB: f32 = -50.0;

impl PitchTrack {
    pub fn time(&self, index: usize) -> f64 {
        self.offset_secs + index as f64 * self.hop_secs
    }

    pub fn len(&self) -> usize {
        self.midi.len()
    }

    pub fn is_empty(&self) -> bool {
        self.midi.is_empty()
    }

    /// Pitch at `secs`, or `None` if unvoiced or outside the track.
    pub fn at(&self, secs: f64) -> Option<f32> {
        let i = ((secs - self.offset_secs) / self.hop_secs).round();
        if i < 0.0 || i as usize >= self.midi.len() {
            return None;
        }
        let m = self.midi[i as usize];
        (m > 0.0).then_some(m)
    }

    pub fn voiced_frames(&self) -> usize {
        self.midi.iter().filter(|m| **m > 0.0).count()
    }

    /// Append one estimate, applying the voicing decision. `level_floor` is
    /// the RMS (linear) below which a frame is treated as silence.
    pub fn push_frame(&mut self, frame: &PitchFrame, level_floor: f32) {
        let voiced = frame.f0 > 0.0 && frame.confidence >= VOICED_CONFIDENCE && frame.rms >= level_floor;
        self.midi.push(if voiced { hz_to_midi(frame.f0) } else { 0.0 });
        self.confidence.push(frame.confidence);
    }

    /// Tidy a raw track: median-smooth voiced stretches (removes single-frame
    /// octave jumps) and drop voiced runs too short to be a sung note.
    pub fn cleaned(&self, min_run_secs: f64) -> PitchTrack {
        let n = self.midi.len();
        let mut midi = self.midi.clone();
        for i in 0..n {
            if self.midi[i] <= 0.0 {
                continue;
            }
            let lo = i.saturating_sub(2);
            let hi = (i + 3).min(n);
            let mut near: Vec<f32> = self.midi[lo..hi].iter().copied().filter(|m| *m > 0.0).collect();
            near.sort_by(f32::total_cmp);
            midi[i] = near[near.len() / 2];
        }
        let min_run = (min_run_secs / self.hop_secs).round() as usize;
        let mut i = 0;
        while i < n {
            if midi[i] > 0.0 {
                let start = i;
                while i < n && midi[i] > 0.0 {
                    i += 1;
                }
                if i - start < min_run {
                    midi[start..i].iter_mut().for_each(|m| *m = 0.0);
                }
            } else {
                i += 1;
            }
        }
        PitchTrack { hop_secs: self.hop_secs, offset_secs: self.offset_secs, midi, confidence: self.confidence.clone() }
    }
}

/// Default silence floor in linear RMS.
pub fn default_level_floor() -> f32 {
    10f32.powf(VOICED_FLOOR_DB / 20.0)
}

/// The quietest voice there is, in linear RMS: what counts as sung while
/// singing counts in the finished take.
const QUIETEST_VOICE: f32 = 0.0015;

/// The silence floor of a recording: relative to its singing, so that a
/// quiet one is not judged entirely unvoiced and bleed in a loud one is
/// ignored. The singing is as loud as its loudest second altogether, not as
/// its one loudest moment: that may be a knock against the microphone.
pub fn silence_floor(frames: &[PitchFrame], hop_secs: f64) -> f32 {
    let mut sung: Vec<f32> = frames.iter().filter(|f| f.f0 > 0.0 && f.confidence >= VOICED_CONFIDENCE).map(|f| f.rms).collect();
    sung.sort_by(|a, b| b.total_cmp(a));
    let second = ((1.0 / hop_secs) as usize).min(sung.len() / 2);
    QUIETEST_VOICE.max(sung.get(second).copied().unwrap_or_default() * 10f32.powf(-35.0 / 20.0))
}

/// Track the pitch of a whole mono signal.
pub fn track_pitch(mono: &[f32], sample_rate: u32, hop_secs: f64) -> Result<PitchTrack> {
    let mut stream = PitchStream::new(sample_rate, hop_secs)?;
    let mut frames = Vec::new();
    for block in mono.chunks(1 << 16) {
        stream.push(block, &mut frames);
    }
    let mut track = PitchTrack { hop_secs, offset_secs: stream.frame_time(0), ..Default::default() };
    let floor = silence_floor(&frames, hop_secs);
    for f in &frames {
        track.push_frame(f, floor);
    }
    Ok(track)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn tone(rate: u32, secs: f32, f: impl Fn(f32) -> f32, amp: f32) -> Vec<f32> {
        let mut phase = 0.0f32;
        (0..(rate as f32 * secs) as usize)
            .map(|i| {
                // Wrapped, so f32 rounding does not detune long test tones.
                phase = (phase + TAU * f(i as f32 / rate as f32) / rate as f32) % TAU;
                amp * phase.sin()
            })
            .collect()
    }

    fn noise(len: usize) -> Vec<f32> {
        let mut s = 22_222u32;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                s as f32 / u32::MAX as f32 - 0.5
            })
            .collect()
    }

    #[test]
    fn fresh_pitch_is_of_now_and_the_shared_one_as_it_was() {
        // Three semitones a second, an octave and a half up.
        for rate in [44_100u32, 48_000] {
            let at = |t: f32| 50.0 + 12.0 * t;
            let x = tone(rate, 1.5, |t| midi_to_hz(at(t)), 0.3);
            let age = |frames: &[PitchFrame], hop: f64, frame: usize| {
                let mut ages: Vec<f32> = frames.iter().enumerate().skip(20).filter(|(_, f)| f.confidence > 0.8)
                    .map(|(i, f)| (frame as f64 / rate as f64 + i as f64 * hop) as f32 - (hz_to_midi(f.f0) - 50.0) / 12.0).collect();
                assert!(ages.len() * 10 > (frames.len() - 20) * 9);
                ages.sort_by(f32::total_cmp);
                ages[ages.len() / 2] * 1000.0
            };
            let (mut fresh, mut frames) = (FreshPitch::new(rate).unwrap(), Vec::new());
            for block in x.chunks(441) { fresh.push(block, &mut frames); }
            let new = age(&frames, (rate as f64 * FreshPitch::HOP_SECS).round() / rate as f64, fresh.turned.len());
            assert!((new - FreshPitch::AGE_SECS as f32 * 1000.0).abs() < 3.0, "{new} ms");
            let (mut stream, mut frames) = (PitchStream::new(rate, HOP_SECS).unwrap(), Vec::new());
            stream.push(&x, &mut frames);
            let old = age(&frames, HOP_SECS, stream.detector.frame_len());
            assert!(old > 2.0 * new && old > 20.0, "{old} ms");
        }
    }

    #[test]
    fn fresh_pitch_does_not_leap_an_octave_for_a_moment() {
        // Every other period weaker for 15 ms, as in a creaking voice.
        let rate = 48_000u32;
        let x: Vec<f32> = (0..rate as usize).map(|i| {
            let turn = i as f64 * 200.0 / rate as f64;
            let creak = (0.5..0.515).contains(&(i as f64 / rate as f64)) && turn as u64 % 2 == 1;
            let shape = (1..=8).map(|h| (std::f64::consts::TAU * turn * h as f64).sin() / h as f64).sum::<f64>();
            (0.2 * shape * if creak { 0.45 } else { 1.0 }) as f32
        }).collect();
        let mut frames = Vec::new();
        FreshPitch::new(rate).unwrap().push(&x, &mut frames);
        let far = frames.iter().skip(4).filter(|f| f.confidence >= VOICED_CONFIDENCE && (hz_to_midi(f.f0) - hz_to_midi(200.0)).abs() > 3.0).count();
        assert_eq!(far, 0);
    }

    fn median_cents_error(track: &PitchTrack, expect_midi: f32) -> f32 {
        let mut errs: Vec<f32> = track.midi.iter().filter(|m| **m > 0.0).map(|m| (m - expect_midi) * 100.0).collect();
        errs.sort_by(f32::total_cmp);
        errs[errs.len() / 2]
    }

    #[test]
    fn steady_tones_are_within_a_few_cents_across_the_vocal_range() {
        for rate in [16_000, 44_100, 48_000] {
            for hz in [82.4f32, 110.0, 196.0, 261.63, 440.0, 659.25, 987.77] {
                let track = track_pitch(&tone(rate, 0.6, |_| hz, 0.4), rate, HOP_SECS).unwrap();
                assert!(track.voiced_frames() as f32 > 0.9 * track.len() as f32, "{hz} Hz @ {rate}: mostly voiced");
                let err = median_cents_error(&track, hz_to_midi(hz));
                assert!(err.abs() < 5.0, "{hz} Hz @ {rate}: {err:.1} cents off");
            }
        }
    }

    /// A voice-like tone: strong harmonics, weak fundamental. The answer is
    /// the fundamental, not the loudest partial.
    #[test]
    fn harmonic_rich_tone_reports_the_fundamental() {
        let rate = 44_100;
        let f0 = 147.0f32;
        let x: Vec<f32> = (0..rate as usize)
            .map(|i| {
                let t = i as f32 / rate as f32;
                0.05 * (TAU * f0 * t).sin() + 0.3 * (TAU * 2.0 * f0 * t).sin() + 0.25 * (TAU * 3.0 * f0 * t).sin()
                    + 0.1 * (TAU * 5.0 * f0 * t).sin()
            })
            .collect();
        let track = track_pitch(&x, rate, HOP_SECS).unwrap();
        assert!(median_cents_error(&track, hz_to_midi(f0)).abs() < 5.0);
    }

    #[test]
    fn vibrato_and_glides_are_followed() {
        let rate = 44_100;
        // 5.5 Hz vibrato, +/- 50 cents around A3.
        let x = tone(rate, 1.5, |t| 220.0 * 2f32.powf(0.5 / 12.0 * (TAU * 5.5 * t).sin()), 0.4);
        let track = track_pitch(&x, rate, HOP_SECS).unwrap();
        let voiced: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
        let (lo, hi) = voiced.iter().fold((f32::MAX, f32::MIN), |(l, h), m| (l.min(*m), h.max(*m)));
        assert!((hi - lo - 1.0).abs() < 0.2, "vibrato extent {:.2} semitones", hi - lo);
        // One octave glide up in a second: pitch at each moment within 30 cents.
        let x = tone(rate, 1.0, |t| 220.0 * 2f32.powf(t), 0.4);
        let track = track_pitch(&x, rate, HOP_SECS).unwrap();
        for (i, m) in track.midi.iter().enumerate().filter(|(_, m)| **m > 0.0) {
            let expect = hz_to_midi(220.0 * 2f32.powf(track.time(i) as f32));
            assert!((m - expect).abs() < 0.3, "glide at {:.2}s: {m:.2} vs {expect:.2}", track.time(i));
        }
    }

    #[test]
    fn noise_and_silence_are_unvoiced_not_a_made_up_note() {
        let rate = 44_100;
        let track = track_pitch(&noise(rate as usize), rate, HOP_SECS).unwrap();
        assert!(track.voiced_frames() * 20 < track.len(), "{} of {} noise frames voiced", track.voiced_frames(), track.len());
        let track = track_pitch(&vec![0.0; rate as usize], rate, HOP_SECS).unwrap();
        assert_eq!(track.voiced_frames(), 0);
        // A note, then silence: the silent part stays silent.
        let mut x = tone(rate, 0.5, |_| 330.0, 0.4);
        x.extend(std::iter::repeat(0.0).take(rate as usize / 2));
        let track = track_pitch(&x, rate, HOP_SECS).unwrap();
        assert!(track.at(0.25).is_some() && track.at(0.8).is_none());
    }

    #[test]
    fn a_quiet_singer_is_heard_and_a_knock_does_not_silence_the_rest() {
        let rate = 16_000;
        // Sung at -53 dBFS, as a microphone turned down records it.
        let quiet = tone(rate, 4.0, |_| 220.0, 0.0032);
        let voiced = |x: &[f32]| track_pitch(x, rate, HOP_SECS).unwrap().voiced_frames();
        assert!(voiced(&quiet) > 380, "{}", voiced(&quiet));
        // At -40 dBFS, and once a knock of a tenth of a second, 40 dB louder.
        let mut knocked = tone(rate, 4.0, |_| 220.0, 0.014);
        for (i, s) in knocked[8_000..9_600].iter_mut().enumerate() {
            *s += 0.95 * (i as f32 * 0.04).sin();
        }
        assert!(voiced(&knocked) > 360, "{}", voiced(&knocked));
        // What leaks into a loud take 40 dB under the voice still is not sung.
        let mut leaking = tone(rate, 4.0, |_| 220.0, 0.4);
        leaking[32_000..].iter_mut().for_each(|s| *s *= 0.01);
        assert!(voiced(&leaking) < 210, "{}", voiced(&leaking));
    }

    #[test]
    fn streaming_in_small_blocks_equals_offline() {
        let rate = 48_000;
        let x = tone(rate, 0.7, |t| 300.0 + 80.0 * t, 0.3);
        let mut whole = Vec::new();
        PitchStream::new(rate, HOP_SECS).unwrap().push(&x, &mut whole);
        let mut stream = PitchStream::new(rate, HOP_SECS).unwrap();
        let mut pieces = Vec::new();
        for block in x.chunks(441) {
            stream.push(block, &mut pieces);
        }
        assert_eq!(whole, pieces);
        assert_eq!(stream.frames_emitted() as usize, whole.len());
    }

    #[test]
    fn cleaning_removes_blips_and_single_frame_jumps() {
        let mut track = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, ..Default::default() };
        let mut midi = vec![0.0; 10];
        midi.extend(vec![60.0; 30]);
        midi[25] = 72.0; // octave glitch
        midi.extend(vec![0.0; 10]);
        midi.extend(vec![64.0; 3]); // 30 ms blip
        midi.extend(vec![0.0; 10]);
        track.confidence = vec![1.0; midi.len()];
        track.midi = midi;
        let clean = track.cleaned(0.08);
        assert_eq!(clean.midi[25], 60.0);
        assert_eq!(clean.voiced_frames(), 30);
    }
}

#[cfg(test)]
mod speed {
    use super::*;

    /// Not a pass/fail benchmark: prints how long a 4-minute analysis takes
    /// so a slowdown is visible in the test log.
    #[test]
    fn whole_song_analysis_time() {
        let rate = 44_100u32;
        let x: Vec<f32> = (0..rate as usize * 240).map(|i| 0.3 * (i as f32 * 0.0313).sin() + 0.1 * (i as f32 * 0.094).sin()).collect();
        let started = std::time::Instant::now();
        let track = track_pitch(&x, rate, HOP_SECS).unwrap();
        println!("pitch-tracked 240 s ({} frames) in {:.2} s", track.len(), started.elapsed().as_secs_f64());
        assert!(track.voiced_frames() > track.len() * 9 / 10);
    }
}

#[test]
fn detects_weak_fundamental_under_strong_second_harmonic() {
    for rate in [16000, 44100, 48000] {
        let signal: Vec<f32> = (0..rate).map(|i| {
            let phase = std::f32::consts::TAU * 196.0 * i as f32 / rate as f32;
            0.06 * phase.sin() + 0.40 * (2.0 * phase).sin()
        }).collect();
        let pitch = track_pitch(&signal, rate, HOP_SECS).unwrap();
        assert!(pitch.midi.iter().filter(|m| (**m - 55.0).abs() < 0.1).count() > 90, "{rate} Hz");
    }
}
