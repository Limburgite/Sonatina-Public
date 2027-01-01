//! Steady background noise taken out of a recorded voice: a fan, air
//! conditioning, a computer's hum, mains hum, the hiss of a cheap
//! microphone.
//!
//! The noise is learnt from the take itself, in the moments nobody is
//! singing: where the pitch tracker heard no voice, a little away from any
//! sung note (so the breaths and consonants next to the words are not taken
//! for noise), not where it is silent (the digital silence or dither around
//! a stem exported from a recording program, a muted microphone: that is
//! not the noise heard under the voice), and only the quieter of those
//! moments (a cough or a chair is not steady noise). Its spectrum, bin by
//! bin, is what is taken out.
//!
//! The take is cut into short overlapping frames (about 43 ms, three
//! quarters overlapping) and each frequency bin is turned down by a Wiener
//! gain on a "decision-directed" estimate of how far the voice stands above
//! the noise there (Ephraim and Malah, 1984). That estimate is smoothed over
//! time, so the random flicker of noise does not become a flicker of gains,
//! which is what makes the twittering "musical noise" of plain spectral
//! subtraction. Three more things keep the result natural:
//!
//! - no bin is turned down by more than the amount asked for (the floor),
//!   so what is left of the noise is the same noise, quieter;
//! - where nothing but noise is heard, every bin gets the floor, so a pause
//!   holds an evenly quieter room rather than a sieve of it;
//! - a gain falls by at most 1.5 dB from one frame to the next, so the end
//!   of a note fades the way it was sung.
//!
//! Noise that comes and goes (traffic, a dog, a backing track from
//! loudspeakers) is not steady and is not what this is for.

use crate::pitch::{track_pitch, PitchTrack, HOP_SECS};

/// Bands of the noise spectrum in the report: thirds of an octave, the
/// first centred on 40 Hz (see [`band_hz`]).
pub const BANDS: usize = 28;
/// Least pause (seconds without singing) the noise can be learnt from.
pub const MIN_PAUSE_SECS: f32 = 0.25;
/// Pauses quieter than this (dBFS RMS) have nothing worth taking out.
pub const SILENT_DB: f32 = -100.0;
/// Moments of pause more than this far (dB) below the loud singing are
/// silence rather than noise: digital zeros, the dither of a 16-bit file
/// (about -98 dBFS), a gate that has shut. On the vocal chain's scale,
/// where the loud singing is brought to -16 dBFS, that is -90 dBFS.
pub const SILENCE_BELOW_SINGING_DB: f32 = 74.0;
/// Most and least reduction asked for that is honoured, dB.
pub const MAX_REDUCTION_DB: f32 = 40.0;
pub const MIN_REDUCTION_DB: f32 = 1.0;

/// Singing heard within this many seconds of a frame keeps the frame out
/// of the noise estimate: breaths, consonants and note tails sit there.
const GUARD_SECS: f64 = 0.15;
/// Of the frames without singing, those more than this far (dB) above the
/// quietest fifth are not steady noise.
const STEADY_DB: f32 = 10.0;
/// The noise spectrum is learnt from at most this many frames, spread over
/// the whole take.
const PROFILE_FRAMES: usize = 400;
/// Weight of the previous frame in the decision-directed estimate.
const ALPHA: f32 = 0.98;
/// Least a-priori signal-to-noise ratio (-25 dB).
const XI_MIN: f32 = 0.003_162;
/// How far a gain may fall from one frame to the next (-1.5 dB).
const RELEASE: f32 = 0.841_395;
/// A frame whose power is less than this many times the noise's (in the
/// voice's range) is noise only; more than `VOICE_SNR` is certainly not.
const NOISE_SNR: f32 = 1.5;
const VOICE_SNR: f32 = 4.0;

/// Centre of report band `band`, Hz.
pub fn band_hz(band: usize) -> f32 {
    40.0 * 2f32.powf(band as f32 / 3.0)
}

/// What noise reduction did with a take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcome {
    /// The noise was learnt and turned down.
    #[default]
    Reduced,
    /// Less than [`MIN_PAUSE_SECS`] of the take is without singing (or
    /// without singing and not silent): there is nothing to learn the
    /// noise from, and the take is left as it is.
    TooLittlePause,
    /// There are pauses, but they are silent (see [`SILENT_DB`] and
    /// [`SILENCE_BELOW_SINGING_DB`]): nothing to take out, and the take is
    /// left as it is.
    NothingToRemove,
}

/// What noise reduction measured and did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DenoiseReport {
    pub outcome: Outcome,
    /// Seconds of pause the noise was learnt from; when the pauses were
    /// silent, how many seconds of silent pause there were.
    pub pause_secs: f32,
    /// Level of those pauses before and after, dBFS RMS: the noise floor
    /// the singer hears between phrases. `None` when there were no pauses
    /// at all; the same twice when the take was left alone.
    pub before_db: Option<f32>,
    pub after_db: Option<f32>,
    /// Spectrum of the pauses before and after, as the power in each third
    /// of an octave (centres [`band_hz`]), dBFS. Minus infinity where there
    /// is nothing (above the take's Nyquist frequency, or silence).
    pub bands_before: [f32; BANDS],
    pub bands_after: [f32; BANDS],
}

impl DenoiseReport {
    /// The same report for the take turned up by `db` afterwards (the
    /// chain's level calibration), so that its levels compare with the rest.
    pub fn shifted(mut self, db: f32) -> Self {
        let up = |v: &mut f32| {
            if v.is_finite() {
                *v += db;
            }
        };
        self.before_db.iter_mut().chain(self.after_db.iter_mut()).for_each(up);
        self.bands_before.iter_mut().chain(self.bands_after.iter_mut()).for_each(up);
        self
    }

    /// How much quieter the pauses became, dB (positive), when both
    /// levels are known and not silence.
    pub fn reduction_db(&self) -> Option<f32> {
        let (before, after) = (self.before_db?, self.after_db?);
        (before.is_finite() && after.is_finite()).then(|| before - after)
    }
}

fn to_db(power: f64) -> f32 {
    if power > 0.0 {
        (10.0 * power.log10()) as f32
    } else {
        f32::NEG_INFINITY
    }
}

/// Frame length: a power of two near 43 ms.
fn frame_size(rate: u32) -> usize {
    let wanted = (rate as f32 * 0.043).max(64.0);
    (1usize << wanted.log2().round() as u32).clamp(256, 8192)
}

/// Turn the steady noise in `x` (mono, at `rate`) down by up to
/// `reduction_db`, in place. `singing` is the pitch of `x` on its own
/// clock (time 0 = its first sample), which says where the pauses are;
/// without it the pitch is tracked here.
pub fn denoise(x: &mut [f32], rate: u32, reduction_db: f32, singing: Option<&PitchTrack>) -> DenoiseReport {
    let (report, clean) = denoise_part(x, 0..x.len(), rate, reduction_db, singing);
    if let Some(clean) = clean {
        x.copy_from_slice(&clean);
    }
    report
}

/// What [`denoise`] makes of `part` of `x`, with the noise learnt from all
/// of it; `None` when it leaves the take as it is. What is left of the
/// pauses is only measured when the part is all of the take.
pub(crate) fn denoise_part(x: &[f32], part: std::ops::Range<usize>, rate: u32, reduction_db: f32, singing: Option<&PitchTrack>) -> (DenoiseReport, Option<Vec<f32>>) {
    let n = x.len();
    let size = frame_size(rate.max(1));
    let hop = size / 4;
    let bins = size / 2 + 1;
    let mut report = DenoiseReport { bands_before: [f32::NEG_INFINITY; BANDS], bands_after: [f32::NEG_INFINITY; BANDS], ..Default::default() };
    if n < size * 2 || rate == 0 {
        report.outcome = Outcome::TooLittlePause;
        return (report, None);
    }
    let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos()).collect();
    let window_power: f32 = window.iter().map(|w| w * w).sum();
    // Every sample lies under four frames; their squared windows add up to
    // this, whichever sample it is.
    let overlap: f32 = (0..size).step_by(hop).map(|i| window[i] * window[i]).sum();
    let pad = size - hop;
    let count = (n + pad) / hop + 1;
    let start = |f: usize| (f * hop) as i64 - pad as i64;
    let inside = |f: usize| start(f) >= 0 && start(f) as usize + size <= n;

    // Where the singing is.
    let tracked;
    let pitch = match singing {
        Some(p) => Some(p),
        None => {
            tracked = track_pitch(x, rate, HOP_SECS).ok();
            tracked.as_ref()
        }
    };
    let near = near_singing(pitch, count, hop, size, pad, rate);

    // The pauses: frames well inside the take, away from singing, not
    // silent, and not much louder than the quietest of them. (Silence is
    // left out before the quietest are chosen: a stem padded with digital
    // silence would otherwise have its noise judged against nothing.)
    let energy = |signal: &[f32], f: usize| -> f32 {
        let s = start(f) as usize;
        signal[s..s + size].iter().zip(&window).map(|(v, w)| (v * w) * (v * w)).sum()
    };
    let silence_db = loud_db(x, rate).map_or(SILENT_DB, |loud| (loud - SILENCE_BELOW_SINGING_DB).max(SILENT_DB));
    let silent = window_power * 10f32.powf(silence_db / 10.0);
    let candidates: Vec<(usize, f32)> = (0..count).filter(|&f| inside(f) && !near[f]).map(|f| (f, energy(x, f))).collect();
    let heard: Vec<(usize, f32)> = candidates.iter().copied().filter(|c| c.1 >= silent).collect();
    let mut sorted: Vec<f32> = heard.iter().map(|c| c.1).collect();
    sorted.sort_by(f32::total_cmp);
    let steady = sorted.get(sorted.len() / 5).map_or(0.0, |quiet| quiet * 10f32.powf(STEADY_DB / 10.0));
    let pauses: Vec<usize> = heard.iter().filter(|c| c.1 <= steady).map(|c| c.0).collect();
    let secs = |frames: usize| (frames * hop) as f32 / rate as f32;
    let level = |signal: &[f32], frames: &[usize]| -> Option<f32> {
        (!frames.is_empty()).then(|| to_db(frames.iter().map(|&f| energy(signal, f) as f64).sum::<f64>() / frames.len() as f64 / window_power as f64))
    };
    report.pause_secs = secs(pauses.len());
    report.before_db = level(x, &pauses);
    report.after_db = report.before_db;
    if report.pause_secs < MIN_PAUSE_SECS {
        report.outcome = Outcome::TooLittlePause;
        if secs(heard.len()) < MIN_PAUSE_SECS && secs(candidates.len()) >= MIN_PAUSE_SECS {
            // Pauses enough, but (nearly) all of them silent.
            let all: Vec<usize> = candidates.iter().map(|c| c.0).collect();
            report.outcome = Outcome::NothingToRemove;
            report.pause_secs = secs(all.len());
            report.before_db = level(x, &all);
            report.after_db = report.before_db;
        }
        return (report, None);
    }
    if report.before_db.map_or(true, |db| db < SILENT_DB) {
        report.outcome = Outcome::NothingToRemove;
        return (report, None);
    }

    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(size);
    let ifft = planner.plan_fft_inverse(size);
    let mut block = vec![0.0f32; size];
    let mut spectrum = fft.make_output_vec();
    let analyse = |signal: &[f32], f: usize, block: &mut Vec<f32>, spectrum: &mut Vec<realfft::num_complex::Complex32>| {
        for (i, b) in block.iter_mut().enumerate() {
            let at = start(f) + i as i64;
            *b = if at >= 0 && (at as usize) < signal.len() { signal[at as usize] * window[i] } else { 0.0 };
        }
        let _ = fft.process(block, spectrum);
    };

    // The noise spectrum: per bin, the median power over the pause frames
    // (robust to what little else is in them), made into a mean (the
    // power of noise in one bin is exponentially distributed: its median is
    // ln 2 of its mean).
    let step = (pauses.len() as f64 / PROFILE_FRAMES as f64).max(1.0);
    let profile_frames: Vec<usize> = (0..pauses.len().min(PROFILE_FRAMES)).map(|i| pauses[(i as f64 * step) as usize]).collect();
    let m = profile_frames.len();
    let mut powers = vec![0.0f32; m * bins];
    let mut mean_before = vec![0.0f64; bins];
    for (j, &f) in profile_frames.iter().enumerate() {
        analyse(x, f, &mut block, &mut spectrum);
        for (k, c) in spectrum.iter().enumerate() {
            let p = c.norm_sqr();
            powers[k * m + j] = p;
            mean_before[k] += p as f64 / m as f64;
        }
    }
    let mut noise: Vec<f32> = (0..bins)
        .map(|k| {
            let column = &mut powers[k * m..(k + 1) * m];
            let (_, median, _) = column.select_nth_unstable_by(m / 2, f32::total_cmp);
            *median / std::f32::consts::LN_2
        })
        .collect();
    drop(powers);

    // A short profile is particularly prone to random spectral holes.
    // These bins repeatedly open on ordinary hiss and sound like whistles.
    // Bound isolated dips by the local median, without spreading narrow
    // peaks (e.g. mains hum) into neighbouring speech frequencies.
    if m < 120 {
        let raw = noise.clone();
        let weight = ((120.0 - m as f32) / 80.0).clamp(0.0, 1.0);
        // Quarter-hop overlap makes the observations correlated. Allow
        // extra uncertainty at the shortest supported pause lengths.
        let margin = 1.0 + 3.0 / (m as f32).sqrt();
        let mut neighbours = [0.0f32; 33];
        for (k, p) in noise.iter_mut().enumerate() {
            let slice = &raw[k.saturating_sub(16)..(k + 17).min(bins)];
            neighbours[..slice.len()].copy_from_slice(slice);
            let (_, median, _) = neighbours[..slice.len()].select_nth_unstable_by(slice.len() / 2, f32::total_cmp);
            *p += weight * (*median * margin - *p).max(0.0);
        }
    }

    // The voice's range, for telling noise-only frames from the rest.
    let bin_hz = rate as f32 / size as f32;
    let (voice_lo, voice_hi) = (((100.0 / bin_hz) as usize).max(1), ((8000.0 / bin_hz) as usize).min(bins - 1));
    let noise_in_range: f32 = noise[voice_lo..=voice_hi].iter().sum();

    let floor = 10f32.powf(-reduction_db.clamp(MIN_REDUCTION_DB, MAX_REDUCTION_DB) / 20.0);
    // The frames that reach into the part.
    let frames = (part.start / hop).min(count - 1)..((part.end + pad) / hop + 1).min(count);
    let first = frames.start;
    let mut out = vec![0.0f32; part.len()];
    let mut clean_before = vec![0.0f32; bins];
    // Starting at unity in an opening pause leaks a burst of noise until
    // the release reaches the floor. Keep unity for an immediate vocal.
    let mut gains = vec![if near[first] { 1.0 } else { floor }; bins];
    let mut presence = if near[first] { 1.0f32 } else { 0.0 };
    let mut mean_after = vec![0.0f64; bins];
    let mut profile_at = profile_frames.iter().peekable();
    let scale = 1.0 / (size as f32 * overlap);
    for f in frames {
        analyse(x, f, &mut block, &mut spectrum);
        // How much of this frame is more than noise: all of it near
        // singing, none of it where the frame is as quiet as the noise.
        let heard: f32 = spectrum[voice_lo..=voice_hi].iter().map(|c| c.norm_sqr()).sum();
        let snr = heard / noise_in_range.max(1e-30);
        let measured = ((snr.max(1e-6).ln() - NOISE_SNR.ln()) / (VOICE_SNR.ln() - NOISE_SNR.ln())).clamp(0.0, 1.0);
        let wanted = if near[f] { 1.0 } else { measured };
        // Into a pause gently, out of it at once.
        presence = wanted.max(presence - 0.25);
        for k in 0..bins {
            let p = spectrum[k].norm_sqr();
            let lambda = noise[k];
            let g = if lambda > 0.0 {
                let gamma = p / lambda;
                let xi = (ALPHA * clean_before[k] / lambda + (1.0 - ALPHA) * (gamma - 1.0).max(0.0)).max(XI_MIN);
                let wiener = (xi / (1.0 + xi)).max(floor);
                (floor + presence * (wiener - floor)).max(gains[k] * RELEASE).clamp(floor, 1.0)
            } else {
                1.0
            };
            gains[k] = g;
            clean_before[k] = g * g * p;
            spectrum[k] *= g;
        }
        if profile_at.peek() == Some(&&f) {
            profile_at.next();
            for (acc, c) in mean_after.iter_mut().zip(spectrum.iter()) {
                *acc += c.norm_sqr() as f64 / m as f64;
            }
        }
        spectrum[0].im = 0.0;
        spectrum[bins - 1].im = 0.0;
        if ifft.process(&mut spectrum, &mut block).is_err() {
            continue;
        }
        for (i, b) in block.iter().enumerate() {
            let at = start(f) + i as i64 - part.start as i64;
            if at >= 0 && (at as usize) < out.len() {
                out[at as usize] += b * window[i] * scale;
            }
        }
    }
    if part.len() < n {
        return (report, Some(out));
    }
    report.after_db = level(&out, &pauses);

    // The pauses' spectrum, in thirds of an octave: power per bin into the
    // mean square of the signal (Parseval, one-sided), summed over a band.
    let to_mean_square = 2.0 / (size as f64 * window_power as f64);
    let nyquist = rate as f32 / 2.0;
    for b in 0..BANDS {
        let centre = band_hz(b);
        let (lo, hi) = (centre * 2f32.powf(-1.0 / 6.0), (centre * 2f32.powf(1.0 / 6.0)).min(nyquist));
        if lo >= nyquist {
            continue;
        }
        let first = (lo / bin_hz).ceil() as usize;
        let last = ((hi / bin_hz).ceil() as usize).min(bins);
        // A band narrower than a bin takes the power density of the bin
        // nearest its centre.
        let span: Vec<usize> = if first < last { (first..last).collect() } else { vec![((centre / bin_hz).round() as usize).min(bins - 1)] };
        let width_bins = ((hi - lo) / bin_hz) as f64;
        let band = |mean: &[f64]| to_db(span.iter().map(|&k| mean[k]).sum::<f64>() / span.len() as f64 * width_bins * to_mean_square);
        report.bands_before[b] = band(&mean_before);
        report.bands_after[b] = band(&mean_after);
    }
    (report, Some(out))
}

/// Level of the loud singing in `x`, dBFS RMS, measured as the vocal
/// chain's level calibration does: the 90th percentile of the 50 ms blocks
/// in which anything is heard. `None` when nothing is.
fn loud_db(x: &[f32], rate: u32) -> Option<f32> {
    let block = (rate as usize / 20).max(1);
    let mut heard: Vec<f32> = x.chunks(block).map(|c| c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).filter(|p| *p > 1e-10).collect();
    if heard.is_empty() {
        return None;
    }
    heard.sort_by(f32::total_cmp);
    Some(to_db(heard[((heard.len() - 1) as f32 * 0.9).round() as usize] as f64))
}

/// For each frame: whether singing is heard within [`GUARD_SECS`] of it.
fn near_singing(pitch: Option<&PitchTrack>, frames: usize, hop: usize, size: usize, pad: usize, rate: u32) -> Vec<bool> {
    let Some(p) = pitch.filter(|p| !p.is_empty() && p.hop_secs > 0.0) else { return vec![false; frames] };
    let mut voiced = vec![0u32; p.len() + 1];
    for (i, m) in p.midi.iter().enumerate() {
        voiced[i + 1] = voiced[i] + (*m > 0.0) as u32;
    }
    (0..frames)
        .map(|f| {
            let first = ((f * hop) as f64 - pad as f64) / rate as f64 - GUARD_SECS;
            let last = ((f * hop + size) as f64 - pad as f64) / rate as f64 + GUARD_SECS;
            let from = ((first - p.offset_secs) / p.hop_secs).floor().max(0.0) as usize;
            let to = (((last - p.offset_secs) / p.hop_secs).ceil().max(0.0) as usize).min(p.len());
            to > from && voiced[to] > voiced[from.min(to)]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: u32 = 48_000;

    fn noise(len: usize, rms: f32, mut seed: u32) -> Vec<f32> {
        // Uniform noise has an RMS of 1/sqrt(3) of its peak.
        let peak = rms * 3f32.sqrt();
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                peak * (seed as f32 / u32::MAX as f32 * 2.0 - 1.0)
            })
            .collect()
    }

    /// A sung-like tone: ten harmonics falling off as 1/k, a 5.5 Hz vibrato
    /// of ±30 cents, soft onsets and ends; silent outside `on` (seconds).
    fn voice(len: usize, on: &[(f32, f32)], f0: f32, amp: f32) -> Vec<f32> {
        voice_at(RATE, len, on, f0, amp)
    }

    fn voice_at(rate: u32, len: usize, on: &[(f32, f32)], f0: f32, amp: f32) -> Vec<f32> {
        let mut phase = 0.0f32;
        (0..len)
            .map(|i| {
                let t = i as f32 / rate as f32;
                let f = f0 * 2f32.powf(0.3 / 12.0 * (TAU * 5.5 * t).sin());
                phase = (phase + TAU * f / rate as f32) % TAU;
                let envelope = on.iter().map(|(a, b)| ((t - a) / 0.04).clamp(0.0, 1.0) * ((b - t) / 0.08).clamp(0.0, 1.0)).fold(0.0, f32::max);
                if envelope == 0.0 {
                    return 0.0;
                }
                amp * envelope * (1..=10).map(|k| (k as f32 * phase).sin() / k as f32).sum::<f32>()
            })
            .collect()
    }

    /// A fan (broadband noise) and mains hum at 50 Hz and its harmonics.
    fn room(len: usize, noise_rms: f32, hum: f32) -> Vec<f32> {
        let mut x = noise(len, noise_rms, 4321);
        for (i, s) in x.iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            *s += hum * ((TAU * 50.0 * t).sin() + 0.5 * (TAU * 150.0 * t).sin() + 0.25 * (TAU * 250.0 * t).sin());
        }
        x
    }

    fn power(x: &[f32]) -> f64 {
        x.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / x.len().max(1) as f64
    }

    fn db(p: f64) -> f32 {
        to_db(p)
    }

    fn sec(t: f32) -> usize {
        (t * RATE as f32) as usize
    }

    #[test]
    fn denoise_regression_no_noise_burst_before_the_first_phrase() {
        let len = sec(3.0);
        let clean = voice(len, &[(1.0, 2.0)], 220.0, 0.1);
        let input: Vec<f32> = clean.iter().zip(room(len, 0.008, 0.0)).map(|(a, b)| a + b).collect();
        let mut largest = 0.0f32;
        for reduction in [12.0, 24.0, 30.0] {
            let chain = crate::fx::ChainSettings { denoise: true, denoise_db: reduction, ..crate::fx::ChainSettings::standard() };
            let (out, report) = crate::fx::process_vocal(&input, RATE, &chain, 0.0);
            assert_eq!(report.denoise.unwrap().outcome, Outcome::Reduced);
            let attack = db(power(&out[..2 * sec(0.02)])) - db(power(&out[2 * sec(0.5)..2 * sec(0.9)]));
            eprintln!("attack={attack:.1} dB at {reduction} dB reduction");
            largest = largest.max(attack);
        }
        assert!(largest < 2.0);
    }

    #[test]
    fn denoise_regression_short_noise_profile_does_not_make_hiss_tonal() {
        // A short lead-in, followed by a sustained voice. Above 4 kHz
        // only white noise is present, so persistent peaks are artifacts.
        let len = sec(3.0);
        let clean = voice(len, &[(0.52, 4.0)], 220.0, 0.06);
        let input: Vec<f32> = clean.iter().zip(room(len, 0.008, 0.0)).map(|(a, b)| a + b).collect();
        let mut largest = 0.0f32;
        for reduction in [12.0, 24.0, 30.0] {
            let mut out = input.clone();
            let report = denoise(&mut out, RATE, reduction, None);
            assert_eq!(report.outcome, Outcome::Reduced);
            let mut planner = realfft::RealFftPlanner::<f32>::new();
            let fft = planner.plan_fft_forward(2048);
            let mut spectrum = fft.make_output_vec();
            let mut energy = vec![0.0f32; 512];
            for block in out[sec(0.8)..sec(2.8)].chunks_exact(2048) {
                let mut frame: Vec<f32> = block.iter().enumerate().map(|(i, x)| x * (1.0 - (TAU * i as f32 / 2048.0).cos())).collect();
                fft.process(&mut frame, &mut spectrum).unwrap();
                for (p, bin) in energy.iter_mut().zip(&spectrum[180..]) {
                    *p += bin.norm_sqr();
                }
            }
            let mean = energy.iter().sum::<f32>() / energy.len() as f32;
            let peak = 10.0 * (energy.into_iter().fold(0.0f32, f32::max) / mean).log10();
            eprintln!("tone_peak={peak:.1} dB at {reduction} dB reduction, pause={}", report.pause_secs);
            largest = largest.max(peak);
        }
        assert!(largest < 6.0);
    }

    #[test]
    fn noise_comes_down_and_the_voice_stays() {
        // Silence, two phrases with a breath of a pause, silence: 7 s.
        let len = sec(7.0);
        let phrases = [(1.0, 3.2), (4.0, 6.0)];
        let clean = voice(len, &phrases, 220.0, 0.12);
        let hiss = room(len, 0.01, 0.004);
        let noisy: Vec<f32> = clean.iter().zip(&hiss).map(|(a, b)| a + b).collect();
        let mut out = noisy.clone();
        let report = denoise(&mut out, RATE, 12.0, None);
        assert_eq!(report.outcome, Outcome::Reduced);

        // Signal-to-noise ratio where the singing is, and over everything:
        // what is not the clean voice counts as noise, distortion included.
        let snr = |y: &[f32], from: usize, to: usize| {
            let err: Vec<f32> = y[from..to].iter().zip(&clean[from..to]).map(|(a, b)| a - b).collect();
            db(power(&clean[from..to])) - db(power(&err))
        };
        let (a, b) = (sec(1.2), sec(3.0));
        let sung_before = snr(&noisy, a, b);
        let sung_after = snr(&out, a, b);
        let all_before = snr(&noisy, 0, len);
        let all_after = snr(&out, 0, len);
        eprintln!("SNR while singing {sung_before:.1} -> {sung_after:.1} dB, whole take {all_before:.1} -> {all_after:.1} dB; {report:?}");
        assert!(sung_after - sung_before > 6.0, "while singing: {sung_before:.1} -> {sung_after:.1} dB");
        assert!(all_after - all_before > 8.0, "whole take: {all_before:.1} -> {all_after:.1} dB");

        // The voice is as loud as it was: its share of the output (the
        // projection onto the clean voice) is within a fraction of a dB.
        let along: f64 = out[a..b].iter().zip(&clean[a..b]).map(|(y, s)| *y as f64 * *s as f64).sum::<f64>() / clean[a..b].iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
        assert!((20.0 * along.log10()).abs() < 0.5, "voice level changed by {:.2} dB", 20.0 * along.log10());

        // The pauses: about the amount asked for, and reported as measured.
        let pause = |y: &[f32]| db(power(&y[sec(0.2)..sec(0.8)]));
        let (before, after) = (pause(&noisy), pause(&out));
        assert!((before - after - 12.0).abs() < 1.5, "pause {before:.1} -> {after:.1} dB");
        let (rb, ra) = (report.before_db.unwrap(), report.after_db.unwrap());
        assert!((rb - before).abs() < 1.0 && (ra - after).abs() < 1.5, "reported {rb:.1} -> {ra:.1}, measured {before:.1} -> {after:.1}");
        assert!(report.pause_secs > 1.0, "learnt from {} s", report.pause_secs);
    }

    #[test]
    fn what_is_left_of_the_noise_is_the_same_noise_quieter() {
        // No musical noise: in a pause the output is the input noise turned
        // down evenly, sample for sample, not a sieve of random bins.
        let len = sec(4.0);
        let clean = voice(len, &[(1.5, 2.5)], 330.0, 0.1);
        let noisy: Vec<f32> = clean.iter().zip(room(len, 0.008, 0.0)).map(|(a, b)| a + b).collect();
        let mut out = noisy.clone();
        denoise(&mut out, RATE, 15.0, None);
        let (from, to) = (sec(0.3), sec(1.0));
        let (x, y) = (&noisy[from..to], &out[from..to]);
        let corr = x.iter().zip(y).map(|(a, b)| *a as f64 * *b as f64).sum::<f64>() / (power(x).sqrt() * power(y).sqrt() * x.len() as f64);
        assert!(corr > 0.97, "correlation with the input noise {corr:.3}");
        let drop = db(power(x)) - db(power(y));
        assert!((drop - 15.0).abs() < 1.5, "turned down by {drop:.1} dB");
        // And evenly in time: 20 ms slices vary no more than the input's do.
        let spread = |s: &[f32]| {
            let levels: Vec<f32> = s.chunks(960).map(|c| db(power(c))).collect();
            let mean = levels.iter().sum::<f32>() / levels.len() as f32;
            (levels.iter().map(|l| (l - mean).powi(2)).sum::<f32>() / levels.len() as f32).sqrt()
        };
        assert!(spread(y) < spread(x) + 0.5, "slices vary {:.2} dB after, {:.2} dB before", spread(y), spread(x));
    }

    #[test]
    fn hum_is_taken_out_of_the_pauses_and_shows_in_the_spectrum() {
        let len = sec(5.0);
        let clean = voice(len, &[(1.0, 4.0)], 196.0, 0.1);
        let noisy: Vec<f32> = clean.iter().zip(room(len, 0.0005, 0.01)).map(|(a, b)| a + b).collect();
        let mut out = noisy.clone();
        let report = denoise(&mut out, RATE, 20.0, None);
        assert_eq!(report.outcome, Outcome::Reduced);
        // The 50 Hz band holds the hum; it comes down by about the amount.
        let hum_band = (0..BANDS).min_by(|a, b| (band_hz(*a) - 50.0).abs().total_cmp(&(band_hz(*b) - 50.0).abs())).unwrap();
        let (b, a) = (report.bands_before[hum_band], report.bands_after[hum_band]);
        assert!(b > -55.0 && b - a > 15.0, "50 Hz band {b:.1} -> {a:.1} dBFS");
        // The bands add up to the level of the pauses.
        let total = 10.0 * report.bands_before.iter().filter(|v| v.is_finite()).map(|v| 10f64.powf(*v as f64 / 10.0)).sum::<f64>().log10();
        assert!((total as f32 - report.before_db.unwrap()).abs() < 1.5, "bands {total:.1}, level {:.1}", report.before_db.unwrap());
        // Shifting moves every level, not the silence.
        let up = report.shifted(6.0);
        assert!((up.before_db.unwrap() - report.before_db.unwrap() - 6.0).abs() < 1e-4);
        assert_eq!(up.reduction_db(), report.reduction_db());
    }

    #[test]
    fn the_pitch_given_marks_the_singing_and_matches_tracking_it_here() {
        let len = sec(5.0);
        let clean = voice(len, &[(1.0, 4.0)], 262.0, 0.1);
        let noisy: Vec<f32> = clean.iter().zip(room(len, 0.006, 0.002)).map(|(a, b)| a + b).collect();
        let pitch = track_pitch(&noisy, RATE, HOP_SECS).unwrap();
        let (mut given, mut own) = (noisy.clone(), noisy.clone());
        let a = denoise(&mut given, RATE, 12.0, Some(&pitch));
        let b = denoise(&mut own, RATE, 12.0, None);
        assert_eq!(a, b);
        assert_eq!(given, own);
        // About two seconds of pause, minus the guard around the singing.
        assert!(a.pause_secs > 1.2 && a.pause_secs < 2.0, "{} s of pause", a.pause_secs);
    }

    #[test]
    fn a_take_without_pauses_or_noise_is_left_alone() {
        // Singing from start to end: nothing to learn the noise from.
        let len = sec(3.0);
        let busy: Vec<f32> = voice(len, &[(-1.0, 4.0)], 220.0, 0.1).iter().zip(room(len, 0.003, 0.0)).map(|(a, b)| a + b).collect();
        let mut out = busy.clone();
        let report = denoise(&mut out, RATE, 12.0, None);
        assert_eq!(report.outcome, Outcome::TooLittlePause);
        assert_eq!(out, busy);

        // Digital silence between the phrases: nothing to take out.
        let clean = voice(len, &[(1.0, 2.0)], 220.0, 0.1);
        let mut out = clean.clone();
        let report = denoise(&mut out, RATE, 12.0, None);
        assert_eq!(report.outcome, Outcome::NothingToRemove);
        assert_eq!(out, clean);
        // The same with the dither of a 16-bit file in the pauses.
        let dithered: Vec<f32> = clean.iter().zip(noise(len, 1.0 / 32768.0 / 6f32.sqrt(), 3)).map(|(a, b)| a + b).collect();
        let mut out = dithered.clone();
        let report = denoise(&mut out, RATE, 12.0, None);
        assert_eq!(report.outcome, Outcome::NothingToRemove, "{report:?}");
        assert!(report.pause_secs > 1.0);
        assert_eq!(out, dithered);

        // Too short to analyse, and empty: no harm done.
        for len in [0, 100, 3000] {
            let mut tiny = noise(len, 0.01, 9);
            let copy = tiny.clone();
            assert_eq!(denoise(&mut tiny, RATE, 12.0, None).outcome, Outcome::TooLittlePause);
            assert_eq!(tiny, copy);
        }
    }

    #[test]
    fn digital_silence_around_a_noisy_recording_is_not_taken_for_its_noise() {
        // A vocal stem as a recording program exports it: silence before
        // and after the recorded part, room noise inside it between and
        // under the phrases. The silence is digital zeros, or the dither
        // of a 16-bit file (about -98 dBFS).
        let len = sec(12.0);
        let region = sec(3.0)..sec(10.0);
        let clean = voice(len, &[(4.0, 6.0), (7.0, 9.0)], 220.0, 0.12);
        let hiss = room(len, 0.01, 0.0);
        let lsb = 1.0 / 32768.0;
        for (name, outside) in [("zeros", vec![0.0f32; len]), ("dither", noise(len, lsb / 6f32.sqrt(), 99))] {
            let x: Vec<f32> = (0..len).map(|i| if region.contains(&i) { clean[i] + hiss[i] } else { outside[i] }).collect();
            let mut out = x.clone();
            let report = denoise(&mut out, RATE, 12.0, None);
            assert_eq!(report.outcome, Outcome::Reduced, "{name}: {report:?}");
            // The noise in the recorded part comes down by the amount
            // asked for, and is reported as that noise, not as the silence.
            let pause = |y: &[f32]| db(power(&y[sec(3.2)..sec(3.8)]));
            let (before, after) = (pause(&x), pause(&out));
            assert!((before - after - 12.0).abs() < 1.5, "{name}: pause {before:.1} -> {after:.1} dB");
            assert!((report.before_db.unwrap() - before).abs() < 1.5, "{name}: reported {report:?}, measured {before:.1}");
            assert!(report.pause_secs > 1.5, "{name}: learnt from {} s", report.pause_secs);
            // The silence stays silence: zeros stay zeros.
            let quiet = |y: &[f32]| y[..sec(2.5)].iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(quiet(&out) <= quiet(&x), "{name}: {} after, {} before", quiet(&out), quiet(&x));
        }
    }

    #[test]
    fn other_sample_rates_work_alike() {
        for rate in [22_050u32, 44_100, 96_000] {
            let len = (rate as f32 * 4.0) as usize;
            let clean = voice_at(rate, len, &[(1.0, 3.0)], 220.0, 0.1);
            let noisy: Vec<f32> = clean.iter().zip(noise(len, 0.01, 77)).map(|(a, b)| a + b).collect();
            let mut out = noisy.clone();
            let report = denoise(&mut out, rate, 12.0, None);
            assert_eq!(report.outcome, Outcome::Reduced, "at {rate} Hz");
            assert!(report.reduction_db().unwrap() > 10.0, "at {rate} Hz: {report:?}");
            assert!(report.bands_before[BANDS - 1].is_finite() == (band_hz(BANDS - 1) * 2f32.powf(-1.0 / 6.0) < rate as f32 / 2.0));
        }
    }
}
