//! One voice out of however many channels the microphone has.
//!
//! The mean of all channels is right for an ordinary stereo microphone, but
//! the bare microphones of a laptop can carry the voice with opposite signs
//! (the maker's effects put that right, and the exclusive and unprocessed
//! modes do without those), and their mean is almost nothing. A channel with
//! no microphone behind it halves the voice.
//!
//! So the channels are compared with the loudest one while they come in:
//! whether they carry the same voice, with which sign, how loud and how much
//! earlier or later. What was found once from a clear voice stays. During a
//! take it is not touched; only what is not known yet, or was judged from
//! something far quieter than the voice, can still be found. Changes are
//! blended over 30 ms. Nothing here allocates after `new`.

/// The most channels that are listened to; further ones are left out.
const MOST: usize = 32;
/// Samples (at about 48 kHz) a channel may be earlier or later: 11 cm of air.
const LAGS: usize = 16;
const PAST: usize = 64;
/// How often the channels are judged, and over how long, in seconds.
const EVERY: f64 = 0.010;
const MEMORY: f64 = 0.080;
/// How alike two channels must be to carry the same voice.
const ALIKE: f64 = 0.6;
/// A channel this much below the loudest one (power) has nothing to say.
const NOTHING: f64 = 0.0025;
/// From a voice this loud (power, -55 dBFS) a finding is final.
const CLEAR: f64 = 3.2e-6;
/// Judgements in a row that have to contradict a final one, that make two
/// voices of long standing one, and that leave a channel out for good.
const CONTRADICTED: u32 = 50;
const JOINED: u32 = 10;
const APART: u32 = 25;
/// Something this much louder (power) than what a sign was found from knows
/// better, in a take as well: a voice after nothing but hum, which can be
/// upside down where the voice is not, would be lost with it.
const LOUDER: f64 = 10.0;

/// What a channel is to the loudest one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Role {
    /// Not known, or a voice of its own: the mean, as ever.
    Other,
    /// The same voice, `sign` * `level` times as loud.
    Same { sign: f32, level: f32 },
    /// The same voice at the same level but a moment apart: the sum of both
    /// would be hollow.
    Late,
    /// Hardly anything. Not left out, for a second singer may yet begin.
    Quiet,
}
impl Role {
    /// Whether the two would be mixed much the same way.
    fn agrees(self, other: Role) -> bool {
        match (self, other) {
            (Role::Same { sign: a, level: x }, Role::Same { sign: b, level: y }) => a == b && (x - y).abs() < 0.2,
            _ => self == other,
        }
    }
}

struct Channel {
    /// Slow mean, taken off before anything is measured.
    rest: f32,
    before: f32,
    /// Brightened, at about 48 kHz.
    past: [f32; PAST],
    alike: [f64; 2 * LAGS + 1],
    /// The same without brightening and delay: a quiet voice in a hissing
    /// microphone shows itself in its low notes first.
    low: f64,
    power: f64,
    bright: f64,
    /// The loudest it has been.
    top: f64,
    role: Role,
    last: bool,
    /// The loudest that agreed with it.
    proof: f64,
    against: u32,
    /// Judgements at which it was a moment apart, and had a clear voice of its own.
    apart: u32,
    own: u32,
    weight: f32,
    goal: f32,
    step: f32,
}
impl Channel {
    fn new() -> Self {
        Channel { rest: 0., before: 0., past: [0.; PAST], alike: [0.; 2 * LAGS + 1], low: 0., power: 0., bright: 0., top: 0., role: Role::Other, last: false, proof: 0., against: 0, apart: 0, own: 0, weight: 0., goal: 0., step: 0. }
    }
}

pub(super) struct Mono {
    /// Room for every channel there may be; the first `used` are there.
    channels: Vec<Channel>,
    used: usize,
    /// The channel the others are compared with.
    lead: usize,
    /// Every how many samples one is looked at, and how many of those make a judgement.
    stride: usize,
    every: usize,
    skip: usize,
    at: usize,
    count: usize,
    /// Of the power and likeness measured so far, how much counts.
    seen: f64,
    /// The weights belong to another lead.
    stale: bool,
    ease: f32,
    blend: f32,
}

impl Mono {
    /// Everything is allocated here.
    pub(super) fn new(rate: u32) -> Self {
        let stride = ((rate as f64 / 48_000.).round() as usize).max(1);
        let seen_rate = rate.max(1) as f64 / stride as f64;
        Mono {
            channels: (0..MOST).map(|_| Channel::new()).collect(),
            used: 0, lead: 0, stride, every: ((EVERY * seen_rate) as usize).max(1), skip: 0, at: 0, count: 0, seen: 0., stale: false,
            ease: (std::f64::consts::TAU * 80. / seen_rate).min(1.) as f32,
            blend: 1. / (0.030 * rate.max(1) as f32),
        }
    }

    /// The interleaved `data` becomes one voice, in its first frames; says
    /// how many those are. While a take is `kept` nothing already found is
    /// changed.
    pub(super) fn fold(&mut self, data: &mut [f32], channels: usize, kept: bool) -> usize {
        let frames = data.len() / channels.max(1);
        if channels <= 1 { return frames; }
        if self.used == 0 {
            // A stream keeps its number of channels.
            self.used = channels.min(MOST);
            for c in &mut self.channels[..self.used] { (c.weight, c.goal) = (1. / self.used as f32, 1. / self.used as f32); }
        }
        // Look first, so that a block already gets what it shows itself.
        for frame in data.chunks_exact(channels) {
            self.skip += 1;
            if self.skip >= self.stride {
                self.skip = 0;
                self.look(frame, kept);
            }
        }
        for i in 0..frames {
            let mut y = 0.;
            for (c, x) in self.channels[..self.used].iter_mut().zip(&data[i * channels..(i + 1) * channels]) {
                if c.weight != c.goal {
                    c.weight += c.step;
                    if (c.goal - c.weight) * c.step <= 0. { c.weight = c.goal; }
                }
                y += c.weight * x;
            }
            data[i] = y;
        }
        frames
    }

    fn look(&mut self, frame: &[f32], kept: bool) {
        let (at, lead) = (self.at, self.lead);
        for (c, &x) in self.channels[..self.used].iter_mut().zip(frame) {
            let x = if x.is_finite() { x } else { 0. };
            c.rest += (x - c.rest) * self.ease;
            let level = x - c.rest;
            c.power += (level * level) as f64;
            c.past[at % PAST] = level - 0.9 * c.before;
            c.before = level;
        }
        let middle = at.wrapping_sub(LAGS);
        let own = self.channels[lead].past[middle % PAST];
        let own_low = self.channels[lead].before;
        for (i, c) in self.channels[..self.used].iter_mut().enumerate() {
            let x = c.past[middle % PAST];
            c.bright += (x * x) as f64;
            if i == lead { continue; }
            c.low += (own_low * c.before) as f64;
            for (k, sum) in c.alike.iter_mut().enumerate() { *sum += (own * c.past[at.wrapping_sub(k) % PAST]) as f64; }
        }
        self.at = at.wrapping_add(1);
        self.count += 1;
        self.seen += 1.;
        if self.count >= self.every {
            self.count = 0;
            self.judge(kept);
            let keep = (-EVERY / MEMORY).exp();
            self.seen *= keep;
            for c in &mut self.channels[..self.used] {
                c.power *= keep;
                c.bright *= keep;
                c.low *= keep;
                for sum in &mut c.alike { *sum *= keep; }
            }
        }
    }

    fn judge(&mut self, kept: bool) {
        // Two judgements' worth before the first one.
        if self.seen < self.every as f64 * 1.5 { return; }
        let seen = self.seen;
        for c in &mut self.channels[..self.used] { c.top = c.top.max(c.power / seen); }
        let loudest = (0..self.used).fold(self.lead, |best, i| if self.channels[i].top > 4. * self.channels[best].top { i } else { best });
        let settled = self.channels[..self.used].iter().any(|c| c.last);
        if loudest != self.lead && !(kept && settled) {
            // Compare with the one that has something to say, from now on.
            self.lead = loudest;
            for c in &mut self.channels[..self.used] {
                (c.alike, c.low) = ([0.; 2 * LAGS + 1], 0.);
                (c.bright, c.power, c.role, c.last, c.proof, c.against, c.apart, c.own) = (0., 0., Role::Other, false, 0., 0, 0, 0);
            }
            self.seen = 0.;
            self.stale = true;
            return;
        }
        let (power, bright, top) = { let l = &self.channels[self.lead]; (l.power / seen, l.bright, l.top) };
        // Between two words there is nothing to learn that a word did not say better.
        if power < 1e-11 || power < top * 0.06 { return; }
        let clear = power >= CLEAR;
        let mut changed = std::mem::take(&mut self.stale);
        for i in (0..self.used).filter(|i| *i != self.lead) {
            let c = &mut self.channels[i];
            let role = c.found(power * seen, bright, top);
            // Two voices of their own are never final: they may yet turn out
            // to be one. That is the safe side, nobody is left out.
            let final_ = clear && role != Role::Other;
            if role.agrees(c.role) {
                c.against = 0;
                c.last |= final_;
                c.proof = c.proof.max(power);
                c.own += u32::from(clear && role == Role::Other);
                continue;
            }
            c.against += 1;
            let turned = matches!((role, c.role), (Role::Same { sign: a, .. }, Role::Same { sign: b, .. }) if a != b);
            let louder = turned && power > LOUDER * c.proof;
            let sure = c.against >= if louder { JOINED } else { CONTRADICTED } || role == Role::Late;
            if c.last && (kept && !louder || !clear || !sure) { continue; }
            // Two singers on one note are alike for a moment.
            if c.own >= CONTRADICTED && c.against < JOINED { continue; }
            (c.role, c.last, c.proof, c.against) = (role, final_, power, 0);
            changed = true;
        }
        if changed { self.weigh(); }
    }

    fn weigh(&mut self) {
        let (mut voices, mut level) = (1., 1.);
        for (i, c) in self.channels[..self.used].iter().enumerate() {
            if i == self.lead { continue; }
            match c.role { Role::Other => voices += 1., Role::Same { level: l, .. } => level += l, _ => {} }
        }
        for (i, c) in self.channels[..self.used].iter_mut().enumerate() {
            c.goal = match c.role {
                _ if i == self.lead => 1. / (voices * level),
                Role::Same { sign, .. } => sign / (voices * level),
                Role::Late => 0.,
                Role::Other | Role::Quiet => 1. / voices,
            };
            c.step = (c.goal - c.weight) * self.blend;
        }
    }
}

impl Channel {
    /// What this channel is to one of that power, brightness and greatest power.
    fn found(&mut self, power: f64, bright: f64, top: f64) -> Role {
        if self.top < top * NOTHING && self.top < CLEAR { return Role::Quiet; }
        let scale = (bright * self.bright).sqrt();
        if scale <= 0. { return Role::Other; }
        // Of two that are as good the one nearer to no delay at all.
        let (mut best, mut value) = (0., 0.);
        let mut lag = LAGS;
        for (k, sum) in self.alike.iter().enumerate() {
            let score = sum.abs() * (1. - 0.004 * k.abs_diff(LAGS) as f64);
            if score > best { (best, value, lag) = (score, sum / scale, k); }
        }
        let level = (self.power / power).sqrt() as f32;
        if value.abs() < ALIKE {
            (value, lag) = (self.low / (self.power * power).sqrt(), LAGS);
            if value.is_nan() || value.abs() < ALIKE { return Role::Other; }
        }
        let late = lag.abs_diff(LAGS) >= 2 && level > 0.5 && value.abs() > 0.8;
        self.apart = if late { self.apart + 1 } else { 0 };
        if self.apart >= APART { return Role::Late; }
        // Two that are about as loud give their mean, as they always did.
        Role::Same { sign: value.signum() as f32, level: if level > 0.7 { 1. } else { level } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    const RATE: usize = 48_000;

    /// White noise, seeded.
    struct Noise(u64);
    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.
        }
    }

    /// A sung vowel with vibrato: `secs` seconds at `hz`, RMS `level`.
    fn sung(secs: f64, hz: f64, level: f64) -> Vec<f64> {
        let mut phase = 0.;
        let mut y: Vec<f64> = (0..(secs * RATE as f64) as usize).map(|i| {
            let t = i as f64 / RATE as f64;
            phase += hz * (1. + 0.01 * (TAU * 5.5 * t).sin()) / RATE as f64;
            (1..(9_000. / hz) as usize).map(|k| {
                let f = k as f64 * hz;
                let loud = [(700., 1.), (1200., 0.5), (2800., 0.3), (5000., 0.1)].iter().map(|(c, a)| a / (1. + ((f - c) / 200.).powi(2))).sum::<f64>();
                (loud + 0.01) * (TAU * k as f64 * phase + k as f64).sin()
            }).sum()
        }).collect();
        let rms = (y.iter().map(|v| v * v).sum::<f64>() / y.len() as f64).sqrt();
        y.iter_mut().for_each(|v| *v *= level / rms);
        y
    }

    fn rms(x: &[f32]) -> f64 { (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt() }
    fn db(a: f64, b: f64) -> f64 { 20. * (a / b).log10() }

    /// Interleaves two channels and folds them in packets of 480.
    fn fold(m: &mut Mono, left: &[f64], right: &[f64], kept: bool) -> Vec<f32> {
        let mut out = Vec::new();
        for (l, r) in left.chunks(480).zip(right.chunks(480)) {
            let mut block: Vec<f32> = l.iter().zip(r).flat_map(|(a, b)| [*a as f32, *b as f32]).collect();
            let n = m.fold(&mut block, 2, kept);
            out.extend_from_slice(&block[..n]);
        }
        out
    }

    /// The voice in both channels, the second one changed, each with its own noise 45 dB below.
    fn pair(voice: &[f64], second: impl Fn(usize) -> f64) -> (Vec<f64>, Vec<f64>) {
        let (mut a, mut b) = (Noise(7), Noise(99));
        let level = 0.03 * 0.0056 * 1.7;
        (voice.iter().map(|v| v + level * a.next()).collect(), (0..voice.len()).map(|i| second(i) + level * b.next()).collect())
    }

    #[test]
    fn a_channel_with_the_opposite_sign_does_not_cancel_the_voice() {
        for level in [0.1, 0.01, 0.001] {
            let voice = sung(1., 190., level);
            let (l, r) = pair(&voice, |i| -voice[i]);
            let mean: Vec<f32> = l.iter().zip(&r).map(|(a, b)| ((a + b) / 2.) as f32).collect();
            assert!(db(rms(&mean), level) < -14., "the mean is the fault: {:.1} dB", db(rms(&mean), level));
            for kept in [false, true] {
                let mut m = Mono::new(RATE as u32);
                let y = fold(&mut m, &l, &r, kept);
                // The first 60 ms are for finding out.
                for (at, piece) in y[2880..].chunks(2400).enumerate() {
                    assert!(db(rms(piece), level) > -2.5, "level {level} kept {kept}: {:.1} dB at piece {at}", db(rms(piece), level));
                }
            }
        }
    }

    #[test]
    fn an_ordinary_stereo_microphone_gives_the_mean_from_the_first_sample_on() {
        let voice = sung(2., 240., 0.05);
        for gain in [1., 0.8] {
            let (l, r) = pair(&voice, |i| voice[i] * gain);
            let y = fold(&mut Mono::new(RATE as u32), &l, &r, false);
            let worst = y.iter().zip(l.iter().zip(&r)).map(|(y, (a, b))| (*y as f64 - (a + b) / 2.).abs()).fold(0., f64::max);
            assert!(worst < 1e-6, "{worst}");
        }
    }

    #[test]
    fn a_silent_channel_does_not_halve_the_voice_whichever_it_is() {
        let voice = sung(1., 160., 0.05);
        let mut hiss = Noise(3);
        for (level, swap) in [(0., false), (0., true), (1e-4, false), (1e-4, true)] {
            let quiet: Vec<f64> = voice.iter().map(|_| hiss.next() * level).collect();
            let (l, r) = if swap { (&quiet, &voice) } else { (&voice, &quiet) };
            let y = fold(&mut Mono::new(RATE as u32), l, r, false);
            assert!(db(rms(&y[4800..]), 0.05).abs() < 0.5, "{level} {swap}: {:.1} dB", db(rms(&y[4800..]), 0.05));
        }
    }

    #[test]
    fn a_much_quieter_channel_of_either_sign_leaves_the_voice_as_loud_as_the_better_one() {
        let voice = sung(1., 210., 0.05);
        for gain in [0.3, -0.3, 0.1, -0.1, -0.5] {
            let (l, r) = pair(&voice, |i| voice[i] * gain);
            let y = fold(&mut Mono::new(RATE as u32), &l, &r, false);
            assert!(db(rms(&y[2880..]), 0.05).abs() < 0.7, "{gain}: {:.1} dB", db(rms(&y[2880..]), 0.05));
        }
    }

    /// Power of `x` around `hz`, by its difference from a smoothed copy.
    fn around(x: &[f32], hz: f64) -> f64 {
        let w = TAU * hz / RATE as f64;
        let mut total = 0.;
        for piece in x.chunks_exact(480) {
            let (mut re, mut im) = (0., 0.);
            for (i, v) in piece.iter().enumerate() {
                let h = 0.5 - 0.5 * (TAU * i as f64 / 480.).cos();
                re += *v as f64 * h * (w * i as f64).cos();
                im += *v as f64 * h * (w * i as f64).sin();
            }
            total += re * re + im * im;
        }
        total.sqrt()
    }

    #[test]
    fn two_microphones_a_little_apart_do_not_hollow_the_voice_out() {
        // 0.125 ms is 4 cm of air; the sum of both has nothing at 4 kHz.
        let mut hiss = Noise(11);
        let breathy: Vec<f64> = sung(1.5, 200., 0.05).iter().map(|v| v + 0.01 * hiss.next()).collect();
        for sign in [1., -1.] {
            let r: Vec<f64> = (0..breathy.len()).map(|i| sign * if i < 6 { 0. } else { breathy[i - 6] }).collect();
            let y = fold(&mut Mono::new(RATE as u32), &breathy, &r, false);
            let one: Vec<f32> = breathy.iter().map(|v| *v as f32).collect();
            let change = db(around(&y[24_000..], 4000.), around(&one[24_000..], 4000.));
            assert!(change.abs() < 1., "sign {sign}: {change:.1} dB at 4 kHz");
        }
    }

    #[test]
    fn two_singers_each_with_a_channel_are_both_kept_also_when_one_begins_later() {
        let (a, mut b) = (sung(3., 220., 0.05), sung(3., 277., 0.05));
        for start in [0, RATE * 3 / 2] {
            b[..start].fill(0.);
            for kept in [false, true] {
                let y = fold(&mut Mono::new(RATE as u32), &a, &b, kept);
                let own = |v: &[f64]| { let (s, y) = (&v[RATE * 2..], &y[RATE * 2..]); s.iter().zip(y).map(|(s, y)| s * *y as f64).sum::<f64>() / s.iter().map(|s| s * s).sum::<f64>() };
                assert!(own(&a) > 0.47 && own(&b).abs() > 0.47, "start {start} kept {kept}: {:.2} {:.2}", own(&a), own(&b));
            }
        }
        // On the same note they are alike for moments; still nobody is left out.
        let (a, b) = (sung(4., 220., 0.05), sung(4., 220.4, 0.05));
        let y = fold(&mut Mono::new(RATE as u32), &a, &b, false);
        for from in (RATE / 2..RATE * 4 - RATE / 4).step_by(RATE / 4) {
            let (mut aa, mut bb, mut ab, mut ya, mut yb) = (0., 0., 0., 0., 0.);
            for i in from..from + RATE / 4 {
                let (p, q, y) = (a[i], b[i], y[i] as f64);
                (aa, bb, ab, ya, yb) = (aa + p * p, bb + q * q, ab + p * q, ya + y * p, yb + y * q);
            }
            let det = aa * bb - ab * ab;
            let (ga, gb) = ((ya * bb - yb * ab) / det, (yb * aa - ya * ab) / det);
            assert!(ga.abs() > 0.3 && gb.abs() > 0.3, "at {from}: {ga:.2} {gb:.2}");
        }
    }

    #[test]
    fn what_was_found_from_a_clear_voice_is_not_changed_during_a_take() {
        let voice = sung(1., 200., 0.05);
        let mut m = Mono::new(RATE as u32);
        let (l, r) = pair(&voice, |i| -voice[i]);
        fold(&mut m, &l, &r, false);
        let found: Vec<f32> = m.channels[..2].iter().map(|c| c.goal).collect();
        assert_eq!(found, [0.5, -0.5]);
        // Now everything says the opposite, for two seconds.
        for _ in 0..2 { fold(&mut m, &l, &l, true); }
        assert_eq!(m.channels[..2].iter().map(|c| c.weight).collect::<Vec<_>>(), found);
        // After the take it may be corrected.
        for _ in 0..2 { fold(&mut m, &l, &l, false); }
        assert_eq!(m.channels[..2].iter().map(|c| c.weight).collect::<Vec<_>>(), [0.5, 0.5]);
    }

    #[test]
    fn a_change_is_blended_and_never_a_step() {
        let voice = sung(0.5, 200., 0.05);
        let mut m = Mono::new(RATE as u32);
        let mut last = [0.5f32, 0.5];
        for v in &voice {
            m.fold(&mut [*v as f32, -*v as f32], 2, false);
            for (c, last) in m.channels.iter().zip(&mut last) {
                assert!((c.weight - *last).abs() <= 1.01 / (0.03 * RATE as f32), "{} -> {}", last, c.weight);
                *last = c.weight;
            }
        }
        assert_eq!(last, [0.5, -0.5]);
    }

    #[test]
    fn other_rates_and_more_channels_work_as_well() {
        for (rate, channels) in [(16_000u32, 2usize), (44_100, 4), (96_000, 2), (192_000, 3), (48_000, 40)] {
            let mut m = Mono::new(rate);
            let voice = sung(1., 180., 0.05);
            let step = RATE as f64 / rate as f64;
            let mut y = Vec::new();
            let count = (0.9 * rate as f64) as usize;
            for from in (0..count).step_by(256) {
                let mut block: Vec<f32> = (from..from + 256).flat_map(|i| {
                    let v = voice[((i as f64 * step) as usize).min(voice.len() - 1)] as f32;
                    // The second is upside down, further ones carry nothing.
                    (0..channels).map(move |c| [v, -v, 0.][c.min(2)])
                }).collect();
                let n = m.fold(&mut block, channels, false);
                y.extend_from_slice(&block[..n]);
            }
            let settled = &y[rate as usize / 5..];
            assert!(db(rms(settled), 0.05).abs() < 1., "{rate} {channels}: {:.1} dB", db(rms(settled), 0.05));
        }
    }

    #[test]
    fn hum_that_is_upside_down_does_not_cost_the_take_its_voice() {
        let voice = sung(2., 200., 0.05);
        let hum = |i: usize| 0.006 * (TAU * 50. * i as f64 / RATE as f64).sin();
        // A second of hum alone, with opposite signs, then a voice with the same.
        let at = |i: usize| i.checked_sub(RATE).map_or(0., |n| voice[n]);
        let l: Vec<f64> = (0..3 * RATE).map(|i| at(i) + hum(i)).collect();
        let r: Vec<f64> = (0..3 * RATE).map(|i| at(i) - hum(i)).collect();
        let mut m = Mono::new(RATE as u32);
        let y = fold(&mut m, &l, &r, true);
        assert!(m.channels[1].weight == 0.5, "{}", m.channels[1].weight);
        let own = |from: usize| { let (s, y) = (&voice[from - RATE..], &y[from..]); s.iter().zip(y).map(|(s, y)| s * *y as f64).sum::<f64>() / s.iter().map(|s| s * s).sum::<f64>() };
        assert!(own(RATE + RATE / 4) > 0.99, "{:.2} of the voice is left", own(RATE + RATE / 4));
    }
}
