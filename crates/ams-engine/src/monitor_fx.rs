//! Ear-monitoring effects: how the singer hears their own voice in the
//! headphones while singing. Five presets, each a tone (EQ), gentle
//! compression and a space (a room, echoes, for one of them a slow chorus);
//! the ambience control of the deck sets how much of the space is heard.
//! What is recorded is never touched: this is only what is heard.
//!
//! All of it runs in the output callback, a sample at a time: no
//! allocation and no locks there; every buffer is made when the deck
//! opens. No latency is added: the EQ and the compressor have no look-ahead
//! and the space is added beside the voice, never in its way.
//!
//! Switching presets must not click, nor swell. There are two complete
//! effect chains ("slots"). A new preset is set up on the idle slot, its
//! compressor already holding the level the old one measured, and over
//! 40 ms the voice is faded out of the old slot and into the new one. The
//! fade comes after the compressors (faded before them, each would turn up
//! its own fading voice, and for a moment both would be heard almost in
//! full). The old slot keeps running with silence going into its space, so
//! its reverb and echoes ring out as they would have, instead of being cut
//! off; once they have died away it stops. Should a third preset be wanted
//! before then, the ringing slot is faded out over 40 ms first, and then
//! set up anew; if it is the preset wanted back, it is simply faded in
//! again.
//!
//! Last comes a limiter, after the monitor volume: compression with its
//! make-up gain, a tone that lifts the presence and a space added on top
//! can take the peaks of a loud voice past those that went in, and nothing
//! after this guards the singer's ears. It has no look-ahead (no latency)
//! and touches nothing below -1 dBFS. It also stops feedback (see
//! [`crate::ceiling`]).
//!
//! The preset in use is chosen for the whole program (like the devices):
//! [`choose_monitor_preset`].

#[cfg(test)]
use crate::ceiling::CEILING;
use crate::care::Care;
use crate::ceiling::Ceiling;
use ams_dsp::fx::{compressor_curve, Biquad};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// One way of hearing yourself. The levels of the space are those at
/// ambience 1; the deck's ambience control (0..1) scales them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorPreset {
    /// The name settings store it under.
    pub key: &'static str,
    /// Where the ambience control is put when this preset is chosen.
    pub ambience: f32,
    /// Tone. A frequency of 0 means that filter is not used.
    low_cut_hz: f32,
    high_cut_hz: f32,
    /// Shelf below 180 Hz.
    warmth_db: f32,
    presence_db: f32,
    presence_hz: f32,
    /// Shelf above 10 kHz.
    air_db: f32,
    /// Compression; a ratio of 1 means none.
    comp_threshold_db: f32,
    comp_ratio: f32,
    comp_attack_ms: f32,
    comp_release_ms: f32,
    makeup_db: f32,
    /// The room: 0 (small) ..= 1 (very large), how dark its tail is, how
    /// long before it starts, and its level (1 = as loud as the voice).
    room_size: f32,
    room_damping: f32,
    room_predelay_ms: f32,
    room_level: f32,
    /// Echoes, left and right in turn, each darker than the last.
    echo_ms: f32,
    echo_feedback: f32,
    echo_level: f32,
    echo_tone_hz: f32,
    /// A slow chorus: two slightly detuned copies, one in each ear.
    chorus_level: f32,
}

const PLAIN: MonitorPreset = MonitorPreset {
    key: "",
    ambience: 0.0,
    low_cut_hz: 0.0,
    high_cut_hz: 0.0,
    warmth_db: 0.0,
    presence_db: 0.0,
    presence_hz: 3000.0,
    air_db: 0.0,
    comp_threshold_db: 0.0,
    comp_ratio: 1.0,
    comp_attack_ms: 10.0,
    comp_release_ms: 100.0,
    makeup_db: 0.0,
    room_size: 0.15,
    room_damping: 0.5,
    room_predelay_ms: 0.0,
    room_level: 0.0,
    echo_ms: 250.0,
    echo_feedback: 0.0,
    echo_level: 0.0,
    echo_tone_hz: 5000.0,
    chorus_level: 0.0,
};

/// The presets, in the order they are offered: dry, KTV, studio, distant,
/// ethereal.
pub const MONITOR_PRESETS: [MonitorPreset; 5] = [
    // The voice as the microphone hears it: no tone, no compression. The
    // ambience control adds a small plain room; at 0 it is fully dry.
    MonitorPreset { key: "dry", ambience: 0.0, room_size: 0.15, room_damping: 0.5, room_level: 0.9, ..PLAIN },
    // A karaoke room: brighter and held steady, a lively hall and a
    // repeating echo.
    MonitorPreset {
        key: "ktv",
        ambience: 0.45,
        low_cut_hz: 100.0,
        warmth_db: 1.5,
        presence_db: 3.0,
        presence_hz: 3000.0,
        air_db: 3.0,
        comp_threshold_db: -26.0,
        comp_ratio: 3.0,
        comp_attack_ms: 4.0,
        comp_release_ms: 120.0,
        makeup_db: 4.0,
        room_size: 0.6,
        room_damping: 0.35,
        room_predelay_ms: 25.0,
        room_level: 0.9,
        echo_ms: 180.0,
        echo_feedback: 0.35,
        echo_level: 0.45,
        echo_tone_hz: 3500.0,
        ..PLAIN
    },
    // Close and clean: a little clarity and air, light compression, a
    // small bright room.
    MonitorPreset {
        key: "studio",
        ambience: 0.3,
        low_cut_hz: 80.0,
        presence_db: 1.5,
        presence_hz: 4000.0,
        air_db: 2.0,
        comp_threshold_db: -22.0,
        comp_ratio: 2.5,
        comp_attack_ms: 8.0,
        comp_release_ms: 100.0,
        makeup_db: 2.5,
        room_size: 0.3,
        room_damping: 0.55,
        room_predelay_ms: 12.0,
        room_level: 0.8,
        ..PLAIN
    },
    // Far away: thin at both ends and softened, a large dark hall that
    // starts late, and a long echo.
    MonitorPreset {
        key: "distant",
        ambience: 0.55,
        low_cut_hz: 180.0,
        high_cut_hz: 6500.0,
        warmth_db: -2.0,
        presence_db: -1.5,
        presence_hz: 2500.0,
        comp_threshold_db: -24.0,
        comp_ratio: 2.0,
        comp_attack_ms: 15.0,
        comp_release_ms: 200.0,
        makeup_db: 3.0,
        room_size: 0.8,
        room_damping: 0.6,
        room_predelay_ms: 70.0,
        room_level: 1.1,
        echo_ms: 380.0,
        echo_feedback: 0.42,
        echo_level: 0.4,
        echo_tone_hz: 2500.0,
        ..PLAIN
    },
    // Airy and floating: lots of air, a very long bright hall, a soft
    // echo and a slow chorus.
    MonitorPreset {
        key: "ethereal",
        ambience: 0.6,
        low_cut_hz: 150.0,
        warmth_db: -1.0,
        presence_db: 1.0,
        presence_hz: 5000.0,
        air_db: 5.0,
        comp_threshold_db: -24.0,
        comp_ratio: 2.5,
        comp_attack_ms: 10.0,
        comp_release_ms: 150.0,
        makeup_db: 3.0,
        room_size: 0.9,
        room_damping: 0.12,
        room_predelay_ms: 45.0,
        room_level: 1.1,
        echo_ms: 260.0,
        echo_feedback: 0.5,
        echo_level: 0.3,
        echo_tone_hz: 7000.0,
        chorus_level: 0.45,
        ..PLAIN
    },
];

/// The preset of that name.
pub fn monitor_preset(key: &str) -> Option<&'static MonitorPreset> {
    MONITOR_PRESETS.iter().find(|p| p.key == key)
}

static CHOSEN: AtomicU32 = AtomicU32::new(0);

/// Monitor with the preset of that name from now on, in every deck (an
/// unknown name means the first, dry). Takes effect at the next output
/// block, crossfaded.
pub fn choose_monitor_preset(key: &str) {
    let index = MONITOR_PRESETS.iter().position(|p| p.key == key).unwrap_or(0);
    CHOSEN.store(index as u32, Relaxed);
}

/// Index of the preset chosen for the program.
pub(crate) fn chosen() -> usize {
    CHOSEN.load(Relaxed) as usize
}

/// How long a switch of preset takes.
const CROSSFADE_SECS: f32 = 0.04;
/// A slot that has gone this quiet for a tenth of a second has rung out.
const QUIET: f32 = 1e-5;
/// Kept on the filters' inputs, alternating in sign: inaudible (-360 dB),
/// but it keeps their state from decaying into denormal numbers, which
/// are slow to compute with, during long silences.
const ANTI_DENORMAL: f32 = 1e-18;
/// Longest predelay, echo and chorus delay the buffers are made for.
const MAX_PREDELAY_SECS: f32 = 0.15;
const MAX_ECHO_SECS: f32 = 0.6;
const CHORUS_SECS: f32 = 0.014;
const CHORUS_DEPTH_SECS: f32 = 0.004;
const CHORUS_HZ: f32 = 0.35;

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Coefficient of a one-pole smoother with time constant `ms`.
fn pole(rate: u32, ms: f32) -> f32 {
    (-1.0 / (ms.max(0.01) / 1000.0 * rate as f32)).exp()
}

/// A value moving in a straight line to where it is sent.
#[derive(Clone, Copy, Debug)]
struct Ramp {
    value: f32,
    target: f32,
    step: f32,
}

impl Ramp {
    fn at(value: f32) -> Self {
        Ramp { value, target: value, step: 0.0 }
    }

    fn to(&mut self, target: f32, samples: f32) {
        self.target = target;
        self.step = (target - self.value) / samples.max(1.0);
    }

    #[inline]
    fn next(&mut self) -> f32 {
        if self.value != self.target {
            self.value += self.step;
            if (self.step >= 0.0 && self.value >= self.target) || (self.step < 0.0 && self.value <= self.target) {
                self.value = self.target;
            }
        }
        self.value
    }

    fn done(&self) -> bool {
        self.value == self.target
    }
}

/// A delay line.
struct Line {
    buf: Vec<f32>,
    at: usize,
}

impl Line {
    fn new(len: usize) -> Self {
        Line { buf: vec![0.0; len.max(2)], at: 0 }
    }

    fn clear(&mut self) {
        self.buf.fill(0.0);
        self.at = 0;
    }

    #[inline]
    fn push(&mut self, x: f32) {
        self.buf[self.at] = x;
        self.at = (self.at + 1) % self.buf.len();
    }

    /// The sample pushed `delay` samples ago (fractional: interpolated),
    /// `delay` at least 1.
    #[inline]
    fn read(&self, delay: f32) -> f32 {
        let len = self.buf.len();
        let d = delay.clamp(1.0, (len - 1) as f32);
        let whole = d as usize;
        let frac = d - whole as f32;
        let a = self.buf[(self.at + len - whole) % len];
        let b = self.buf[(self.at + len - whole - 1) % len];
        a + (b - a) * frac
    }
}

/// Lowpass-feedback comb filter (Schroeder and Moorer, as in Freeverb).
struct Comb {
    buf: Vec<f32>,
    at: usize,
    store: f32,
}

impl Comb {
    #[inline]
    fn process(&mut self, x: f32, feedback: f32, damp: f32) -> f32 {
        let out = self.buf[self.at];
        self.store = out * (1.0 - damp) + self.store * damp;
        if self.store.abs() < 1e-25 {
            self.store = 0.0;
        }
        self.buf[self.at] = x + self.store * feedback;
        self.at = (self.at + 1) % self.buf.len();
        out
    }
}

/// Freeverb's diffuser.
struct Pass {
    buf: Vec<f32>,
    at: usize,
}

impl Pass {
    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let delayed = self.buf[self.at];
        let mut stored = x + delayed * 0.5;
        if stored.abs() < 1e-25 {
            stored = 0.0;
        }
        self.buf[self.at] = stored;
        self.at = (self.at + 1) % self.buf.len();
        delayed - x
    }
}

/// Freeverb's delay lengths at 44.1 kHz, and the right side's offset.
const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const PASSES: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;
const ROOM_INPUT: f32 = 0.03;

/// A stereo room (Freeverb): eight combs and four diffusers a side.
struct Room {
    combs: [[Comb; 8]; 2],
    passes: [[Pass; 4]; 2],
    pre: Line,
    predelay: f32,
    feedback: f32,
    damp: f32,
    /// Brings the room of a steady sound to the level of that sound.
    norm: f32,
}

impl Room {
    fn new(rate: u32) -> Self {
        let scale = |len: usize| ((len as f64 * rate as f64 / 44_100.0).round() as usize).max(1);
        Room {
            combs: std::array::from_fn(|side| std::array::from_fn(|i| Comb { buf: vec![0.0; scale(COMBS[i] + side * SPREAD)], at: 0, store: 0.0 })),
            passes: std::array::from_fn(|side| std::array::from_fn(|i| Pass { buf: vec![0.0; scale(PASSES[i] + side * SPREAD)], at: 0 })),
            pre: Line::new((rate as f32 * MAX_PREDELAY_SECS) as usize + 2),
            predelay: 1.0,
            feedback: 0.7,
            damp: 0.2,
            norm: 1.0,
        }
    }

    fn set(&mut self, rate: u32, p: &MonitorPreset) {
        for side in &mut self.combs {
            for c in side.iter_mut() {
                c.buf.fill(0.0);
                (c.at, c.store) = (0, 0.0);
            }
        }
        for side in &mut self.passes {
            for a in side.iter_mut() {
                a.buf.fill(0.0);
                a.at = 0;
            }
        }
        self.pre.clear();
        self.predelay = (p.room_predelay_ms / 1000.0 * rate as f32).max(1.0);
        self.feedback = 0.7 + 0.28 * p.room_size.clamp(0.0, 1.0);
        self.damp = 0.4 * p.room_damping.clamp(0.0, 1.0);
        // Eight uncorrelated combs, each with power gain 1/(1 - g^2), then
        // four diffusers of power gain 7/3 each (see `fx::reverb_norm`).
        let combs = COMBS.len() as f32 * ROOM_INPUT * ROOM_INPUT / (1.0 - self.feedback * self.feedback);
        self.norm = 1.0 / (combs * (7.0f32 / 3.0).powi(PASSES.len() as i32)).sqrt();
    }

    #[inline]
    fn process(&mut self, x: f32) -> (f32, f32) {
        self.pre.push(x);
        let input = self.pre.read(self.predelay) * ROOM_INPUT;
        let mut out = [0.0f32; 2];
        for (side, o) in out.iter_mut().enumerate() {
            let mut acc = 0.0;
            for comb in self.combs[side].iter_mut() {
                acc += comb.process(input, self.feedback, self.damp);
            }
            for pass in self.passes[side].iter_mut() {
                acc = pass.process(acc);
            }
            *o = acc * self.norm;
        }
        (out[0], out[1])
    }
}

/// Echoes, the first on the left, the next on the right, each darker.
struct Echo {
    left: Vec<f32>,
    right: Vec<f32>,
    at: usize,
    len: usize,
    feedback: f32,
    tone: f32,
    low: f32,
}

impl Echo {
    fn new(rate: u32) -> Self {
        let most = (rate as f32 * MAX_ECHO_SECS) as usize + 1;
        Echo { left: vec![0.0; most], right: vec![0.0; most], at: 0, len: 1, feedback: 0.0, tone: 0.0, low: 0.0 }
    }

    fn set(&mut self, rate: u32, p: &MonitorPreset) {
        self.left.fill(0.0);
        self.right.fill(0.0);
        self.at = 0;
        self.len = ((p.echo_ms / 1000.0 * rate as f32) as usize).clamp(1, self.left.len());
        self.feedback = p.echo_feedback.clamp(0.0, 0.9);
        self.tone = 1.0 - pole(rate, 1000.0 / (std::f32::consts::TAU * p.echo_tone_hz.max(100.0)));
        self.low = 0.0;
    }

    #[inline]
    fn process(&mut self, x: f32) -> (f32, f32) {
        let (l, r) = (self.left[self.at], self.right[self.at]);
        self.low += (r - self.low) * self.tone;
        if self.low.abs() < 1e-25 {
            self.low = 0.0;
        }
        self.left[self.at] = x + self.low * self.feedback;
        self.right[self.at] = l;
        self.at = (self.at + 1) % self.len;
        (l, r)
    }
}

/// Two copies of the voice, delayed by about 14 ms and swaying ±4 ms in
/// opposite directions, one in each ear.
struct Chorus {
    line: Line,
    phase: f32,
    step: f32,
    base: f32,
    depth: f32,
}

impl Chorus {
    fn new(rate: u32) -> Self {
        let r = rate as f32;
        Chorus { line: Line::new((r * (CHORUS_SECS + CHORUS_DEPTH_SECS)) as usize + 4), phase: 0.0, step: std::f32::consts::TAU * CHORUS_HZ / r, base: r * CHORUS_SECS, depth: r * CHORUS_DEPTH_SECS }
    }

    fn clear(&mut self) {
        self.line.clear();
        self.phase = 0.0;
    }

    #[inline]
    fn process(&mut self, x: f32) -> (f32, f32) {
        self.line.push(x);
        self.phase = (self.phase + self.step) % std::f32::consts::TAU;
        let sway = self.phase.sin() * self.depth;
        (self.line.read(self.base + sway), self.line.read(self.base - sway))
    }
}

/// One complete effect chain, set up for one preset.
struct Chain {
    rate: u32,
    filters: [Biquad; 5],
    filter_count: usize,
    comp: bool,
    threshold_db: f32,
    ratio: f32,
    detector: f32,
    attack: f32,
    release: f32,
    makeup_db: f32,
    power: f32,
    reduction_db: f32,
    send: Biquad,
    room: Room,
    room_level: f32,
    echo: Echo,
    echo_level: f32,
    chorus: Chorus,
    chorus_level: f32,
    dither: f32,
}

impl Chain {
    fn new(rate: u32) -> Self {
        let flat = Biquad::peak(rate, 1000.0, 1.0, 0.0);
        Chain {
            rate,
            filters: [flat; 5],
            filter_count: 0,
            comp: false,
            threshold_db: 0.0,
            ratio: 1.0,
            detector: pole(rate, 5.0),
            attack: 0.0,
            release: 0.0,
            makeup_db: 0.0,
            power: 0.0,
            reduction_db: 0.0,
            send: Biquad::highpass(rate, 200.0, std::f32::consts::FRAC_1_SQRT_2),
            room: Room::new(rate),
            room_level: 0.0,
            echo: Echo::new(rate),
            echo_level: 0.0,
            chorus: Chorus::new(rate),
            chorus_level: 0.0,
            dither: ANTI_DENORMAL,
        }
    }

    /// Set up for `p`, starting from silence. Allocation-free: it may run
    /// in the audio callback. See [`Chain::prime`].
    fn set(&mut self, p: &MonitorPreset) {
        let rate = self.rate;
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let wanted = [
            (p.low_cut_hz > 0.0).then(|| Biquad::highpass(rate, p.low_cut_hz, q)),
            (p.warmth_db.abs() > 0.01).then(|| Biquad::low_shelf(rate, 180.0, p.warmth_db)),
            (p.presence_db.abs() > 0.01).then(|| Biquad::peak(rate, p.presence_hz, 1.0, p.presence_db)),
            (p.air_db.abs() > 0.01).then(|| Biquad::high_shelf(rate, 10_000.0, p.air_db)),
            (p.high_cut_hz > 0.0).then(|| Biquad::lowpass(rate, p.high_cut_hz, q)),
        ];
        self.filter_count = 0;
        for filter in wanted.into_iter().flatten() {
            self.filters[self.filter_count] = filter;
            self.filter_count += 1;
        }
        self.comp = p.comp_ratio > 1.0;
        (self.threshold_db, self.ratio, self.makeup_db) = (p.comp_threshold_db, p.comp_ratio, p.makeup_db);
        (self.attack, self.release) = (pole(rate, p.comp_attack_ms), pole(rate, p.comp_release_ms));
        (self.power, self.reduction_db) = (0.0, 0.0);
        self.send = Biquad::highpass(rate, 200.0, q);
        self.room.set(rate, p);
        self.room_level = p.room_level;
        self.echo.set(rate, p);
        self.echo_level = p.echo_level;
        self.chorus.clear();
        self.chorus_level = p.chorus_level;
    }

    /// Start the level detector at `power` (another chain's), and the
    /// compressor where it would have settled for it: a voice faded in
    /// mid-note is then compressed from its first sample, not let through
    /// with the full make-up gain until the attack has caught up.
    fn prime(&mut self, power: f32) {
        self.power = power;
        let level = 10.0 * power.max(1e-20).log10();
        self.reduction_db = if self.comp { level - compressor_curve(level, self.threshold_db, self.ratio) } else { 0.0 };
    }

    /// The voice in; the voice with its space, left and right. `gain`
    /// fades the voice in or out of this chain, after the dynamics and
    /// before the space; `wet` scales the space.
    #[inline]
    fn process(&mut self, x: f32, gain: f32, wet: f32) -> (f32, f32) {
        let mut v = x;
        if self.filter_count > 0 {
            v += self.dither;
            for f in &mut self.filters[..self.filter_count] {
                v = f.process(v);
            }
        }
        // The level is followed even without compression, for the next
        // chain to start from (see `prime`).
        self.power = self.detector * self.power + (1.0 - self.detector) * v * v;
        if self.power < 1e-30 {
            self.power = 0.0;
        }
        if self.comp {
            let level = 10.0 * self.power.max(1e-20).log10();
            let wanted = level - compressor_curve(level, self.threshold_db, self.ratio);
            let k = if wanted > self.reduction_db { self.attack } else { self.release };
            self.reduction_db = k * self.reduction_db + (1.0 - k) * wanted;
            v *= db_to_gain(self.makeup_db - self.reduction_db);
        }
        v *= gain;
        let send = self.send.process(v + self.dither);
        self.dither = -self.dither;
        let (mut l, mut r) = self.room.process(send);
        l *= self.room_level;
        r *= self.room_level;
        if self.echo_level > 0.0 {
            let (a, b) = self.echo.process(send);
            l += a * self.echo_level;
            r += b * self.echo_level;
        }
        if self.chorus_level > 0.0 {
            let (a, b) = self.chorus.process(v);
            l += a * self.chorus_level;
            r += b * self.chorus_level;
        }
        (v + l * wet, v + r * wet)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    /// The voice goes in.
    Active,
    /// Nothing goes in any more; the space rings out.
    Ringing,
    /// Turned down to make room for another preset.
    Fading,
}

struct Slot {
    chain: Chain,
    preset: usize,
    /// The voice into the slot (after its dynamics), and the slot out.
    input: Ramp,
    output: Ramp,
    state: State,
    /// Samples in a row it has been quiet.
    quiet: usize,
    /// How much of its space is heard. The slot in use follows the
    /// ambience control smoothly; one ringing out keeps what it had.
    wet: f32,
}

/// The effects of the monitored voice, for one output stream.
pub(crate) struct MonitorFx {
    rate: u32,
    slots: [Slot; 2],
    active: usize,
    wet_follow: f32,
    fade: f32,
    ceiling: Ceiling,
    care: Option<Care>,
    /// The monitor volume on its way to where it was put; below 0 at first.
    volume: Ramp,
}

impl MonitorFx {
    /// Everything allocated here, once.
    pub(crate) fn new(rate: u32) -> Self {
        let rate = rate.max(1);
        let slot = || Slot { chain: Chain::new(rate), preset: usize::MAX, input: Ramp::at(0.0), output: Ramp::at(1.0), state: State::Idle, quiet: 0, wet: 0.0 };
        let mut fx = MonitorFx { rate, slots: [slot(), slot()], active: 0, wet_follow: 1.0 - pole(rate, 20.0), fade: rate as f32 * CROSSFADE_SECS, ceiling: Ceiling::new(rate), care: None, volume: Ramp::at(-1.0) };
        fx.reset(0, 0.0);
        fx
    }

    /// Monitoring starts (again): `preset` at once, nothing left of before.
    pub(crate) fn reset(&mut self, preset: usize, ambience: f32) {
        let preset = preset.min(MONITOR_PRESETS.len() - 1);
        self.active = 0;
        let slot = &mut self.slots[0];
        slot.chain.set(&MONITOR_PRESETS[preset]);
        (slot.preset, slot.input, slot.output, slot.state, slot.quiet, slot.wet) = (preset, Ramp::at(1.0), Ramp::at(1.0), State::Active, 0, ambience.clamp(0.0, 1.0));
        self.slots[1].state = State::Idle;
        self.ceiling.reset();
        self.volume = Ramp::at(-1.0);
    }

    /// Turned down all the way.
    pub(crate) fn silent(&self) -> bool { self.volume.value <= 0.0 }

    /// Look after the voice's level and its space by itself (see [`Care`]);
    /// after [`MonitorFx::reset`].
    pub(crate) fn care(&mut self, on: bool) { self.care = on.then(|| Care::new(self.rate)); }

    #[cfg(all(test, windows))]
    pub(crate) fn guarded(&self) -> bool { self.ceiling.guarded() }

    /// Howls stopped since this was last asked.
    pub(crate) fn howls(&mut self) -> u32 { self.ceiling.howls() }

    /// Start of an output block: retire slots that have rung out, and
    /// follow a change of preset.
    pub(crate) fn begin(&mut self, preset: usize) {
        let preset = preset.min(MONITOR_PRESETS.len() - 1);
        self.ceiling.evened(self.care.is_some() || MONITOR_PRESETS[preset].comp_ratio > 1.0);
        let rung_out = self.rate as usize / 10;
        for slot in &mut self.slots {
            match slot.state {
                State::Ringing if slot.input.done() && slot.quiet > rung_out => slot.state = State::Idle,
                State::Fading if slot.output.done() => slot.state = State::Idle,
                _ => {}
            }
        }
        if self.slots[self.active].preset == preset {
            return;
        }
        let other = 1 - self.active;
        let fade = self.fade;
        if self.slots[other].state != State::Idle && self.slots[other].preset == preset {
            // Back to the one still ringing out: in again, where it is.
            let back = &mut self.slots[other];
            back.input.to(1.0, fade);
            back.output.to(1.0, fade);
            (back.state, back.quiet) = (State::Active, 0);
            let old = &mut self.slots[self.active];
            old.input.to(0.0, fade);
            (old.state, old.quiet) = (State::Ringing, 0);
            self.active = other;
            return;
        }
        match self.slots[other].state {
            State::Idle => {
                let (wet, power) = (self.slots[self.active].wet, self.slots[self.active].chain.power);
                let next = &mut self.slots[other];
                next.chain.set(&MONITOR_PRESETS[preset]);
                next.chain.prime(power);
                (next.preset, next.input, next.output, next.state, next.quiet, next.wet) = (preset, Ramp::at(0.0), Ramp::at(1.0), State::Active, 0, wet);
                next.input.to(1.0, fade);
                let old = &mut self.slots[self.active];
                old.input.to(0.0, fade);
                (old.state, old.quiet) = (State::Ringing, 0);
                self.active = other;
            }
            State::Ringing => {
                let slot = &mut self.slots[other];
                slot.output.to(0.0, fade);
                slot.state = State::Fading;
            }
            State::Fading | State::Active => {}
        }
    }

    /// One sample of the voice in; the voice as heard, left and right, at
    /// the monitor volume `level` (1 = as picked up).
    #[inline]
    pub(crate) fn process(&mut self, x: f32, ambience: f32, level: f32) -> (f32, f32) {
        let mut ambience = ambience.clamp(0.0, 1.0);
        let heard = x;
        let mut x = x;
        if let Some(care) = &mut self.care {
            let space;
            (x, space) = care.process(x);
            ambience *= space;
        }
        let (mut l, mut r) = (0.0f32, 0.0f32);
        for slot in &mut self.slots {
            match slot.state {
                State::Idle => continue,
                State::Active if slot.wet != ambience => {
                    slot.wet += (ambience - slot.wet) * self.wet_follow;
                    // Arrive, rather than creep on through ever tinier
                    // (and, near 0, denormal) steps.
                    if (ambience - slot.wet).abs() < 1e-5 {
                        slot.wet = ambience;
                    }
                }
                State::Active => {}
                State::Ringing | State::Fading => {}
            }
            let (i, o) = (slot.input.next(), slot.output.next());
            let (a, b) = slot.chain.process(x, i, slot.wet);
            let (a, b) = (a * o, b * o);
            if a.abs() < QUIET && b.abs() < QUIET {
                slot.quiet += 1;
            } else {
                slot.quiet = 0;
            }
            l += a;
            r += b;
        }
        if self.volume.target != level {
            // A step in the middle of a note is a click, and a fader is many.
            if self.volume.value < 0.0 { self.volume = Ramp::at(level); } else { self.volume.to(level, self.fade / 4.0); }
        }
        let level = self.volume.next();
        self.ceiling.process(heard, l * level, r * level)
    }

    /// The preset being faded in or heard.
    #[cfg(test)]
    pub(crate) fn preset(&self) -> usize {
        self.slots[self.active].preset
    }

    /// Slots running (heard or ringing out).
    #[cfg(test)]
    fn running(&self) -> usize {
        self.slots.iter().filter(|s| s.state != State::Idle).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: u32 = 48_000;

    fn tone(from: usize, n: usize, amp: f32) -> Vec<f32> {
        (from..from + n).map(|i| amp * (TAU * 220.0 * i as f32 / RATE as f32).sin()).collect()
    }

    fn run(fx: &mut MonitorFx, input: &[f32], ambience: f32) -> Vec<(f32, f32)> {
        let mut out = Vec::with_capacity(input.len());
        for block in input.chunks(480) {
            fx.begin(fx.preset());
            out.extend(block.iter().map(|x| fx.process(*x, ambience, 1.0)));
        }
        out
    }

    fn rms(x: impl Iterator<Item = f32>) -> f32 {
        let (sum, n) = x.fold((0.0f64, 0usize), |(s, n), v| (s + (v as f64).powi(2), n + 1));
        (sum / n.max(1) as f64).sqrt() as f32
    }

    #[test]
    fn dry_without_ambience_is_the_voice_itself() {
        let mut fx = MonitorFx::new(RATE);
        let input = tone(0, RATE as usize, 0.5);
        let out = run(&mut fx, &input, 0.0);
        assert!(out.iter().zip(&input).all(|((l, r), x)| l == x && r == x), "sample for sample, both ears");
    }

    #[test]
    fn each_preset_sounds_as_described_and_the_ambience_scales_its_space() {
        let index = |key: &str| MONITOR_PRESETS.iter().position(|p| p.key == key).unwrap();
        // An impulse: the echo of KTV comes 180 ms later on the left.
        let mut fx = MonitorFx::new(RATE);
        fx.reset(index("ktv"), 1.0);
        let mut input = vec![0.0f32; RATE as usize];
        input[100] = 1.0;
        let out = run(&mut fx, &input, 1.0);
        let at = 100 + (0.18 * RATE as f32) as usize;
        let near = |side: usize| (at - 30..at + 30).map(|i| if side == 0 { out[i].0 } else { out[i].1 }.abs()).fold(0.0f32, f32::max);
        let before = (at - 600..at - 100).map(|i| out[i].0.abs()).fold(0.0f32, f32::max);
        assert!(near(0) > 3.0 * before, "an echo on the left at 180 ms: {} against {before}", near(0));

        // Steady singing: the space's level follows the ambience control,
        // in proportion (power doubles as the level goes up 3 dB).
        let input = tone(0, RATE as usize * 2, 0.2);
        let space = |key: &str, ambience: f32| {
            let mut fx = MonitorFx::new(RATE);
            fx.reset(index(key), ambience);
            let wet = run(&mut fx, &input, ambience);
            let mut fx = MonitorFx::new(RATE);
            fx.reset(index(key), 0.0);
            let dry = run(&mut fx, &input, 0.0);
            rms(wet[RATE as usize..].iter().zip(&dry[RATE as usize..]).map(|(w, d)| w.0 - d.0))
        };
        for key in ["dry", "ktv", "studio", "distant", "ethereal"] {
            let (half, full) = (space(key, 0.5), space(key, 1.0));
            assert!(full > 0.01, "{key}: space {full}");
            assert!((full / half - 2.0).abs() < 0.05, "{key}: space at 1 is {full}, at 0.5 {half}");
        }

        // The tone of the voice itself: distant cuts the highs, KTV lifts
        // the presence, every preset but dry compresses.
        let level = |key: &str, hz: f32, amp: f32| {
            let mut fx = MonitorFx::new(RATE);
            fx.reset(index(key), 0.0);
            let input: Vec<f32> = (0..RATE as usize).map(|i| amp * (TAU * hz * i as f32 / RATE as f32).sin()).collect();
            let out = run(&mut fx, &input, 0.0);
            20.0 * (rms(out[RATE as usize / 2..].iter().map(|f| f.0)) / rms(input[RATE as usize / 2..].iter().copied())).log10()
        };
        assert!(level("distant", 12_000.0, 0.02) < level("distant", 1000.0, 0.02) - 9.0);
        assert!(level("ktv", 3000.0, 0.02) > level("ktv", 700.0, 0.02) + 2.0);
        for key in ["ktv", "studio", "distant", "ethereal"] {
            let (soft, loud) = (level(key, 1000.0, 0.01), level(key, 1000.0, 0.5));
            assert!(soft - loud > 3.0, "{key}: a loud note is turned down against a soft one ({soft:.1} / {loud:.1} dB)");
        }
        assert!((level("dry", 1000.0, 0.5) - level("dry", 1000.0, 0.01)).abs() < 1e-3);
    }

    #[test]
    fn switching_crossfades_and_lets_the_old_space_ring_out() {
        let mut fx = MonitorFx::new(RATE);
        fx.reset(1, 0.8);
        let sung = tone(0, RATE as usize, 0.3);
        run(&mut fx, &sung, 0.8);
        // Switch to dry with no ambience: the voice moves over within the
        // crossfade, and KTV's hall and echoes go on decaying under it.
        fx.begin(0);
        assert_eq!((fx.preset(), fx.running()), (0, 2));
        let mut out = Vec::new();
        for block in sung.chunks(480).take(100) {
            fx.begin(0);
            out.extend(block.iter().map(|x| fx.process(*x, 0.0, 1.0)));
        }
        // Right after the crossfade, what is not the dry voice is the old
        // space ringing out (the ambience is 0 for the new one).
        let tail = |from: usize, to: usize| rms(out[from..to].iter().zip(&sung[from..to]).map(|(o, x)| o.0 - x));
        let early = tail(2400, 7200);
        let later = tail(36_000, 48_000);
        assert!(early > 0.005, "the old space still rings: {early}");
        assert!(later < early / 4.0, "and dies away: {early} then {later}");
        // Once it has rung out, only one slot runs.
        for _ in 0..1200 {
            fx.begin(0);
            for _ in 0..480 {
                fx.process(0.0, 0.0, 1.0);
            }
        }
        assert_eq!(fx.running(), 1);
    }

    #[test]
    fn a_third_preset_before_the_old_space_is_gone_waits_for_its_fade() {
        let mut fx = MonitorFx::new(RATE);
        fx.reset(4, 1.0);
        run(&mut fx, &tone(0, 24_000, 0.3), 1.0);
        fx.begin(1); // ethereal rings, KTV comes in
        for _ in 0..480 {
            fx.process(0.1, 1.0, 1.0);
        }
        fx.begin(2); // studio: the ringing slot is faded out first
        assert_eq!(fx.preset(), 1);
        let mut blocks = 0;
        while fx.preset() != 2 {
            fx.begin(2);
            for _ in 0..480 {
                fx.process(0.1, 1.0, 1.0);
            }
            blocks += 1;
            assert!(blocks < 10, "the switch happened within the fade");
        }
        assert!(blocks >= 4, "not before the 40 ms fade: {blocks} blocks");
        // Back to KTV while it rings out: it is faded in again at once.
        fx.begin(1);
        assert_eq!((fx.preset(), fx.running()), (1, 2));
    }

    #[test]
    fn hours_of_silence_and_loud_feedback_stay_finite_and_bounded() {
        for (i, preset) in MONITOR_PRESETS.iter().enumerate() {
            let mut fx = MonitorFx::new(44_100);
            fx.reset(i, 1.0);
            // A full-scale square wave, then a long silence.
            let mut peak = 0.0f32;
            for n in 0..44_100 * 4 {
                let x = if (n / 100) % 2 == 0 { 1.0 } else { -1.0 };
                let (l, r) = fx.process(x, 1.0, 1.0);
                assert!(l.is_finite() && r.is_finite(), "{}", preset.key);
                peak = peak.max(l.abs()).max(r.abs());
            }
            assert!(peak <= CEILING + 1e-6, "{}: peak {peak}", preset.key);
            let mut last = (1.0, 1.0);
            for _ in 0..44_100 * 30 {
                last = fx.process(0.0, 1.0, 1.0);
            }
            assert!(last.0.abs() < 1e-6 && last.1.abs() < 1e-6, "{}: {last:?} after 30 s of silence", preset.key);
        }
    }

    /// A sung-like tone: 200 Hz (two periods in 10 ms, so that 10 ms
    /// levels hold still) and nine overtones falling off as 1/k.
    fn sung(from: usize, n: usize, amp: f32) -> Vec<f32> {
        (from..from + n).map(|i| amp * (1..=10).map(|k| (TAU * 200.0 * k as f32 * i as f32 / RATE as f32).sin() / k as f32).sum::<f32>()).collect()
    }

    /// Steady noise of RMS `rms` (uniform, so its peaks are 1.7 times that).
    fn hiss(n: usize, rms: f32) -> Vec<f32> {
        let mut seed = 0x1234_5678u32;
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                rms * 3f32.sqrt() * (seed as f32 / u32::MAX as f32 * 2.0 - 1.0)
            })
            .collect()
    }

    /// Level of each 10 ms of the left ear, dB.
    fn levels(out: &[(f32, f32)]) -> Vec<f32> {
        out.chunks(480).map(|c| 20.0 * rms(c.iter().map(|f| f.0)).max(1e-9).log10()).collect()
    }

    #[test]
    fn switching_between_any_two_presets_does_not_swell() {
        // Every preset to every other, while a loud note is held: the level
        // during the crossfade stays between the levels before and after it,
        // give or take a fraction of a dB (two equalisers summed in their
        // crossover are not quite one). First the voice alone (no space);
        // then with each preset's own amount of space, where the old
        // preset's hall rightly rings on for a while under the new one's
        // voice: up to 1 dB more. (With the space the voice is a steady
        // noise, whose echoes add as a real voice's do; those of a strictly
        // periodic tone would add in phase, or not, by chance.)
        let n = MONITOR_PRESETS.len();
        for (space, most) in [(false, 0.5), (true, 1.0)] {
            let mut worst = (f32::MIN, 0, 0);
            for from in 0..n {
                for to in (0..n).filter(|t| *t != from) {
                    let ambience = |p: usize| if space { MONITOR_PRESETS[p].ambience } else { 0.0 };
                    let mut fx = MonitorFx::new(RATE);
                    fx.reset(from, ambience(from));
                    let note = if space { hiss(RATE as usize * 3, 0.15) } else { sung(0, RATE as usize * 3, 0.3) };
                    let mut out = Vec::new();
                    for (b, block) in note.chunks(480).enumerate() {
                        let preset = if b < 150 { from } else { to };
                        let wet = ambience(preset);
                        fx.begin(preset);
                        out.extend(block.iter().map(|x| fx.process(*x, wet, 1.0)));
                    }
                    // Noise is measured over 30 ms, a tone over 10 ms.
                    let db: Vec<f32> = if space { levels(&out).windows(3).map(|w| 10.0 * (w.iter().map(|d| 10f32.powf(d / 10.0)).sum::<f32>() / 3.0).log10()).collect() } else { levels(&out) };
                    let before = db[120..148].iter().copied().fold(f32::MIN, f32::max);
                    let after = db[260..290].iter().copied().fold(f32::MIN, f32::max);
                    let during = db[148..170].iter().copied().fold(f32::MIN, f32::max);
                    let over = during - before.max(after);
                    if over > worst.0 {
                        worst = (over, from, to);
                    }
                    assert!(over < most, "{} -> {} (space {space}): {before:.2} dB before, {after:.2} after, {during:.2} during the switch", MONITOR_PRESETS[from].key, MONITOR_PRESETS[to].key);
                }
            }
            println!("space {space}: most above the steady levels during a switch {:.2} dB ({} -> {})", worst.0, MONITOR_PRESETS[worst.1].key, MONITOR_PRESETS[worst.2].key);
        }
    }

    #[test]
    fn a_loud_voice_never_goes_past_the_ceiling() {
        // A belted note starting hard, again and again, at full scale: the
        // compressors' make-up and the boosts of the tone would take its
        // peaks over full scale; the limiter keeps them at -1 dBFS, at the
        // highest monitor volume too.
        let mut note = Vec::new();
        for burst in 0..6 {
            note.extend(sung(burst * 24_000, 12_000, 0.65));
            note.extend(std::iter::repeat(0.0).take(12_000));
        }
        let peak_in = note.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak_in > 0.97, "{peak_in}");
        for (i, preset) in MONITOR_PRESETS.iter().enumerate() {
            for level in [1.0, 2.0] {
                let mut fx = MonitorFx::new(RATE);
                fx.reset(i, 1.0);
                let peak = note.iter().map(|x| fx.process(*x, 1.0, level)).fold(0.0f32, |m, (l, r)| m.max(l.abs()).max(r.abs()));
                assert!(peak <= CEILING + 1e-6, "{} at volume {level}: peak {peak}", preset.key);
                println!("{} at volume {level}: peak {peak:.3}", preset.key);
            }
        }
        // Below the ceiling nothing is touched: the dry voice at full
        // volume is the voice itself, also soon after the limiter acted.
        let mut fx = MonitorFx::new(RATE);
        let soft: Vec<f32> = note.iter().map(|x| x * 0.8).collect();
        assert!(soft.iter().all(|x| x.abs() < CEILING));
        assert!(soft.iter().all(|x| fx.process(*x, 0.0, 1.0) == (*x, *x)));
        let limited = note[..12_000].iter().filter(|x| fx.process(**x, 0.0, 1.0).0.abs() < x.abs()).count();
        assert!(limited > 0);
        for _ in 0..RATE {
            fx.process(0.0, 0.0, 1.0);
        }
        assert!(soft.iter().all(|x| fx.process(*x, 0.0, 1.0) == (*x, *x)), "untouched again a second later");
    }

    #[test]
    fn presets_are_found_by_name_and_chosen_for_the_program() {
        assert_eq!(monitor_preset("ktv").map(|p| p.ambience), Some(0.45));
        assert!(monitor_preset("nope").is_none());
        let keys: Vec<&str> = MONITOR_PRESETS.iter().map(|p| p.key).collect();
        assert_eq!(keys, ["dry", "ktv", "studio", "distant", "ethereal"]);
        assert!(MONITOR_PRESETS.iter().all(|p| (0.0..=1.0).contains(&p.ambience)));
        // (Decks under test use a preset of their own, so this is safe.)
        choose_monitor_preset("distant");
        assert_eq!(chosen(), 3);
        choose_monitor_preset("an old or broken setting");
        assert_eq!(chosen(), 0);
    }
}
