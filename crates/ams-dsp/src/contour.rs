//! The pitch curve of a finished recording, found over the whole of it.
//!
//! [`crate::pitch`] decides every hundredth of a second on its own, which
//! is right for a live display. On a separated voice it goes wrong in ways
//! that only show in context: where a harmony, a reverb tail or a leaked
//! instrument sounds with the lead, their common period (an octave, a
//! twelfth or two octaves below the note sung) fits as well as the true
//! one, and for a few frames it is taken.
//!
//! Here every frame keeps several possible periods. Each is weighed by how
//! well the signal repeats, and by whether the spectrum has the harmonics
//! such a note would have; the curve is then the path through all frames
//! that explains them best with the fewest jumps, including where nobody
//! sings. Offline only: the path is known once the recording has ended.

use crate::pitch::{hz_to_midi, LowPass, PitchDetector, PitchTrack, BAND_LIMIT_HZ, F0_MAX, F0_MIN};
use ams_core::{Error, Result};
use realfft::num_complex::Complex32;
use realfft::{RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// Possible periods kept per frame.
const CHOICES: usize = 8;
/// A period that repeats worse than this is no candidate.
const WORST_PERIOD: f32 = 0.7;
/// The highest note followed: a sixth above the live range. Without it the
/// period of a very high note is not on offer, and a multiple of it wins.
const HIGHEST_HZ: f32 = 1_600.0;
/// A period shorter than that which repeats this well, and hardly worse than
/// any longer one, is a note above it.
const SURELY: f32 = 0.15;
const HARDLY_WORSE: f32 = 0.05;
/// A period still improving at the long end of the search counts as the
/// lowest note when it repeats at least this well.
const AT_THE_END: f32 = 0.15;
/// Harmonics looked at, how much each counts against the one below it, and
/// where the voice's spectrum is no longer worth asking.
const HARMONICS: usize = 12;
const DECAY: f32 = 0.86;
const HIGHEST_HARMONIC_HZ: f32 = 4_500.0;
/// Length of the spectrum's window.
const SPECTRUM_SECS: f64 = 0.093;

// The costs of the path, in units of the normalised difference function (0
// for a perfectly periodic frame, 1 for noise).
const HARMONIC_GAIN: f32 = 0.35;
const LONG_PERIOD: f32 = 0.02;
/// A note whose harmonics are nearly all multiples of 2 or of 3 is a note
/// an octave or a twelfth higher.
const SPARSE_BELOW: f32 = 0.6;
const SPARSE: f32 = 0.5;
const UNSUNG: f32 = 0.33 - 0.55 * HARMONIC_GAIN;
const START_OR_STOP: f32 = 0.2;
const PER_SEMITONE: f32 = 0.1;
const JUMP: f32 = 0.5;
/// Moves up to this are vibrato and glides, and free.
const FREE_SEMITONES: f32 = 0.3;
const TOO_QUIET: f32 = 5.0;
/// A stretch of singing that is hardly cheaper than another reading of it
/// (other notes, or nobody singing) is none.
const HARDLY: f32 = 0.25;
/// How the lead over the next best reading becomes a confidence: from
/// `UNDECIDED` where there is none towards 1, most of the way in `CLEAR`.
const UNDECIDED: f32 = 0.6;
const CLEAR: f32 = 0.2;

#[derive(Clone, Copy, Default)]
struct Choice {
    midi: f32,
    confidence: f32,
    cost: f32,
}

/// The curve of a whole recording.
pub struct Contour {
    /// `confidence` tells how sure the note is: how much worse the best
    /// other reading of the recording would be, up to 1. Where nobody sings
    /// it is the periodicity.
    pub track: PitchTrack,
    /// How well the signal repeats at the note, 1 for a clean tone: what
    /// the frame by frame tracker calls confidence. A note under a harmony
    /// is no less certain for repeating badly.
    pub periodicity: Vec<f32>,
    /// The level (RMS) of every frame.
    pub levels: Vec<f32>,
}

struct Frame {
    choices: [Choice; CHOICES],
    count: usize,
    rms: f32,
    /// Of the best period, sung or not.
    confidence: f32,
}

/// Collects the frames of a recording pushed in blocks of any size.
pub struct ContourTracker {
    detector: PitchDetector,
    rate: f32,
    hop: usize,
    hop_secs: f64,
    band: [LowPass; 2],
    /// The recording and its band-limited copy, from `start` on.
    plain: Vec<f32>,
    limited: Vec<f32>,
    /// Position of `plain[0]`; it begins half a window before the audio.
    lead: usize,
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    block: Vec<f32>,
    spectrum: Vec<Complex32>,
    frames: Vec<Frame>,
}

impl ContourTracker {
    pub fn new(rate: u32, hop_secs: f64) -> Result<Self> {
        let hop = (rate as f64 * hop_secs).round() as usize;
        if hop == 0 {
            return Err(Error::Invalid("hop is shorter than one sample".into()));
        }
        let detector = PitchDetector::new(rate)?;
        let len = (rate as f64 * SPECTRUM_SECS).round() as usize;
        let size = (2 * len).next_power_of_two();
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(size);
        // The spectrum is centred on the block the period is searched in.
        let lead = (len / 2).saturating_sub(detector.frame_len() / 2);
        Ok(ContourTracker {
            rate: rate as f32,
            hop,
            // The step in whole samples, which is not always the one asked for.
            hop_secs: hop as f64 / rate as f64,
            band: [LowPass::new(rate, BAND_LIMIT_HZ, 0.541_196_1), LowPass::new(rate, BAND_LIMIT_HZ, 1.306_563)],
            plain: vec![0.0; lead],
            limited: vec![0.0; lead],
            lead,
            window: (0..len).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / len as f32).cos()).collect(),
            block: vec![0.0; size],
            spectrum: fft.make_output_vec(),
            fft,
            frames: Vec::new(),
            detector,
        })
    }

    pub fn push(&mut self, mono: &[f32]) {
        // One invalid sample would stay in the filter for good.
        let from = self.plain.len();
        self.plain.extend(mono.iter().map(|s| if s.is_finite() { *s } else { 0.0 }));
        // Nothing above the band limit to remove at a very low rate.
        let limit = self.rate > 4.0 * BAND_LIMIT_HZ;
        let [first, second] = &mut self.band;
        self.limited.extend(self.plain[from..].iter().map(|s| if limit { second.run(first.run(*s)) } else { *s }));
        self.take_frames();
    }

    fn take_frames(&mut self) {
        let need = self.lead + self.detector.frame_len();
        let whole = need.max(self.window.len());
        let mut start = 0;
        while self.plain.len() - start >= whole {
            let frame = self.frame(start);
            self.frames.push(frame);
            start += self.hop;
        }
        self.plain.drain(..start);
        self.limited.drain(..start);
    }

    fn frame(&mut self, start: usize) -> Frame {
        let from = start + self.lead;
        let found = self.detector.detect(&self.limited[from..from + self.detector.frame_len()]);
        let mut frame = Frame { choices: Default::default(), count: 0, rms: found.rms, confidence: found.confidence };
        if found.f0 <= 0.0 {
            return frame;
        }
        // Every dip of the difference function is a possible period.
        let (shortest, longest) = ((self.rate / HIGHEST_HZ).floor() as usize, (self.rate / F0_MIN).ceil() as usize);
        let d = self.detector.difference();
        let dip = |tau: usize| {
            let (a, b, c) = (d[tau - 1], d[tau], d[tau + 1]);
            if b >= WORST_PERIOD || b > a || (b >= c && (tau < longest || b >= AT_THE_END)) {
                return None;
            }
            let bend = a - 2.0 * b + c;
            let shift = if bend.abs() > 1e-9 { (0.5 * (a - c) / bend).clamp(-1.0, 1.0) } else { 0.0 };
            Some((self.rate / (tau as f32 + shift), b))
        };
        let mut dips: Vec<(f32, f32)> = (shortest.max(2)..=longest).filter_map(dip).collect();
        // A note above the range is taken an octave lower. Left to itself
        // the multiple wins that happens to fall on a whole sample, a fifth
        // of the pitch or a seventh: another note.
        let best = |dips: &[(f32, f32)]| dips.iter().copied().min_by(|x, y| x.1.total_cmp(&y.1));
        let above: Vec<(f32, f32)> = (2..shortest.max(2)).filter_map(dip).collect();
        if let Some((hz, depth)) = best(&above).filter(|(_, b)| *b < SURELY && best(&dips).is_none_or(|low| *b <= low.1 + HARDLY_WORSE)) {
            dips = vec![(hz / 2.0, depth)];
        }
        if dips.is_empty() {
            return frame;
        }

        let len = self.window.len();
        for ((b, s), w) in self.block.iter_mut().zip(&self.plain[start..start + len]).zip(&self.window) {
            *b = s * w;
        }
        self.block[len..].fill(0.0);
        if self.fft.process(&mut self.block, &mut self.spectrum).is_err() {
            return frame;
        }
        let peak = self.spectrum.iter().map(|c| c.norm_sqr()).fold(1e-18f32, f32::max);
        // All are weighed before the best are kept: a steady high note fits
        // dozens of its multiples, some of them better than itself because
        // they fall on whole samples.
        let mut weighed: Vec<Choice> = dips.into_iter().map(|(hz, dip)| {
            let (rich, sparse) = self.harmonics(hz, peak);
            Choice {
                midi: hz_to_midi(hz),
                confidence: (1.0 - dip).clamp(0.0, 1.0),
                cost: dip - HARMONIC_GAIN * rich + LONG_PERIOD * (F0_MAX / hz).log2().max(0.0) + SPARSE * (SPARSE_BELOW - sparse).max(0.0),
            }
        }).collect();
        weighed.sort_by(|x, y| x.cost.total_cmp(&y.cost));
        frame.count = weighed.len().min(CHOICES);
        frame.choices[..frame.count].copy_from_slice(&weighed[..frame.count]);
        frame
    }

    /// What the spectrum says about a note at `hz`: how much stands on its
    /// harmonics rather than half way between them, and how strong the
    /// harmonics are that a note 2 or 3 times higher would not have,
    /// relative to those it would.
    fn harmonics(&self, hz: f32, peak: f32) -> (f32, f32) {
        let per_hz = self.block.len() as f32 / self.rate;
        let level = |at: f32| {
            let bin = (at * per_hz).round() as usize;
            let near = &self.spectrum[bin.saturating_sub(1).min(self.spectrum.len() - 1)..(bin + 2).min(self.spectrum.len())];
            // Magnitude to the power 0.6: quiet harmonics count too.
            (near.iter().map(|c| c.norm_sqr()).fold(0.0, f32::max) / peak).powf(0.3)
        };
        let (mut rich, mut weights) = (0.0f32, 0.0f32);
        // For the multiples of 2 and of 3: (others, their weight), (multiples, their weight).
        let mut split = [[(0.0f32, 0.0f32); 2]; 2];
        let mut weight = 1.0f32;
        for h in 1..=HARMONICS {
            let at = h as f32 * hz;
            if at >= HIGHEST_HARMONIC_HZ {
                break;
            }
            let on = level(at) * weight;
            rich += on - 0.9 * level(at - 0.5 * hz) * weight;
            weights += weight;
            for (k, parts) in [2, 3].into_iter().zip(&mut split) {
                let part = &mut parts[usize::from(h % k == 0)];
                part.0 += on;
                part.1 += weight;
            }
            weight *= DECAY;
        }
        let sparse = split.iter().filter(|[_, multiples]| multiples.1 > 0.0)
            .map(|[others, multiples]| (others.0 / others.1) / (multiples.0 / multiples.1 + 1e-6))
            .fold(f32::MAX, f32::min);
        (rich / weights.max(1e-9).sqrt(), sparse)
    }

    /// The curve. `floor` is asked for the level under which nobody sings,
    /// given the level of every frame.
    pub fn finish(mut self, floor: impl FnOnce(&[f32]) -> f32) -> Contour {
        // The last frames, whose spectrum reaches past the end.
        let missing = self.window.len().saturating_sub(self.lead + self.detector.frame_len());
        self.plain.extend(std::iter::repeat(0.0).take(missing));
        self.limited.extend(std::iter::repeat(0.0).take(missing));
        self.take_frames();
        let levels: Vec<f32> = self.frames.iter().map(|f| f.rms).collect();
        let floor = floor(&levels);
        let mut periodicity: Vec<f32> = self.frames.iter().map(|f| f.confidence).collect();
        let mut track = PitchTrack {
            hop_secs: self.hop_secs,
            offset_secs: self.detector.frame_len() as f64 / 2.0 / self.rate as f64,
            midi: vec![0.0; self.frames.len()],
            confidence: periodicity.clone(),
        };
        let path = best_path(&self.frames, floor);
        let mut start = 0;
        for run in path.chunk_by(|a, b| a.is_some() == b.is_some()) {
            let lead: f32 = run.iter().flatten().map(|step| step.lead).sum();
            if lead > HARDLY * run.len() as f32 {
                for (i, step) in (start..).zip(run.iter().flatten()) {
                    let choice = &self.frames[i].choices[step.choice];
                    track.midi[i] = choice.midi;
                    track.confidence[i] = 1.0 - (1.0 - UNDECIDED) * (-step.lead / CLEAR).exp();
                    periodicity[i] = choice.confidence;
                }
            }
            start += run.len();
        }
        Contour { track, periodicity, levels }
    }
}

/// What the path sings at one frame.
#[derive(Clone, Copy)]
struct Step {
    choice: usize,
    /// How much more the cheapest path costs that sings another note there,
    /// or none.
    lead: f32,
}

/// The states of a frame: its choices, then not singing.
const SILENT: usize = CHOICES;
type Costs = [f32; CHOICES + 1];

impl Frame {
    /// The cost of being in each state.
    fn costs(&self, floor: f32) -> Costs {
        let mut costs = [f32::INFINITY; CHOICES + 1];
        for (cost, choice) in costs.iter_mut().zip(&self.choices[..self.count]) {
            *cost = choice.cost;
        }
        costs[SILENT] = if self.rms < floor { -TOO_QUIET } else { UNSUNG };
        costs
    }
}

/// The cost of going from one state to another, the same either way.
fn change(a: &Frame, from: usize, b: &Frame, to: usize) -> f32 {
    match (from == SILENT, to == SILENT) {
        (true, true) => 0.0,
        (false, false) => {
            let step = (a.choices[from].midi - b.choices[to].midi).abs();
            if step > FREE_SEMITONES { (PER_SEMITONE * step).min(JUMP) } else { 0.0 }
        }
        _ => START_OR_STOP,
    }
}

/// The cheapest cost of each state of `b`, coming from the states of `a`.
/// Only differences count; they are kept small over a long song.
fn through(a: &Frame, costs: &Costs, b: &Frame) -> Costs {
    let mut next = [f32::INFINITY; CHOICES + 1];
    for to in (0..b.count).chain([SILENT]) {
        next[to] = (0..a.count).chain([SILENT]).map(|from| costs[from] + change(a, from, b, to)).fold(f32::INFINITY, f32::min);
    }
    let least = next.iter().copied().fold(f32::INFINITY, f32::min);
    next.map(|c| c - least)
}

fn sum(a: &Costs, b: &Costs) -> Costs {
    std::array::from_fn(|i| a[i] + b[i])
}

fn cheapest(costs: &Costs) -> usize {
    (0..=SILENT).min_by(|a, b| costs[*a].total_cmp(&costs[*b])).unwrap_or(SILENT)
}

/// The cheapest way through all frames: a step each, or `None` for not
/// singing.
fn best_path(frames: &[Frame], floor: f32) -> Vec<Option<Step>> {
    // From the end: what the rest of the way costs from each state.
    let mut ahead = vec![[0.0f32; CHOICES + 1]; frames.len()];
    for i in (1..frames.len()).rev() {
        ahead[i - 1] = through(&frames[i], &sum(&ahead[i], &frames[i].costs(floor)), &frames[i - 1]);
    }
    // From the start: what it costs to get to each state, so that both
    // together are the cost of the cheapest path through it.
    let mut state = SILENT;
    let mut behind: Costs = [START_OR_STOP; CHOICES + 1];
    behind[SILENT] = 0.0;
    let mut path = Vec::with_capacity(frames.len());
    for (i, frame) in frames.iter().enumerate() {
        let own = frame.costs(floor);
        let onward = sum(&own, &ahead[i]);
        if i > 0 {
            behind = through(&frames[i - 1], &behind, frame);
            let last = state;
            state = cheapest(&std::array::from_fn(|to| {
                if onward[to].is_finite() { onward[to] + change(&frames[i - 1], last, frame, to) } else { f32::INFINITY }
            }));
        } else {
            state = cheapest(&sum(&behind, &onward));
        }
        let total = sum(&behind, &onward);
        path.push((state != SILENT).then(|| {
            let midi = |s: usize| frame.choices[s].midi;
            let other = (0..frame.count).filter(|s| (midi(*s) - midi(state)).abs() > 0.5).chain([SILENT])
                .map(|s| total[s]).fold(f32::INFINITY, f32::min);
            Step { choice: state, lead: (other - total[state]).max(0.0) }
        }));
        behind = sum(&behind, &own);
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pitch::{track_pitch, HOP_SECS};
    use std::f64::consts::TAU;

    /// A voice-like tone: harmonics falling by a third each.
    fn voice(t: f64, hz: f64) -> f64 {
        (1..=12).map(|h| 0.67f64.powi(h - 1) * (TAU * hz * h as f64 * t + (h * h) as f64).sin()).sum::<f64>() * 0.15
    }

    fn curve(mono: &[f32], rate: u32, block: usize) -> PitchTrack {
        let mut tracker = ContourTracker::new(rate, HOP_SECS).unwrap();
        mono.chunks(block).for_each(|b| tracker.push(b));
        tracker.finish(|levels| levels.iter().copied().fold(0.0, f32::max) * 0.02).track
    }

    fn near(track: &PitchTrack, from: f64, to: f64, midi: f64) -> f64 {
        let inside: Vec<_> = (0..track.len()).filter(|&i| track.time(i) >= from && track.time(i) < to).collect();
        inside.iter().filter(|&&i| (track.midi[i] as f64 - midi).abs() < 0.3).count() as f64 / inside.len() as f64
    }

    fn midi(hz: f64) -> f64 {
        hz_to_midi(hz as f32) as f64
    }

    /// Lead and a quieter second voice repeat together once in their common
    /// period, far below either. Frame by frame that period is taken.
    #[test]
    fn a_second_voice_does_not_pull_the_curve_below_the_lead() {
        for rate in [44_100u32, 48_000] {
            for (lead, second) in [(330.0, 247.5), (330.0, 412.5), (440.0, 293.33), (262.0, 327.5)] {
                let mono: Vec<f32> = (0..rate as usize * 2).map(|i| {
                    let t = i as f64 / rate as f64;
                    (voice(t, lead) + 0.4 * voice(t, second)) as f32
                }).collect();
                let single = near(&track_pitch(&mono, rate, HOP_SECS).unwrap(), 0.1, 1.9, midi(lead));
                let whole = near(&curve(&mono, rate, 4096), 0.1, 1.9, midi(lead));
                println!("{rate} Hz, lead {lead} with {second}: right {:.0} % (frame by frame {:.0} %)", whole * 100.0, single * 100.0);
                assert!(whole > 0.95, "lead {lead} with {second} at {rate} Hz: {whole}");
            }
        }
    }

    #[test]
    fn notes_glides_and_rests_are_kept_at_any_block_size() {
        let rate = 44_100u32;
        let mut phase = 0.0f64;
        let mut noise = 1u32;
        let mono: Vec<f32> = (0..rate as usize * 4).map(|i| {
            let t = i as f64 / rate as f64;
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let hiss = (noise as f64 / u32::MAX as f64 - 0.5) * 0.02;
            // A low note, a rest with only hiss, an octave glide, a jump.
            let hz = if t < 1.0 { 98.0 } else if t < 3.0 { 220.0 * 2f64.powf((t - 1.5).clamp(0.0, 1.0)) } else { 660.0 };
            phase += hz / rate as f64;
            let sung = !(1.0..1.5).contains(&t);
            (voice(phase, 1.0) * f64::from(u8::from(sung)) + hiss) as f32
        }).collect();
        let track = curve(&mono, rate, 1 << 16);
        assert_eq!(track, curve(&mono, rate, 441), "the block size must not matter");
        assert!(near(&track, 0.05, 0.95, midi(98.0)) > 0.97);
        assert!(near(&track, 3.05, 3.9, midi(660.0)) > 0.97);
        assert!((0..track.len()).filter(|&i| (1.05..1.45).contains(&track.time(i))).all(|i| track.midi[i] == 0.0));
        for i in (0..track.len()).filter(|&i| (1.6..2.4).contains(&track.time(i))) {
            let expect = midi(220.0 * 2f64.powf(track.time(i) - 1.5));
            assert!((track.midi[i] as f64 - expect).abs() < 0.3, "{:.2} s: {} for {expect:.2}", track.time(i), track.midi[i]);
        }
    }

    /// Above the live range the period itself has to be on offer, or a fifth
    /// of the pitch is found: another note name, not just another octave.
    #[test]
    fn the_highest_and_the_lowest_notes_are_followed() {
        for rate in [44_100u32, 48_000] {
            for hz in [64.2, 65.5, 1100.0, 1200.0, 1300.0, 1500.0] {
                let mono: Vec<f32> = (0..rate as usize).map(|i| voice(i as f64 / rate as f64, hz) as f32).collect();
                let right = near(&curve(&mono, rate, 4096), 0.1, 0.9, midi(hz));
                assert!(right > 0.95, "{hz} Hz at {rate} Hz: {right}");
            }
            // Whistled notes above it: an octave low, but never another note.
            for hz in [1700.0, 1864.7, 2093.0, 2217.5, 2400.0] {
                let mono: Vec<f32> = (0..rate as usize).map(|i| voice(i as f64 / rate as f64, hz) as f32).collect();
                let track = curve(&mono, rate, 4096);
                println!("{hz} Hz at {rate} Hz: {:.1}, an octave low {:.1}", track.at(0.5).unwrap_or(0.0), midi(hz / 2.0));
                let right = near(&track, 0.1, 0.9, midi(hz / 2.0));
                assert!(right > 0.95, "{hz} Hz at {rate} Hz: {right}");
            }
        }
    }

    /// A second voice makes the signal repeat badly without making the lead
    /// less certain; a tone sunk in noise is uncertain.
    #[test]
    fn confidence_is_about_the_note_not_the_waveform() {
        let rate = 44_100u32;
        let mut noise = 1u32;
        let mono: Vec<f32> = (0..rate as usize * 2).map(|i| {
            let t = i as f64 / rate as f64;
            (voice(t, 440.0) + 0.5 * voice(t, 349.2)) as f32
        }).collect();
        let hidden: Vec<f32> = (0..rate as usize * 2).map(|i| {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            (0.1 * voice(i as f64 / rate as f64, 440.0)) as f32 + (noise as f32 / u32::MAX as f32 - 0.5) * 0.16
        }).collect();
        let sure = |mono: &[f32]| {
            let mut tracker = ContourTracker::new(rate, HOP_SECS).unwrap();
            tracker.push(mono);
            let Contour { track, periodicity, .. } = tracker.finish(|_| 0.0);
            let right: Vec<usize> = (10..track.len() - 10).filter(|&i| (track.midi[i] as f64 - midi(440.0)).abs() < 0.3).collect();
            let share = |of: &[f32]| right.iter().filter(|&&i| of[i] >= 0.8).count() as f64 / right.len().max(1) as f64;
            (right.len() as f64 / track.len() as f64, share(&track.confidence), share(&periodicity))
        };
        let (found, confident, periodic) = sure(&mono);
        println!("under a second voice: {found:.2} found, {confident:.2} confident, {periodic:.2} periodic");
        assert!(found > 0.85 && confident > 0.95 && periodic < 0.5);
        let (found, confident, _) = sure(&hidden);
        println!("in noise: {found:.2} found, {confident:.2} confident");
        assert!(found * confident < 0.5);
    }

    #[test]
    fn invalid_samples_do_not_end_the_curve() {
        let rate = 44_100u32;
        for bad in [f32::NAN, f32::INFINITY] {
            let mut mono: Vec<f32> = (0..rate as usize * 2).map(|i| voice(i as f64 / rate as f64, 220.0) as f32).collect();
            mono[rate as usize / 2] = bad;
            let track = curve(&mono, rate, 4096);
            assert!(near(&track, 0.7, 1.9, midi(220.0)) > 0.97, "{bad}");
            assert!(track.midi.iter().chain(&track.confidence).all(|v| v.is_finite()));
        }
    }

    /// 10 ms are 220.5 samples at 22.05 kHz: the step is the one taken, or
    /// the curve would be over a second off at the end of a long song.
    #[test]
    fn times_hold_at_any_rate() {
        for rate in [11_025u32, 22_050, 44_100, 48_000] {
            let turn = 30.0;
            let mono: Vec<f32> = (0..rate as usize * 32).map(|i| {
                let t = i as f64 / rate as f64;
                if t < turn { 0.0 } else { voice(t, 220.0) as f32 }
            }).collect();
            let track = curve(&mono, rate, 1 << 16);
            let start = track.time(track.midi.iter().position(|m| *m > 0.0).unwrap());
            assert!((start - turn).abs() < 0.03, "{rate} Hz: starts at {start:.3} s");
        }
    }

    #[test]
    fn nothing_in_nothing_out() {
        for mono in [vec![], vec![0.0f32; 100], vec![0.0; 44_100]] {
            assert_eq!(curve(&mono, 44_100, 4096).voiced_frames(), 0);
        }
    }

    /// Prints the time a four-minute song takes, so a slowdown shows.
    #[test]
    fn whole_song_time() {
        let rate = 44_100u32;
        let mono: Vec<f32> = (0..rate as usize * 240).map(|i| voice(i as f64 / rate as f64, 220.0) as f32).collect();
        let started = std::time::Instant::now();
        let track = curve(&mono, rate, 1 << 16);
        println!("curve of 240 s ({} frames) in {:.2} s", track.len(), started.elapsed().as_secs_f64());
        assert!(track.voiced_frames() > track.len() * 9 / 10);
    }
}
