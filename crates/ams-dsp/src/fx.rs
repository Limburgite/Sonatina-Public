//! Vocal effects for the finished song, and the master limiter.
//!
//! Everything here works on whole buffers, offline: the finished song is
//! rendered, not played through these in real time. The chain runs in this
//! order:
//!
//! 0. noise reduction (see [`crate::denoise`]; it works on the recording
//!    as it is, before anything else changes its level or its spectrum),
//! 1. level calibration (automatic: brings the loud singing to
//!    [`STAGE_LEVEL_DB`], so that thresholds mean the same for every
//!    recording),
//! 2. low cut, 3. noise gate, 4. three-band EQ, 5. compressor,
//! 6. de-esser, then the dry voice is panned and
//! 7. reverb and 8. delay are added as parallel sends.
//!
//! The result is stereo and may be longer than the input (the reverb and
//! delay tails).

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::f64::consts::PI;

/// Where level calibration puts the loud parts of the singing (the 90th
/// percentile of 50 ms RMS), in dBFS.
pub const STAGE_LEVEL_DB: f32 = -16.0;
/// Corner of the low shelf of the EQ.
pub const EQ_LOW_HZ: f32 = 120.0;
/// Corner of the high shelf of the EQ.
pub const EQ_HIGH_HZ: f32 = 10_000.0;
/// Bandwidth of the EQ's middle band.
pub const EQ_MID_Q: f32 = 1.0;
/// Width of the compressor's soft knee, in dB.
pub const KNEE_DB: f32 = 6.0;
/// How far the noise gate turns the sound down when closed.
pub const GATE_FLOOR_DB: f32 = -60.0;
const DEESS_RATIO: f32 = 4.0;

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-12).log10()
}

/// Coefficient of a one-pole smoother with time constant `ms`.
fn pole(rate: u32, ms: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms as f64 / 1000.0 * rate as f64)).exp() as f32
    }
}

// ---------------------------------------------------------------- filters

/// A second-order filter (RBJ "Audio EQ Cookbook"), transposed direct form
/// II, with coefficients normalised by a0.
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn from(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Biquad { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0, z1: 0.0, z2: 0.0 }
    }

    /// Angular frequency, kept below Nyquist.
    fn w0(rate: u32, hz: f32) -> f64 {
        2.0 * PI * (hz as f64).clamp(1.0, rate as f64 * 0.45) / rate as f64
    }

    pub fn highpass(rate: u32, hz: f32, q: f32) -> Self {
        let w = Self::w0(rate, hz);
        let (c, alpha) = (w.cos(), w.sin() / (2.0 * q as f64));
        Self::from((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    pub fn lowpass(rate: u32, hz: f32, q: f32) -> Self {
        let w = Self::w0(rate, hz);
        let (c, alpha) = (w.cos(), w.sin() / (2.0 * q as f64));
        Self::from((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    pub fn peak(rate: u32, hz: f32, q: f32, db: f32) -> Self {
        let w = Self::w0(rate, hz);
        let (c, alpha) = (w.cos(), w.sin() / (2.0 * q as f64));
        let a = 10f64.powf(db as f64 / 40.0);
        Self::from(1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a)
    }

    pub fn low_shelf(rate: u32, hz: f32, db: f32) -> Self {
        let w = Self::w0(rate, hz);
        let a = 10f64.powf(db as f64 / 40.0);
        let (c, s) = (w.cos(), w.sin());
        let k = 2.0 * a.sqrt() * (s / 2.0 * 2f64.sqrt());
        Self::from(
            a * ((a + 1.0) - (a - 1.0) * c + k),
            2.0 * a * ((a - 1.0) - (a + 1.0) * c),
            a * ((a + 1.0) - (a - 1.0) * c - k),
            (a + 1.0) + (a - 1.0) * c + k,
            -2.0 * ((a - 1.0) + (a + 1.0) * c),
            (a + 1.0) + (a - 1.0) * c - k,
        )
    }

    pub fn high_shelf(rate: u32, hz: f32, db: f32) -> Self {
        let w = Self::w0(rate, hz);
        let a = 10f64.powf(db as f64 / 40.0);
        let (c, s) = (w.cos(), w.sin());
        let k = 2.0 * a.sqrt() * (s / 2.0 * 2f64.sqrt());
        Self::from(
            a * ((a + 1.0) + (a - 1.0) * c + k),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
            a * ((a + 1.0) + (a - 1.0) * c - k),
            (a + 1.0) - (a - 1.0) * c + k,
            2.0 * ((a - 1.0) - (a + 1.0) * c),
            (a + 1.0) - (a - 1.0) * c - k,
        )
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }

    pub fn run(&mut self, samples: &mut [f32]) {
        for s in samples {
            *s = self.process(*s);
        }
    }

    /// Magnitude response at `hz`, in dB.
    pub fn response_db(&self, rate: u32, hz: f32) -> f32 {
        let w = 2.0 * PI * hz as f64 / rate as f64;
        let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
        let (nr, ni) = (self.b0 + self.b1 * c1 + self.b2 * c2, -(self.b1 * s1 + self.b2 * s2));
        let (dr, di) = (1.0 + self.a1 * c1 + self.a2 * c2, -(self.a1 * s1 + self.a2 * s2));
        (10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di)).max(1e-24).log10()) as f32
    }
}

// --------------------------------------------------------------- settings

/// Every setting of the vocal chain. Each stage can be switched off on its
/// own and keeps its values while off.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChainSettings {
    /// Noise reduction, and the most it turns the noise down, dB. Not part
    /// of the presets: it repairs the recording rather than styling it.
    pub denoise: bool,
    pub denoise_db: f32,

    pub low_cut: bool,
    pub low_cut_hz: f32,

    pub gate: bool,
    /// dBFS after level calibration.
    pub gate_db: f32,

    pub eq: bool,
    pub eq_low_db: f32,
    pub eq_mid_db: f32,
    pub eq_mid_hz: f32,
    pub eq_high_db: f32,

    pub comp: bool,
    /// dBFS after level calibration.
    pub comp_threshold_db: f32,
    pub comp_ratio: f32,
    pub comp_attack_ms: f32,
    pub comp_release_ms: f32,

    pub deess: bool,
    pub deess_hz: f32,
    /// Level of the band above `deess_hz` at which it starts to be turned
    /// down, dBFS after level calibration.
    pub deess_threshold_db: f32,
    /// The most it is turned down, in dB.
    pub deess_max_db: f32,

    pub reverb: bool,
    /// 0 (small room) ..= 1 (large hall).
    pub reverb_size: f32,
    /// 0 (bright) ..= 1 (dark).
    pub reverb_damping: f32,
    pub reverb_predelay_ms: f32,
    /// Level of the reverb against the dry voice: 1 = as loud as the voice.
    pub reverb_mix: f32,

    pub delay: bool,
    pub delay_ms: f32,
    /// Share of each echo fed back into the next, 0 ..= 0.9.
    pub delay_feedback: f32,
    /// Level of the first echo against the dry voice.
    pub delay_mix: f32,
}

impl Default for ChainSettings {
    /// Every stage off, values at the standard preset's.
    fn default() -> Self {
        ChainSettings { low_cut: false, comp: false, deess: false, eq: false, reverb: false, ..Self::standard() }
    }
}

impl ChainSettings {
    /// Nothing switched on.
    pub fn off() -> Self {
        Self::default()
    }

    /// Clean-up only: rumble, level and harsh "s" sounds. No added space.
    pub fn clean() -> Self {
        ChainSettings {
            low_cut: true,
            low_cut_hz: 80.0,
            eq: false,
            eq_low_db: 0.0,
            eq_mid_db: 0.0,
            eq_high_db: 0.0,
            comp: true,
            comp_threshold_db: -20.0,
            comp_ratio: 2.5,
            reverb: false,
            delay: false,
            ..Self::standard()
        }
    }

    /// Clean-up, a little presence and air, and a small room.
    pub fn standard() -> Self {
        ChainSettings {
            denoise: false,
            denoise_db: 12.0,
            low_cut: true,
            low_cut_hz: 90.0,
            gate: false,
            gate_db: -50.0,
            eq: true,
            eq_low_db: 0.0,
            eq_mid_db: 1.5,
            eq_mid_hz: 3000.0,
            eq_high_db: 2.0,
            comp: true,
            comp_threshold_db: -22.0,
            comp_ratio: 3.0,
            comp_attack_ms: 8.0,
            comp_release_ms: 100.0,
            deess: true,
            deess_hz: 6500.0,
            deess_threshold_db: -30.0,
            deess_max_db: 6.0,
            reverb: true,
            reverb_size: 0.45,
            reverb_damping: 0.5,
            reverb_predelay_ms: 20.0,
            reverb_mix: 0.15,
            delay: false,
            delay_ms: 360.0,
            delay_feedback: 0.25,
            delay_mix: 0.10,
        }
    }

    /// The standard chain with a larger space and a soft echo.
    pub fn spacious() -> Self {
        ChainSettings {
            reverb_size: 0.75,
            reverb_damping: 0.45,
            reverb_predelay_ms: 35.0,
            reverb_mix: 0.24,
            delay: true,
            ..Self::standard()
        }
    }

    /// The same settings, allowing for rounding in the values (as left by
    /// a slider that snaps to steps). Noise reduction is not compared: the
    /// presets leave it as it is.
    pub fn close_to(&self, other: &Self) -> bool {
        let switches = |c: &Self| [c.low_cut, c.gate, c.eq, c.comp, c.deess, c.reverb, c.delay];
        let values = |c: &Self| {
            [
                c.low_cut_hz, c.gate_db, c.eq_low_db, c.eq_mid_db, c.eq_mid_hz, c.eq_high_db, c.comp_threshold_db, c.comp_ratio, c.comp_attack_ms, c.comp_release_ms, c.deess_hz, c.deess_threshold_db,
                c.deess_max_db, c.reverb_size, c.reverb_damping, c.reverb_predelay_ms, c.reverb_mix, c.delay_ms, c.delay_feedback, c.delay_mix,
            ]
        };
        switches(self) == switches(other) && values(self).iter().zip(values(other)).all(|(a, b)| (a - b).abs() <= 1e-3 * a.abs().max(1.0))
    }

    /// Whether any stage is switched on.
    pub fn any(&self) -> bool {
        self.denoise || self.low_cut || self.gate || self.eq || self.comp || self.deess || self.reverb || self.delay
    }

    /// Whether a stage that changes the level over time is on (these need
    /// the level calibration to mean anything).
    fn dynamics(&self) -> bool {
        self.gate || self.comp || self.deess
    }

    fn low_cut_filter(&self, rate: u32) -> Option<Biquad> {
        self.low_cut.then(|| Biquad::highpass(rate, self.low_cut_hz, std::f32::consts::FRAC_1_SQRT_2))
    }

    /// The fixed filters (low cut and EQ) as they will be applied.
    fn filters(&self, rate: u32) -> Vec<Biquad> {
        let mut out: Vec<Biquad> = self.low_cut_filter(rate).into_iter().collect();
        out.extend(self.eq_filters(rate));
        out
    }

    fn eq_filters(&self, rate: u32) -> Vec<Biquad> {
        let mut out = Vec::new();
        if self.eq {
            if self.eq_low_db.abs() > 0.01 {
                out.push(Biquad::low_shelf(rate, EQ_LOW_HZ, self.eq_low_db));
            }
            if self.eq_mid_db.abs() > 0.01 {
                out.push(Biquad::peak(rate, self.eq_mid_hz, EQ_MID_Q, self.eq_mid_db));
            }
            if self.eq_high_db.abs() > 0.01 {
                out.push(Biquad::high_shelf(rate, EQ_HIGH_HZ, self.eq_high_db));
            }
        }
        out
    }

    /// Combined response of the low cut and the EQ at `hz`, in dB: for
    /// drawing the curve.
    pub fn response_db(&self, rate: u32, hz: f32) -> f32 {
        self.filters(rate).iter().map(|f| f.response_db(rate, hz)).sum()
    }
}

/// Output level of the compressor for an input level (both dB), with the
/// soft knee: for drawing the curve, and used by the compressor itself.
pub fn compressor_curve(input_db: f32, threshold_db: f32, ratio: f32) -> f32 {
    let over = input_db - threshold_db;
    let slope = 1.0 / ratio.max(1.0) - 1.0;
    if 2.0 * over < -KNEE_DB {
        input_db
    } else if 2.0 * over.abs() <= KNEE_DB {
        input_db + slope * (over + KNEE_DB / 2.0).powi(2) / (2.0 * KNEE_DB)
    } else {
        input_db + slope * over
    }
}

/// What the chain measured and did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VocalReport {
    /// Gain of the level calibration, dB.
    pub input_gain_db: f32,
    /// Background level of the recording after calibration (the quietest
    /// tenth of 50 ms blocks), dBFS. `None` when the recording is silent.
    pub noise_floor_db: Option<f32>,
    /// Share of the time the gate was closed, 0..1.
    pub gate_closed: f32,
    /// Average and largest gain reduction of the compressor while singing.
    pub comp_mean_db: f32,
    pub comp_max_db: f32,
    /// Share of the singing in which the de-esser was working, and how much
    /// it turned the high band down on average while it was.
    pub deess_active: f32,
    pub deess_mean_db: f32,
    /// Frames added after the input's end for the reverb and delay tails.
    pub tail_frames: usize,
    /// What noise reduction measured and did (levels after calibration,
    /// like the rest); `None` when it is off.
    pub denoise: Option<crate::denoise::DenoiseReport>,
}

/// 50 ms block RMS values.
fn block_rms(samples: &[f32], rate: u32) -> Vec<f32> {
    let block = (rate as usize / 20).max(1);
    samples.chunks(block).map(|c| (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32).sqrt()).collect()
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    sorted[((sorted.len() - 1) as f32 * p).round() as usize]
}

/// Run the chain over a mono voice. Returns interleaved stereo at the same
/// rate, with the dry voice panned by `pan` (-1 left ..= +1 right, constant
/// power) and the reverb and delay in stereo.
pub fn process_vocal(mono: &[f32], rate: u32, chain: &ChainSettings, pan: f32) -> (Vec<f32>, VocalReport) {
    process_vocal_with(mono, rate, chain, pan, None)
}

/// [`process_vocal`], told where the singing is: `singing` is the pitch of
/// `mono` on its own clock (time 0 = its first sample), from which noise
/// reduction finds the pauses to learn the noise in. Without it the pitch
/// is tracked again here.
pub fn process_vocal_with(mono: &[f32], rate: u32, chain: &ChainSettings, pan: f32, singing: Option<&crate::pitch::PitchTrack>) -> (Vec<f32>, VocalReport) {
    let mut report = VocalReport::default();
    let mut x = mono.to_vec();

    // 0. Noise reduction.
    if chain.denoise {
        report.denoise = Some(crate::denoise::denoise(&mut x, rate, chain.denoise_db, singing));
    }

    // 1. Level calibration.
    let mut blocks = block_rms(&x, rate);
    // Two adjacent 50 ms blocks: ignore an isolated click when deciding
    // whether the 90th percentile is just room tone between sparse lines.
    let sustained = blocks.windows(2).map(|w| w[0].min(w[1])).fold(0.0f32, f32::max);
    blocks.sort_by(f32::total_cmp);
    let audible = &blocks[blocks.partition_point(|r| *r <= 1e-5)..];
    if chain.dynamics() && !audible.is_empty() {
        let floor = sustained * db_to_gain(-18.0);
        let singing = if percentile(audible, 0.9) < floor {
            &audible[audible.partition_point(|r| *r < floor)..]
        } else {
            audible
        };
        let loud = gain_to_db(percentile(singing, 0.9));
        report.input_gain_db = (STAGE_LEVEL_DB - loud).clamp(-30.0, 30.0);
        let g = db_to_gain(report.input_gain_db);
        x.iter_mut().for_each(|s| *s *= g);
    }
    report.denoise = report.denoise.map(|d| d.shifted(report.input_gain_db));
    let all = &blocks[blocks.partition_point(|r| *r <= 1e-7)..];
    if !all.is_empty() {
        report.noise_floor_db = Some(gain_to_db(percentile(all, 0.1)) + report.input_gain_db);
    }

    (stages(x, rate, chain, pan, &mut report), report)
}

/// What [`process_vocal_with`] makes of `part` of a voice, with the effect
/// tails after it. The level calibration comes from all of the voice and is
/// given ([`VocalReport::input_gain_db`]). Nothing before the part is heard
/// in it, so it has to begin early enough for the dynamics to settle.
pub fn process_part(mono: &[f32], part: std::ops::Range<usize>, rate: u32, chain: &ChainSettings, pan: f32, singing: Option<&crate::pitch::PitchTrack>, input_gain_db: f32) -> Vec<f32> {
    let clean = if chain.denoise { crate::denoise::denoise_part(mono, part.clone(), rate, chain.denoise_db, singing).1 } else { None };
    let mut x = clean.unwrap_or_else(|| mono[part].to_vec());
    if chain.dynamics() {
        let g = db_to_gain(input_gain_db);
        x.iter_mut().for_each(|s| *s *= g);
    }
    stages(x, rate, chain, pan, &mut VocalReport::default())
}

/// Everything after the level calibration.
fn stages(mut x: Vec<f32>, rate: u32, chain: &ChainSettings, pan: f32, report: &mut VocalReport) -> Vec<f32> {
    // 2. Low cut (the EQ follows the gate, below).
    if let Some(mut f) = chain.low_cut_filter(rate) {
        f.run(&mut x);
    }

    // 3. Noise gate.
    if chain.gate {
        report.gate_closed = gate(&mut x, rate, chain.gate_db);
    }

    // 4. EQ.
    for mut f in chain.eq_filters(rate) {
        f.run(&mut x);
    }

    // 5. Compressor.
    if chain.comp {
        let (mean, max) = compress(&mut x, rate, chain);
        report.comp_mean_db = mean;
        report.comp_max_db = max;
    }

    // 6. De-esser.
    if chain.deess {
        let (active, mean) = deess(&mut x, rate, chain);
        report.deess_active = active;
        report.deess_mean_db = mean;
    }

    // 7, 8. Pan the dry voice, add the sends.
    let tail = tail_frames(rate, chain);
    let frames = x.len() + tail;
    let theta = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    let (gl, gr) = (theta.cos(), theta.sin());
    let mut out = vec![0.0f32; frames * 2];
    for (i, s) in x.iter().enumerate() {
        out[i * 2] = s * gl;
        out[i * 2 + 1] = s * gr;
    }
    if chain.reverb && chain.reverb_mix > 0.0 {
        reverb(&x, rate, chain, &mut out);
    }
    if chain.delay && chain.delay_mix > 0.0 {
        delay(&x, rate, chain, &mut out);
    }
    // Drop the part of the tail that has died away.
    if tail > 0 {
        // Long feedback can still be audible at the 8 s render bound.
        // Fade only the wet tail so that truncation cannot cause a click.
        let fade = tail.min((rate as usize / 20).max(1));
        for (i, frame) in out.chunks_exact_mut(2).rev().take(fade).enumerate() {
            let t = i as f32 / fade as f32;
            let gain = t * t * (3.0 - 2.0 * t);
            frame[0] *= gain;
            frame[1] *= gain;
        }
        let quiet = db_to_gain(-96.0);
        let last = out.chunks_exact(2).rposition(|f| f[0].abs() > quiet || f[1].abs() > quiet).map_or(0, |i| i + 1);
        let keep = last.max(x.len());
        out.truncate(keep * 2);
        report.tail_frames = keep - x.len();
    }
    out
}

/// Returns the share of the time the gate was closed.
fn gate(x: &mut [f32], rate: u32, threshold_db: f32) -> f32 {
    let n = x.len();
    if n == 0 {
        return 0.0;
    }
    let (open_at, close_at) = (db_to_gain(threshold_db).powi(2), db_to_gain(threshold_db - 4.0).powi(2));
    let detector = pole(rate, 5.0);
    let hold = (rate as f32 * 0.04) as usize;
    let (opening, closing) = (pole(rate, 0.5), pole(rate, 60.0));
    let floor = db_to_gain(GATE_FLOOR_DB);
    let mut power = 0.0f32;
    let mut open = false;
    let mut held = 0usize;
    let mut g = floor;
    let mut gains = vec![0.0f32; n];
    let mut closed = 0usize;
    for i in 0..n {
        power = detector * power + (1.0 - detector) * x[i] * x[i];
        if power > open_at {
            open = true;
            held = hold;
        } else if power < close_at {
            if held > 0 {
                held -= 1;
            } else {
                open = false;
            }
        }
        let target = if open { 1.0 } else { floor };
        let k = if target > g { opening } else { closing };
        g = k * g + (1.0 - k) * target;
        gains[i] = g;
        if !open {
            closed += 1;
        }
    }
    // Look 3 ms ahead so the gate is already open when a word begins.
    let ahead = (rate as f32 * 0.003) as usize;
    for i in 0..n {
        x[i] *= gains[(i + ahead).min(n - 1)];
    }
    closed as f32 / n as f32
}

/// RMS-detecting compressor with a soft knee; returns the mean gain
/// reduction while singing and the largest, both as positive dB.
fn compress(x: &mut [f32], rate: u32, chain: &ChainSettings) -> (f32, f32) {
    let detector = pole(rate, 5.0);
    let (attack, release) = (pole(rate, chain.comp_attack_ms.max(0.1)), pole(rate, chain.comp_release_ms.max(1.0)));
    let mut power = 0.0f32;
    let mut reduction = 0.0f32;
    let (mut sum, mut count, mut max) = (0.0f64, 0usize, 0.0f32);
    let singing = STAGE_LEVEL_DB - 30.0;
    for s in x.iter_mut() {
        power = detector * power + (1.0 - detector) * *s * *s;
        let level = 10.0 * power.max(1e-20).log10();
        let wanted = level - compressor_curve(level, chain.comp_threshold_db, chain.comp_ratio);
        let k = if wanted > reduction { attack } else { release };
        reduction = k * reduction + (1.0 - k) * wanted;
        *s *= db_to_gain(-reduction);
        if level > singing {
            sum += reduction as f64;
            count += 1;
        }
        max = max.max(reduction);
    }
    (if count > 0 { (sum / count as f64) as f32 } else { 0.0 }, max)
}

/// Filter forwards, then backwards: no phase shift, squared magnitude.
fn zero_phase(samples: &mut [f32], filter: Biquad) {
    let mut f = filter;
    f.run(samples);
    samples.reverse();
    let mut f = filter;
    f.run(samples);
    samples.reverse();
}

/// Split-band de-esser: only the band above `deess_hz` is turned down,
/// and only while it is louder than the threshold. The split is
/// zero-phase, so the two bands add back to exactly the input when
/// nothing is turned down. Returns the share of the singing in which it
/// worked and the mean reduction while it did.
fn deess(x: &mut [f32], rate: u32, chain: &ChainSettings) -> (f32, f32) {
    let n = x.len();
    let mut low = x.to_vec();
    zero_phase(&mut low, Biquad::lowpass(rate, chain.deess_hz, std::f32::consts::FRAC_1_SQRT_2));
    let high: Vec<f32> = x.iter().zip(&low).map(|(a, b)| a - b).collect();
    let detector = pole(rate, 2.0);
    let (attack, release) = (pole(rate, 1.0), pole(rate, 40.0));
    let (mut power, mut whole, mut reduction) = (0.0f32, 0.0f32, 0.0f32);
    let (mut working, mut sum, mut singing) = (0usize, 0.0f64, 0usize);
    let loud = db_to_gain(STAGE_LEVEL_DB - 30.0).powi(2);
    let mut reductions = vec![0.0f32; n];
    for i in 0..n {
        power = detector * power + (1.0 - detector) * high[i] * high[i];
        whole = detector * whole + (1.0 - detector) * x[i] * x[i];
        let level = 10.0 * power.max(1e-20).log10();
        let wanted = ((level - chain.deess_threshold_db) * (1.0 - 1.0 / DEESS_RATIO)).clamp(0.0, chain.deess_max_db.max(0.0));
        let k = if wanted > reduction { attack } else { release };
        reduction = k * reduction + (1.0 - k) * wanted;
        reductions[i] = reduction;
        if whole > loud {
            singing += 1;
            if reduction > 0.5 {
                working += 1;
                sum += reduction as f64;
            }
        }
    }
    // A little ahead, so the start of an "s" is caught too.
    let ahead = (rate as f32 * 0.0015) as usize;
    for i in 0..n {
        x[i] = low[i] + high[i] * db_to_gain(-reductions[(i + ahead).min(n - 1)]);
    }
    let active = if singing > 0 { working as f32 / singing as f32 } else { 0.0 };
    (active, if working > 0 { (sum / working as f64) as f32 } else { 0.0 })
}

/// Frames of tail to leave room for after the voice ends.
fn tail_frames(rate: u32, chain: &ChainSettings) -> usize {
    let mut secs = 0.0f32;
    if chain.reverb && chain.reverb_mix > 0.0 {
        secs = secs.max(chain.reverb_predelay_ms / 1000.0 + 1.0 + 5.0 * chain.reverb_size.clamp(0.0, 1.0));
    }
    if chain.delay && chain.delay_mix > 0.0 {
        let fb = chain.delay_feedback.clamp(0.0, 0.9);
        // Echoes until they are 60 dB down.
        let repeats = if fb > 0.001 { (-60.0 / gain_to_db(fb)).ceil() + 1.0 } else { 1.0 };
        secs = secs.max(chain.delay_ms.max(1.0) / 1000.0 * repeats + 0.1);
    }
    (secs.min(8.0) * rate as f32) as usize
}

// ----------------------------------------------------------------- reverb

/// Lowpass-feedback comb filter (Schroeder/Moorer, as in Freeverb).
struct Comb {
    buffer: Vec<f32>,
    at: usize,
    store: f32,
}

impl Comb {
    fn new(len: usize) -> Self {
        Comb { buffer: vec![0.0; len.max(1)], at: 0, store: 0.0 }
    }

    #[inline]
    fn process(&mut self, input: f32, feedback: f32, damp: f32) -> f32 {
        let out = self.buffer[self.at];
        self.store = out * (1.0 - damp) + self.store * damp;
        if self.store.abs() < 1e-25 {
            self.store = 0.0;
        }
        self.buffer[self.at] = input + self.store * feedback;
        self.at = (self.at + 1) % self.buffer.len();
        out
    }
}

struct Allpass {
    buffer: Vec<f32>,
    at: usize,
}

impl Allpass {
    fn new(len: usize) -> Self {
        Allpass { buffer: vec![0.0; len.max(1)], at: 0 }
    }

    #[inline]
    fn process(&mut self, input: f32) -> f32 {
        let delayed = self.buffer[self.at];
        let out = delayed - input;
        let mut stored = input + delayed * 0.5;
        if stored.abs() < 1e-25 {
            stored = 0.0;
        }
        self.buffer[self.at] = stored;
        self.at = (self.at + 1) % self.buffer.len();
        out
    }
}

/// Delay lengths of the Freeverb design at 44.1 kHz.
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;
const REVERB_INPUT: f32 = 0.03;

/// Comb feedback for a room size.
fn room_feedback(size: f32) -> f32 {
    0.7 + 0.28 * size.clamp(0.0, 1.0)
}

/// Seconds the reverb of a room size takes to fall by 60 dB at low and
/// middle frequencies (the damping shortens it for the highs): each pass
/// round a comb, one average comb length, loses `feedback`.
pub fn reverb_time_secs(size: f32) -> f32 {
    let mean = COMBS.iter().sum::<usize>() as f32 / COMBS.len() as f32 / 44_100.0;
    -3.0 * mean / room_feedback(size).log10()
}

/// Gain that brings the reverb of a steady broadband sound to the level of
/// that sound: eight uncorrelated combs, each with power gain 1/(1-g^2),
/// then four of Freeverb's diffusers, which are not true allpasses: each
/// has impulse response -1, then 0.5^(k-1) every M samples, so a power
/// gain of 1 + 1/(1 - 0.25) = 7/3.
fn reverb_norm(feedback: f32) -> f32 {
    let combs = COMBS.len() as f32 * REVERB_INPUT * REVERB_INPUT / (1.0 - feedback * feedback);
    let diffusers = (7.0f32 / 3.0).powi(ALLPASSES.len() as i32);
    1.0 / (combs * diffusers).sqrt()
}

fn reverb(x: &[f32], rate: u32, chain: &ChainSettings, out: &mut [f32]) {
    let scale = |len: usize| ((len as f64 * rate as f64 / 44_100.0).round() as usize).max(1);
    let mut combs: [Vec<Comb>; 2] = [
        COMBS.iter().map(|l| Comb::new(scale(*l))).collect(),
        COMBS.iter().map(|l| Comb::new(scale(*l + SPREAD))).collect(),
    ];
    let mut allpasses: [Vec<Allpass>; 2] = [
        ALLPASSES.iter().map(|l| Allpass::new(scale(*l))).collect(),
        ALLPASSES.iter().map(|l| Allpass::new(scale(*l + SPREAD))).collect(),
    ];
    let feedback = room_feedback(chain.reverb_size);
    let damp = 0.4 * chain.reverb_damping.clamp(0.0, 1.0);
    let wet = chain.reverb_mix.max(0.0) * reverb_norm(feedback);
    let predelay = (chain.reverb_predelay_ms.max(0.0) / 1000.0 * rate as f32) as usize;
    // Low end kept out of the reverb so it does not muddy the mix.
    let mut send = Biquad::highpass(rate, 200.0, std::f32::consts::FRAC_1_SQRT_2);
    let frames = out.len() / 2;
    for i in 0..frames {
        let dry = if i >= predelay { x.get(i - predelay).copied().unwrap_or(0.0) } else { 0.0 };
        let input = send.process(dry) * REVERB_INPUT;
        for side in 0..2 {
            let mut acc = 0.0f32;
            for comb in combs[side].iter_mut() {
                acc += comb.process(input, feedback, damp);
            }
            for allpass in allpasses[side].iter_mut() {
                acc = allpass.process(acc);
            }
            out[i * 2 + side] += acc * wet;
        }
    }
}

/// Ping-pong echo: the first repeat on the left, the next on the right,
/// each a little darker than the last.
fn delay(x: &[f32], rate: u32, chain: &ChainSettings, out: &mut [f32]) {
    let d = ((chain.delay_ms.max(1.0) / 1000.0 * rate as f32) as usize).max(1);
    let fb = chain.delay_feedback.clamp(0.0, 0.9);
    if d >= out.len() / 2 {
        return;
    }
    let wet = chain.delay_mix.max(0.0);
    let mut left = vec![0.0f32; d];
    let mut right = vec![0.0f32; d];
    let mut to_left = Biquad::lowpass(rate, 5000.0, std::f32::consts::FRAC_1_SQRT_2);
    let mut to_right = to_left;
    let mut low = Biquad::highpass(rate, 150.0, std::f32::consts::FRAC_1_SQRT_2);
    let frames = out.len() / 2;
    for i in 0..frames {
        let at = i % d;
        let (l_tap, r_tap) = (left[at], right[at]);
        let input = low.process(x.get(i).copied().unwrap_or(0.0));
        // Each hop has its own filter state, and pays feedback once.
        left[at] = input + to_left.process(r_tap) * fb;
        right[at] = to_right.process(l_tap) * fb;
        out[i * 2] += l_tap * wet;
        out[i * 2 + 1] += r_tap * wet;
    }
}

// ---------------------------------------------------------------- limiter

/// Lookahead peak limiter for interleaved audio: no sample ends up above
/// `ceiling` (linear). Gain falls ahead of each peak over 5 ms and recovers
/// over about 80 ms. Returns the largest reduction, in dB (positive).
pub fn limit(samples: &mut [f32], channels: usize, rate: u32, ceiling: f32) -> f32 {
    let channels = channels.max(1);
    let n = samples.len() / channels;
    if n == 0 {
        return 0.0;
    }
    let need: Vec<f32> = samples
        .chunks_exact(channels)
        .map(|f| {
            let peak = f.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            if peak > ceiling { ceiling / peak } else { 1.0 }
        })
        .collect();
    if need.iter().all(|g| *g >= 1.0) {
        return 0.0;
    }
    let ahead = ((rate as f32 * 0.005) as usize).max(1);
    // Smallest required gain within `ahead` frames either side.
    let mut low = vec![1.0f32; n];
    let mut window: VecDeque<usize> = VecDeque::new();
    for i in 0..n + ahead {
        if i < n {
            while window.back().is_some_and(|&j| need[j] >= need[i]) {
                window.pop_back();
            }
            window.push_back(i);
        }
        if i >= ahead {
            let centre = i - ahead;
            while window.front().is_some_and(|&j| j + ahead < centre) {
                window.pop_front();
            }
            low[centre] = window.front().map_or(1.0, |&j| need[j]);
        }
    }
    // Recover slowly, never above what is needed.
    let recover = 1.0 - pole(rate, 80.0);
    let mut g = 1.0f32;
    for v in low.iter_mut() {
        g = (g + (1.0 - g) * recover).min(*v);
        *v = g;
    }
    // Smooth with a moving average half the window long: every value
    // averaged is at most what the centre frame needs.
    let half = ahead / 2;
    let mut prefix = vec![0.0f64; n + 1];
    for i in 0..n {
        prefix[i + 1] = prefix[i] + low[i] as f64;
    }
    let mut most = 1.0f32;
    for i in 0..n {
        let (from, to) = (i.saturating_sub(half), (i + half + 1).min(n));
        let gain = ((prefix[to] - prefix[from]) / (to - from) as f64) as f32;
        most = most.min(gain);
        for s in &mut samples[i * channels..(i + 1) * channels] {
            *s *= gain;
        }
    }
    -gain_to_db(most)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: u32 = 48_000;

    fn tone(hz: f32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(RATE as f32 * secs) as usize).map(|i| amp * (TAU * hz * i as f32 / RATE as f32).sin()).collect()
    }

    fn noise(len: usize, amp: f32, mut seed: u32) -> Vec<f32> {
        (0..len)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                amp * (seed as f32 / u32::MAX as f32 * 2.0 - 1.0)
            })
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    fn left(stereo: &[f32]) -> Vec<f32> {
        stereo.chunks_exact(2).map(|f| f[0]).collect()
    }

    /// Level of the dry voice in a centred stereo result, dBFS RMS.
    fn centred_db(stereo: &[f32]) -> f32 {
        gain_to_db(rms(&left(stereo)) * 2f32.sqrt())
    }

    #[test]
    fn filters_have_the_gain_they_promise() {
        let hp = Biquad::highpass(RATE, 100.0, std::f32::consts::FRAC_1_SQRT_2);
        assert!((hp.response_db(RATE, 100.0) + 3.01).abs() < 0.05);
        assert!(hp.response_db(RATE, 25.0) < -23.0, "12 dB/octave: two octaves down is about -24 dB");
        assert!(hp.response_db(RATE, 1000.0).abs() < 0.05);
        let peak = Biquad::peak(RATE, 3000.0, 1.0, 6.0);
        assert!((peak.response_db(RATE, 3000.0) - 6.0).abs() < 0.01);
        assert!(peak.response_db(RATE, 200.0).abs() < 0.3);
        let low = Biquad::low_shelf(RATE, 120.0, -4.0);
        assert!((low.response_db(RATE, 20.0) + 4.0).abs() < 0.2);
        assert!(low.response_db(RATE, 3000.0).abs() < 0.1);
        let high = Biquad::high_shelf(RATE, 10_000.0, 3.0);
        assert!((high.response_db(RATE, 20_000.0) - 3.0).abs() < 0.3);
        assert!(high.response_db(RATE, 500.0).abs() < 0.1);
        // And the running filter matches the computed response.
        let mut f = Biquad::peak(RATE, 3000.0, 1.0, 6.0);
        let mut x = tone(3000.0, 0.5, 0.1);
        f.run(&mut x);
        let got = gain_to_db(rms(&x[RATE as usize / 10..]) / rms(&tone(3000.0, 0.4, 0.1)));
        assert!((got - 6.0).abs() < 0.1, "{got}");
    }

    #[test]
    fn nothing_on_is_the_input_panned() {
        let x = tone(220.0, 0.5, 0.3);
        let (out, report) = process_vocal(&x, RATE, &ChainSettings::off(), 0.0);
        assert_eq!(out.len(), x.len() * 2);
        assert_eq!(report.tail_frames, 0);
        let centre = std::f32::consts::FRAC_1_SQRT_2;
        assert!(out.chunks_exact(2).zip(&x).all(|(f, s)| (f[0] - s * centre).abs() < 1e-6 && (f[1] - s * centre).abs() < 1e-6));
        // Hard left: all of it on the left.
        let (out, _) = process_vocal(&x, RATE, &ChainSettings::off(), -1.0);
        assert!(out.chunks_exact(2).zip(&x).all(|(f, s)| (f[0] - s).abs() < 1e-6 && f[1].abs() < 1e-6));
    }

    #[test]
    fn values_left_by_a_stepping_slider_still_match_their_preset() {
        let mut chain = ChainSettings::standard();
        chain.reverb_mix = 3.0 * 0.05;
        chain.eq_mid_hz = 60.0 * 50.0;
        assert!(chain.close_to(&ChainSettings::standard()));
        chain.reverb_mix = 0.16;
        assert!(!chain.close_to(&ChainSettings::standard()));
        assert!(!ChainSettings::off().close_to(&ChainSettings::clean()));
    }

    #[test]
    fn the_stated_reverb_time_is_the_decay_measured() {
        // Undamped, so every frequency decays like the lows the time is for.
        let chain = ChainSettings { reverb: true, reverb_size: 0.45, reverb_damping: 0.0, reverb_predelay_ms: 0.0, reverb_mix: 1.0, ..ChainSettings::off() };
        let mut x = vec![0.0; RATE as usize * 4];
        x[100] = 0.5;
        let (out, _) = process_vocal(&x, RATE, &chain, 0.0);
        let left: Vec<f32> = out.chunks_exact(2).map(|f| f[0]).collect();
        let block = RATE as usize / 20;
        let levels: Vec<f32> = left[RATE as usize / 4..].chunks(block).map(|c| 10.0 * (c.iter().map(|s| s * s).sum::<f32>() / c.len() as f32 + 1e-20).log10()).collect();
        let top = levels.iter().copied().fold(f32::MIN, f32::max);
        let a = levels.iter().position(|l| *l < top - 10.0).unwrap();
        let b = levels.iter().position(|l| *l < top - 40.0).unwrap();
        let measured = 60.0 / ((levels[a] - levels[b]) / ((b - a) as f32 * 0.05));
        let stated = reverb_time_secs(0.45);
        eprintln!("reverb time at size 0.45: measured {measured:.2} s, stated {stated:.2} s");
        assert!((measured / stated - 1.0).abs() < 0.25, "measured {measured} s, stated {stated} s");
        assert!(reverb_time_secs(0.0) < stated && stated < reverb_time_secs(1.0));
    }

    #[test]
    fn low_cut_removes_rumble_and_keeps_the_voice() {
        let chain = ChainSettings { low_cut: true, low_cut_hz: 100.0, ..ChainSettings::off() };
        let rumble = process_vocal(&tone(30.0, 1.0, 0.2), RATE, &chain, 0.0).0;
        let voice = process_vocal(&tone(400.0, 1.0, 0.2), RATE, &chain, 0.0).0;
        let skip = RATE as usize / 5 * 2;
        let (r, v) = (rms(&left(&rumble[skip..])), rms(&left(&voice[skip..])));
        let reference = 0.2 * std::f32::consts::FRAC_1_SQRT_2 * std::f32::consts::FRAC_1_SQRT_2;
        assert!(gain_to_db(r / reference) < -18.0, "rumble only {} dB down", gain_to_db(r / reference));
        assert!(gain_to_db(v / reference).abs() < 0.5);
    }

    #[test]
    fn calibration_puts_loud_singing_at_the_stage_level() {
        let chain = ChainSettings { comp: true, comp_threshold_db: 0.0, comp_ratio: 1.0, ..ChainSettings::off() };
        for amp in [0.01f32, 0.5] {
            let (out, report) = process_vocal(&tone(300.0, 1.0, amp), RATE, &chain, 0.0);
            let level = centred_db(&out);
            assert!((level - STAGE_LEVEL_DB).abs() < 0.5, "amp {amp}: {level} dBFS, gain {}", report.input_gain_db);
        }
    }

    #[test]
    fn the_gate_silences_the_gaps_and_keeps_the_singing() {
        // Noise 50 dB below the singing, then singing, then noise again.
        let mut x = noise(RATE as usize / 2, 0.001, 3);
        x.extend(tone(300.0, 1.0, 0.3));
        x.extend(noise(RATE as usize / 2, 0.001, 7));
        let chain = ChainSettings { gate: true, gate_db: -50.0, ..ChainSettings::off() };
        let (out, report) = process_vocal(&x, RATE, &chain, 0.0);
        let out = left(&out);
        let gap = &out[RATE as usize / 10..RATE as usize * 4 / 10];
        let gain = db_to_gain(report.input_gain_db) * std::f32::consts::FRAC_1_SQRT_2;
        assert!(gain_to_db(rms(gap) / (rms(&x[RATE as usize / 10..RATE as usize * 4 / 10]) * gain)) < -50.0);
        let sung = &out[RATE as usize / 2 + 2400..RATE as usize * 3 / 2 - 2400];
        let expected = rms(&x[RATE as usize / 2 + 2400..RATE as usize * 3 / 2 - 2400]) * gain;
        assert!(gain_to_db(rms(sung) / expected).abs() < 0.2);
        assert!(report.gate_closed > 0.4 && report.gate_closed < 0.6, "{}", report.gate_closed);
        let floor = report.noise_floor_db.unwrap();
        assert!(floor < -55.0 && floor > -80.0, "noise floor {floor}");
    }

    #[test]
    fn the_compressor_follows_its_ratio() {
        // After calibration the tone sits at -16 dBFS RMS; with the
        // threshold at -28 it is 12 dB over: at 4:1 it should come out
        // 9 dB lower (the soft knee does not reach that far).
        let chain = ChainSettings { comp: true, comp_threshold_db: -28.0, comp_ratio: 4.0, comp_attack_ms: 5.0, comp_release_ms: 100.0, ..ChainSettings::off() };
        let (out, report) = process_vocal(&tone(300.0, 1.5, 0.2), RATE, &chain, 0.0);
        let level = centred_db(&out[RATE as usize..RATE as usize * 3]);
        assert!((level - (STAGE_LEVEL_DB - 9.0)).abs() < 0.6, "{level}");
        assert!((report.comp_max_db - 9.0).abs() < 0.6 && report.comp_mean_db > 7.5, "{report:?}");
        // Below the threshold nothing happens.
        let gentle = ChainSettings { comp_threshold_db: -6.0, ..chain };
        let (_, report) = process_vocal(&tone(300.0, 1.0, 0.2), RATE, &gentle, 0.0);
        assert!(report.comp_max_db < 0.05, "{report:?}");
        assert!((compressor_curve(-40.0, -20.0, 4.0) + 40.0).abs() < 1e-6);
        assert!((compressor_curve(0.0, -20.0, 4.0) + 15.0).abs() < 1e-6);
    }

    #[test]
    fn the_de_esser_turns_down_hiss_not_vowels() {
        let chain = ChainSettings { comp: true, comp_threshold_db: 0.0, comp_ratio: 1.0, deess: true, deess_hz: 5000.0, deess_threshold_db: -30.0, deess_max_db: 8.0, ..ChainSettings::off() };
        let without = ChainSettings { deess: false, ..chain };
        // A vowel and an "s" at the same level.
        let mut x = tone(400.0, 0.6, 0.2);
        x.extend(tone(10_000.0, 0.6, 0.2));
        let (on, report) = process_vocal(&x, RATE, &chain, 0.0);
        let (off, _) = process_vocal(&x, RATE, &without, 0.0);
        let (on, off) = (left(&on), left(&off));
        let half = RATE as usize * 6 / 10;
        let vowel = gain_to_db(rms(&on[RATE as usize / 10..half - 2400]) / rms(&off[RATE as usize / 10..half - 2400]));
        let hiss = gain_to_db(rms(&on[half + 4800..]) / rms(&off[half + 4800..]));
        assert!(vowel.abs() < 0.3, "vowel changed by {vowel} dB");
        assert!(hiss < -6.0 && hiss > -8.5, "hiss changed by {hiss} dB");
        assert!(report.deess_active > 0.3 && report.deess_mean_db > 5.0, "{report:?}");
    }

    #[test]
    fn reverb_adds_a_wide_tail_at_the_level_asked_for() {
        let x = noise(RATE as usize, 0.1, 11);
        let chain = ChainSettings { reverb: true, reverb_size: 0.5, reverb_damping: 0.0, reverb_predelay_ms: 20.0, reverb_mix: 1.0, ..ChainSettings::off() };
        let (out, report) = process_vocal(&x, RATE, &chain, 0.0);
        assert!(report.tail_frames > RATE as usize, "tail of {} frames", report.tail_frames);
        assert_eq!(out.len(), (x.len() + report.tail_frames) * 2);
        // The tail is there, decaying, and differs between the sides.
        let tail: Vec<f32> = out[x.len() * 2..].to_vec();
        let (l, r): (Vec<f32>, Vec<f32>) = tail.chunks_exact(2).map(|f| (f[0], f[1])).unzip();
        let early = rms(&l[..RATE as usize / 10]);
        let late = rms(&l[RATE as usize / 2..RATE as usize * 6 / 10]);
        assert!(early > 0.005 && late < early / 4.0, "early {early}, late {late}");
        let corr = l.iter().zip(&r).map(|(a, b)| a * b).sum::<f32>() / (rms(&l) * rms(&r) * l.len() as f32);
        assert!(corr.abs() < 0.5, "left and right too alike: {corr}");
        // At mix 1 the reverb of steady noise is about as loud as the
        // noise (within a few dB: damping and the 200 Hz send filter).
        let steady = &out[RATE as usize / 2 * 2..RATE as usize * 2];
        let wet: Vec<f32> = steady.chunks_exact(2).zip(&x[RATE as usize / 2..]).map(|(f, s)| f[0] - s * std::f32::consts::FRAC_1_SQRT_2).collect();
        let level = gain_to_db(rms(&wet) / rms(&x[RATE as usize / 2..]));
        assert!(level.abs() < 3.0, "reverb at {level} dB against the dry");
    }

    #[test]
    fn fx_regression_sparse_singing_keeps_the_same_calibration() {
        let chain = ChainSettings { gate: true, gate_db: -45.0, comp: true, ..ChainSettings::off() };
        let note = tone(300.0, 0.2, 0.3);
        let (_, note_report) = process_vocal(&note, RATE, &chain, 0.0);
        let mut x = noise(4 * RATE as usize, 0.001, 31);
        x[RATE as usize..RATE as usize + note.len()].copy_from_slice(&note);
        let (_, report) = process_vocal(&x, RATE, &chain, 0.0);
        eprintln!("gain={} dB, solo={} dB, gate closed={}", report.input_gain_db, note_report.input_gain_db, report.gate_closed);
        assert!((report.input_gain_db - note_report.input_gain_db).abs() < 1.0);
        assert!(report.gate_closed > 0.75);
    }

    #[test]
    fn fx_regression_delay_matches_feedback() {
        let mut x = tone(800.0, 0.05, 0.3);
        x.resize(RATE as usize * 2, 0.0);
        let mut max_error = 0.0f32;
        for fb in [0.0, 0.25, 0.5, 0.9] {
            let chain = ChainSettings { delay: true, delay_ms: 250.0, delay_feedback: fb, delay_mix: 0.5, ..ChainSettings::off() };
            let (out, _) = process_vocal(&x, RATE, &chain, 0.0);
            let echo = |n: usize| {
                let start = n * RATE as usize / 4;
                rms(&(start + 720..start + 1920).map(|i| out[i * 2 + (n - 1) % 2]).collect::<Vec<_>>())
            };
            let levels = [echo(1), echo(2), echo(3), echo(4)];
            eprintln!("delay={fb}, RMS={levels:?}");
            assert!(levels[0] > 0.1);
            for e in levels.windows(2) {
                max_error = max_error.max((e[1] - fb * e[0]).abs() / levels[0]);
            }
        }
        assert!(max_error < 0.002, "echo gain error {max_error}");
    }

    #[test]
    fn fx_regression_capped_tail_ends_smoothly() {
        let x = tone(440.0, 0.3556, 0.5);
        let chain = ChainSettings { delay: true, delay_ms: 1000.0, delay_feedback: 0.9, delay_mix: 0.6, ..ChainSettings::off() };
        let (out, report) = process_vocal(&x, RATE, &chain, 0.0);
        let last = out[out.len() - 2].abs().max(out[out.len() - 1].abs());
        eprintln!("last={last}, tail={}", report.tail_frames);
        assert!(report.tail_frames <= RATE as usize * 8);
        assert!(rms(&out[out.len() - 9600..out.len() - 4800]) > 0.04);
        assert!(last < 0.001);
    }

    #[test]
    fn delay_repeats_left_then_right() {
        let mut x = vec![0.0f32; RATE as usize];
        x[100] = 1.0;
        let chain = ChainSettings { delay: true, delay_ms: 250.0, delay_feedback: 0.5, delay_mix: 0.5, ..ChainSettings::off() };
        let (out, _) = process_vocal(&x, RATE, &chain, 0.0);
        let d = RATE as usize / 4;
        let around = |at: usize, side: usize| (at.saturating_sub(40)..at + 40).map(|i| out[i * 2 + side].abs()).fold(0.0f32, f32::max);
        assert!(around(100 + d, 0) > 0.2 && around(100 + d, 1) < 0.01, "first echo left");
        // The impulse darkens on each hop. Compare each peak with its
        // filtered impulse response, including the 0.5 feedback per hop.
        let mut reference = x[..140].to_vec();
        Biquad::highpass(RATE, 150.0, std::f32::consts::FRAC_1_SQRT_2).run(&mut reference);
        for (n, side) in [(2, 1), (3, 0)] {
            Biquad::lowpass(RATE, 5000.0, std::f32::consts::FRAC_1_SQRT_2).run(&mut reference);
            let peak = reference.iter().map(|s| s.abs()).fold(0.0f32, f32::max) * 0.5f32.powi(n as i32);
            assert!((around(100 + n * d, side) - peak).abs() < 1e-5);
            assert!(around(100 + n * d, 1 - side) < 0.01);
        }
    }

    #[test]
    fn the_limiter_holds_the_ceiling_without_touching_quiet_parts() {
        let mut x: Vec<f32> = tone(200.0, 1.0, 0.3).into_iter().flat_map(|s| [s, s]).collect();
        // A loud burst in the middle.
        for f in x[RATE as usize..RATE as usize + 960].iter_mut() {
            *f *= 4.0;
        }
        let before = x.clone();
        let most = limit(&mut x, 2, RATE, 0.5);
        assert!(x.iter().all(|s| s.abs() <= 0.5 + 1e-6), "peak {}", x.iter().fold(0.0f32, |m, s| m.max(s.abs())));
        assert!(most > 7.0 && most < 8.5, "reduction {most}");
        // Far from the burst the signal is untouched.
        assert!(x[..RATE as usize / 2].iter().zip(&before).all(|(a, b)| (a - b).abs() < 1e-6));
        let mut quiet = tone(200.0, 0.2, 0.1);
        let copy = quiet.clone();
        assert_eq!(limit(&mut quiet, 1, RATE, 0.5), 0.0);
        assert_eq!(quiet, copy);
    }

    #[test]
    fn noise_reduction_runs_first_and_reports_on_the_chain_scale() {
        // A quiet hiss, then a tone, then hiss again.
        let mut x = noise(RATE as usize, 0.003, 5);
        x.extend(tone(300.0, 2.0, 0.2).iter().zip(noise(RATE as usize * 2, 0.003, 6)).map(|(a, b)| a + b));
        x.extend(noise(RATE as usize, 0.003, 7));
        let comp = ChainSettings { comp: true, comp_threshold_db: 0.0, comp_ratio: 1.0, ..ChainSettings::off() };
        let with = ChainSettings { denoise: true, denoise_db: 12.0, ..comp };
        assert!(ChainSettings { comp: false, ..with }.any(), "noise reduction alone is processing");
        let (plain, plain_report) = process_vocal(&x, RATE, &comp, 0.0);
        let (cleaned, report) = process_vocal(&x, RATE, &with, 0.0);
        assert!(plain_report.denoise.is_none());
        let d = report.denoise.expect("a report");
        assert_eq!(d.outcome, crate::denoise::Outcome::Reduced);
        // Its levels are on the same scale as the noise floor the chain
        // reports (after calibration), and that floor is the cleaned one.
        let gain = report.input_gain_db;
        let pause = |y: &[f32]| gain_to_db(rms(&left(&y[RATE as usize / 5 * 2..RATE as usize * 8 / 10 * 2])) * 2f32.sqrt());
        assert!((d.before_db.unwrap() - pause(&plain)).abs() < 1.0, "{d:?} vs {}", pause(&plain));
        assert!((d.after_db.unwrap() - pause(&cleaned)).abs() < 1.0, "{d:?} vs {}", pause(&cleaned));
        assert!(report.noise_floor_db.unwrap() < plain_report.noise_floor_db.unwrap() - 9.0);
        assert!((gain - plain_report.input_gain_db).abs() < 0.2, "the singing sets the calibration either way");
        // Presets leave it alone and are still recognised with it on.
        assert!(ChainSettings { denoise: true, ..ChainSettings::standard() }.close_to(&ChainSettings::standard()));
    }

    #[test]
    fn each_console_control_changes_rendered_samples_on_suitable_material() {
        // Sustained noise, gaps, plosives, stepped dynamics, vowel and sibilance.
        let rate = RATE as usize;
        let mut x = noise(3 * rate, 0.003, 5);
        for (i, v) in x.iter_mut().enumerate().take(5 * rate / 2).skip(rate / 2) {
            let time = i as f32 / RATE as f32;
            let phase = time * TAU;
            let amp = match i / (rate / 5) % 4 { 0 => 0.02, 1 => 0.10, _ => 0.31 };
            let hiss = if i % rate < rate / 3 { 0.19 } else { 0.004 };
            *v += amp * ((phase * 220.).sin() + 0.4 * (phase * 70.).sin() + 0.35 * (phase * 1800.).sin())
                + hiss * ((phase * 8200.).sin() + 0.5 * (phase * 5100.).sin());
        }
        let mut passed = 0;
        let mut check = |name: &str, a: ChainSettings, b: ChainSettings| {
            let (before, _) = process_vocal(&x, RATE, &a, 0.);
            let (after, _) = process_vocal(&x, RATE, &b, 0.);
            assert!(before.iter().chain(&after).all(|s| s.is_finite()));
            let n = before.len().min(after.len());
            let diff = before.iter().zip(&after).map(|(x, y)| ((x - y) as f64).powi(2)).sum::<f64>();
            let rms = (diff / n as f64).sqrt();
            println!("{name}: RMS difference {rms:.8}");
            assert!(rms > 1e-6, "inaudible sample difference in {name}: {rms}");
            passed += 1;
        };
        macro_rules! stage {
            ($flag:ident, $($field:ident = $value:expr),+) => {{
                let off = ChainSettings::off();
                let on = ChainSettings { $flag: true, ..off };
                check(stringify!($flag), off, on);
                $(check(stringify!($field), on, ChainSettings { $field: $value, ..on });)+
            }};
        }
        stage!(denoise, denoise_db = 4.);
        stage!(low_cut, low_cut_hz = 200.);
        stage!(gate, gate_db = -28.);
        stage!(eq, eq_low_db = 6., eq_mid_db = -6., eq_mid_hz = 1000., eq_high_db = -4.);
        stage!(comp, comp_threshold_db = -35., comp_ratio = 8., comp_attack_ms = 35., comp_release_ms = 380.);
        stage!(deess, deess_hz = 3800., deess_threshold_db = -16., deess_max_db = 2.);
        stage!(reverb, reverb_size = 0.9, reverb_damping = 0.1, reverb_predelay_ms = 50., reverb_mix = 0.32);
        stage!(delay, delay_ms = 130., delay_feedback = 0.5, delay_mix = 0.45);
        assert_eq!(passed, 29);
    }

    #[test]
    fn presets_are_distinct_and_off_is_off() {
        assert!(!ChainSettings::off().any());
        for preset in [ChainSettings::clean(), ChainSettings::standard(), ChainSettings::spacious()] {
            assert!(preset.any() && preset.comp && preset.low_cut);
        }
        assert!(!ChainSettings::clean().reverb && ChainSettings::standard().reverb && ChainSettings::spacious().delay);
        // Serialised settings missing new fields still load.
        let partial: ChainSettings = serde_json::from_str(r#"{"reverb": true, "reverb_mix": 0.3}"#).unwrap();
        assert!(partial.reverb && partial.reverb_mix == 0.3 && !partial.comp);
        assert!(!partial.denoise && partial.denoise_db == 12.0, "settings saved before noise reduction existed");
        assert!([ChainSettings::off(), ChainSettings::clean(), ChainSettings::standard(), ChainSettings::spacious()].iter().all(|p| !p.denoise));
    }
}
