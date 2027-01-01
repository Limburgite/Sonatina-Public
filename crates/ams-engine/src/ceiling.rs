//! The last thing between the monitored voice and the singer's ears, without
//! any delay: a limiter, and a guard against feedback.
//!
//! The limiter turns a peak down at once and lets go in two ways: quickly
//! after a single peak, slowly once it has been needed for a while. With the
//! quick one alone a loud voice at a high monitor level would swell and sink
//! with every word; the slow one alone would duck the words after a pop.
//!
//! Feedback (headphones lying beside the microphone) is one steady, pure
//! tone that grows until something stops it. A voice can look the same for a
//! moment, so the guard asks: it turns the monitor down and watches the
//! microphone. A howl dies away then, a singer does not. Only a howl leaves
//! the monitor lower than it was, and it comes back over a minute or two.

/// The loudest the voice may be heard: -1 dBFS.
pub(crate) const CEILING: f32 = 0.891;
const QUICK_MS: f32 = 80.0;
const SLOW_IN_MS: f32 = 250.0;
const SLOW_OUT_MS: f32 = 450.0;
/// Let go at least this fast (gain per second), so that it ends.
const LET_GO: f32 = 0.06;

/// The guard looks at about this rate, in windows of [`WINDOW`].
const LOOK_HZ: f32 = 8000.0;
const WINDOW: usize = 256;
/// What two samples do not say about the next (share of the power): less is
/// one tone, or a few of the room's close together. Four real singers held
/// that, on one pitch to 2 %, for 4 windows at most in 160 s; howls for 8
/// and more.
const PURE: f64 = 0.1;
/// Quieter than this (power, -26 dBFS) nothing howls yet.
const LOUD: f64 = 0.0025;
/// Windows (32 ms) that a tone has to stand, and those the answer takes. One
/// that is there for a second in all is asked about even if the limiter hardly
/// works: feedback that only just feeds itself would stay there for good. That
/// always touches the limiter; a held note below it is left alone.
const STANDS: u32 = 8;
const STEADY: u32 = 30;
const ANSWER: u32 = 10;
/// Where something before the limiter evens the level out, a howl stands
/// below the limiter: a tone that has been there for this long in all is
/// asked about as well. Real singers got to less than half of it.
const LONG: u32 = 70;
/// Down by this much (gain) for so many windows on end is asked about as
/// well, whatever it sounds like: feedback far beyond the limit is a roar.
/// So is a microphone this full (power).
const DEEP: f32 = 0.65;
const FULL: f64 = 0.25;
const ROARS: u32 = 16;
/// Asked again this low (gain) where half does not settle it; a howl that
/// needed this is kept further below what feeds it.
const HUSH: f32 = 0.01;
const WARY: f32 = 0.3;
/// Windows of rest after a howl, and after a singer was taken for one: that
/// long for the very tone that was asked about; for anything else a fifth of
/// it at first, for the headphones may be put down after a held note, and
/// twice as long each time it was a singer after all.
const REST: u32 = 20;
const TRUST: u32 = 300;
const PATIENT: u32 = 5;

fn pole(rate: u32, ms: f32) -> f32 { (-1.0 / (ms / 1000.0 * rate as f32)).exp() }

pub(crate) struct Ceiling {
    /// How far the voice is down (0 = not at all): quick and slow.
    quick: f32,
    slow: f32,
    quick_out: f32,
    slow_in: f32,
    slow_out: f32,
    let_go: f32,
    howl: Howl,
}

impl Ceiling {
    pub(crate) fn new(rate: u32) -> Self {
        Ceiling { quick: 0.0, slow: 0.0, quick_out: pole(rate, QUICK_MS), slow_in: 1.0 - pole(rate, SLOW_IN_MS), slow_out: pole(rate, SLOW_OUT_MS), let_go: LET_GO / rate as f32, howl: Howl::new(rate) }
    }

    pub(crate) fn reset(&mut self) {
        (self.quick, self.slow) = (0.0, 0.0);
        self.howl.reset();
    }

    /// Something before the limiter evens the level out as well (a
    /// compressor, the automatic level).
    pub(crate) fn evened(&mut self, yes: bool) { self.howl.evened = yes; }

    /// Turned down to ask, or after a howl.
    #[cfg(all(test, windows))]
    pub(crate) fn guarded(&self) -> bool { self.howl.goal < 0.99 }

    /// Howls stopped since this was last asked.
    pub(crate) fn howls(&mut self) -> u32 { std::mem::take(&mut self.howl.stopped) }

    /// `heard` is the microphone, `l` and `r` what is to be made of it.
    #[inline]
    pub(crate) fn process(&mut self, heard: f32, l: f32, r: f32) -> (f32, f32) {
        let guard = self.howl.gain();
        let (l, r) = (l * guard, r * guard);
        let peak = l.abs().max(r.abs());
        // What is followed is how far the voice is down: a gain followed
        // near 1 would stall a hair short of it in floats, and below the
        // ceiling the voice is to pass untouched.
        self.quick = (self.quick * self.quick_out - self.let_go).max(0.0);
        if peak * (1.0 - self.quick) > CEILING { self.quick = 1.0 - CEILING / peak; }
        self.slow = if self.quick > self.slow { self.slow + (self.quick - self.slow) * self.slow_in } else { (self.slow * self.slow_out - self.let_go).max(0.0) };
        let g = 1.0 - self.quick.max(self.slow);
        let (l, r) = (l * g, r * g);
        self.howl.listen(heard, l, g);
        (l, r)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Watch {
    /// The windows a pure tone has stood.
    Tone(u32),
    /// Turned down; the microphone's power before that; windows since.
    Asked(f64, u32),
    /// The same, turned down as far as [`HUSH`].
    Hushed(f64, u32),
    /// Nothing is suspected for so many windows; the first kind follows a
    /// howl, the second a singer who was this loud.
    Rest(u32),
    Trust(f64, u32),
}

struct Howl {
    stride: usize,
    skip: usize,
    count: usize,
    /// Two samples back, and the products of the three.
    before: [f64; 2],
    sums: [f64; 6],
    heard: f64,
    limited: f32,
    /// Windows on end in which the limiter was down deep; windows with one
    /// pure tone, less those without.
    deep: u32,
    stood: u32,
    /// Grows with every singer who was taken for a howl.
    patience: u32,
    watch: Watch,
    /// The tone (radians a sample) and the power it began with, the last power.
    tone: f64,
    from: f64,
    power: f64,
    gain: f32,
    goal: f32,
    /// As high as the monitor may go for now.
    safe: f32,
    quick: f32,
    stopped: u32,
    /// See [`Ceiling::evened`]: a howl may stand below the limiter then.
    evened: bool,
}

impl Howl {
    fn new(rate: u32) -> Self {
        let stride = ((rate as f32 / LOOK_HZ).round() as usize).max(1);
        Howl { stride, skip: 0, count: 0, before: [0.0; 2], sums: [0.0; 6], heard: 0.0, limited: 0.0, deep: 0, stood: 0, patience: 1, watch: Watch::Tone(0), tone: 0.0, from: 0.0, power: 0.0, gain: 1.0, goal: 1.0, safe: 1.0, quick: 1.0 - pole(rate, 6.0), stopped: 0, evened: false }
    }

    fn reset(&mut self) {
        let fresh = Howl { stride: self.stride, quick: self.quick, stopped: self.stopped, evened: self.evened, ..Howl::new(1) };
        *self = fresh;
    }

    #[inline]
    fn gain(&mut self) -> f32 {
        if self.gain != self.goal {
            self.gain += (self.goal - self.gain) * self.quick;
            if (self.gain - self.goal).abs() < 1e-5 { self.gain = self.goal; }
        }
        self.gain
    }

    #[inline]
    fn listen(&mut self, heard: f32, out: f32, limiter: f32) {
        self.skip += 1;
        if self.skip < self.stride { return; }
        self.skip = 0;
        let (x, [a, b]) = (out as f64, self.before);
        for (sum, product) in self.sums.iter_mut().zip([x * x, x * a, x * b, a * a, a * b, b * b]) { *sum += product; }
        self.before = [x, a];
        self.heard += (heard * heard) as f64;
        self.limited += 1.0 - limiter;
        self.count += 1;
        if self.count == WINDOW { self.judge(); }
    }

    fn howled(&mut self) -> Watch {
        self.stopped += 1;
        self.patience = 1;
        Watch::Rest(REST)
    }

    fn judge(&mut self) {
        let n = WINDOW as f64;
        let ([xx, xa, xb, aa, ab, bb], heard, limited) = (self.sums.map(|v| v / n), self.heard / n, self.limited / WINDOW as f32);
        (self.count, self.sums, self.heard, self.limited) = (0, [0.0; 6], 0.0, 0.0);
        // The best guess of a sample from the two before it, and what it misses.
        let det = aa * bb - ab * ab;
        let mut tone = None;
        if xx > LOUD && det > 0.0 {
            let (p, q) = ((xa * bb - xb * ab) / det, (xb * aa - xa * ab) / det);
            if xx - p * xa - q * xb < PURE * xx { tone = Some((p / 2.0).clamp(-1.0, 1.0).acos()); }
        }
        self.deep = if limited > DEEP || heard > FULL { self.deep + 1 } else { 0 };
        let near = |tone: Option<f64>, last: f64, much: f64| tone.is_some_and(|w| (w - last).abs() < much * last);
        self.stood = match tone {
            Some(_) if near(tone, self.tone, 0.08) => self.stood + 1,
            Some(_) => 1,
            None => self.stood.saturating_sub(2),
        };
        self.watch = match self.watch {
            Watch::Tone(n) => {
                // A howl keeps the pitch the room gives it, and does not sink.
                let n = match tone {
                    Some(_) if n > 0 && near(tone, self.tone, 0.02) && xx > self.power * 0.8 => n + 1,
                    Some(w) => { (self.tone, self.from) = (w, xx); 1 }
                    None => 0,
                };
                let below = self.evened && limited == 0.0 && self.stood >= LONG;
                if self.deep >= ROARS || (self.stood >= STEADY && limited > 0.0) || (n >= STANDS && (limited > 0.05 || xx > self.from * 6.0)) || below {
                    // The limiter holds a howl exactly where it feeds itself;
                    // how much a compressor does is not known here.
                    self.safe = (self.gain * (1.0 - limited) * if below { WARY } else { 0.6 }).min(self.safe);
                    self.goal = self.safe * 0.5;
                    (self.deep, self.stood) = (0, 0);
                    Watch::Asked(heard, 0)
                } else { Watch::Tone(n) }
            }
            Watch::Asked(power, n) if n < ANSWER => {
                // What was turned down comes back through the air a moment
                // later, and is then most of what the microphone hears.
                if n >= 1 && heard < power * 0.2 { self.howled() } else { Watch::Asked(power, n + 1) }
            }
            // A strong loop feeds itself at half the level as well, or dies
            // slowly. Only near silence can tell it from a singer.
            Watch::Asked(power, _) if heard > FULL || heard < power * 0.6 => {
                self.safe = (self.gain * (1.0 - limited) * WARY).min(self.safe);
                self.goal = HUSH;
                Watch::Hushed(power, 0)
            }
            Watch::Hushed(power, n) if n < ANSWER => {
                if n >= 1 && heard < power * 0.2 { self.howled() } else { Watch::Hushed(power, n + 1) }
            }
            Watch::Asked(power, _) | Watch::Hushed(power, _) => {
                (self.safe, self.goal) = (1.0, 1.0);
                self.patience = (self.patience * 2).min(PATIENT);
                Watch::Trust(power.max(heard), TRUST)
            }
            Watch::Rest(0) => { self.goal = self.safe; Watch::Tone(0) }
            Watch::Rest(n) => Watch::Rest(n - 1),
            Watch::Trust(_, 0) => Watch::Tone(0),
            Watch::Trust(power, n) => {
                let same = near(tone, self.tone, 0.02) && heard < power * 2.0;
                if TRUST - n > TRUST / PATIENT * self.patience / 2 && !same { Watch::Tone(0) } else { Watch::Trust(power, n - 1) }
            }
        };
        if matches!(self.watch, Watch::Tone(_)) && self.safe < 1.0 {
            // 1 dB in five seconds: the headphones may be back on the head.
            self.safe = (self.safe * 1.00074).min(1.0);
            self.goal = self.safe;
        }
        self.power = xx;
    }
}

#[cfg(test)]
#[path = "ceiling_tests.rs"]
mod tests;
