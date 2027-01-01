//! What ear monitoring needs to be short and unbroken, without any device in
//! it: when microphone packets arrived, how much of the voice has to wait
//! ([`Backlog`]), when the block with the voice must be ready ([`Pace`]) and
//! how it is read at the output's own speed ([`Reader`]).

use super::{MonitorOut, Shared};
use std::sync::atomic::{AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::Arc;

/// The last microphone packets: when each was handed over, and how many
/// samples had been handed over by then. Written by the input callback only.
pub(super) struct Arrivals {
    /// Twice the number of packets, plus one while a packet is being added.
    seq: AtomicU64,
    total: AtomicU64,
    log: [(AtomicU64, AtomicU64); KEPT],
}
const KEPT: usize = 32;

impl Default for Arrivals {
    fn default() -> Self {
        Arrivals { seq: AtomicU64::new(0), total: AtomicU64::new(0), log: std::array::from_fn(|_| Default::default()) }
    }
}

impl Arrivals {
    pub(super) fn begin(&self) { self.seq.store(self.seq.load(Relaxed) | 1, Release); }

    pub(super) fn end(&self, now_us: u64, samples: usize) {
        let packet = self.seq.load(Relaxed) / 2;
        let total = self.total.load(Relaxed) + samples as u64;
        let slot = &self.log[packet as usize % KEPT];
        slot.0.store(now_us, Relaxed);
        slot.1.store(total, Relaxed);
        self.total.store(total, Relaxed);
        self.seq.store((packet + 1) * 2, Release);
    }

    /// Samples handed over so far; nothing while a packet is on its way in.
    pub(super) fn total(&self) -> Option<u64> {
        let seq = self.seq.load(Acquire);
        let total = self.total.load(Acquire);
        (seq & 1 == 0 && self.seq.load(Acquire) == seq).then_some(total)
    }

    /// Samples handed over no later than `at_us`, if that is still known.
    fn by(&self, at_us: u64) -> Option<u64> {
        let packets = self.seq.load(Acquire) / 2;
        (packets.saturating_sub(KEPT as u64 - 2)..packets).rev()
            .map(|p| &self.log[p as usize % KEPT])
            .find(|slot| slot.0.load(Relaxed) <= at_us)
            .map(|slot| slot.1.load(Relaxed))
    }
}

/// The lowest value of the last few seconds.
struct Floor { low: [f64; 8], at: usize, left: f64 }
impl Floor {
    const EMPTY: Floor = Floor { low: [f64::INFINITY; 8], at: 0, left: Self::STEP };
    const STEP: f64 = 0.5;
    fn see(&mut self, v: f64, secs: f64) {
        self.left -= secs;
        if self.left <= 0. {
            self.at = (self.at + 1) % self.low.len();
            self.low[self.at] = f64::INFINITY;
            self.left = Self::STEP;
        }
        self.low[self.at] = self.low[self.at].min(v);
    }
    fn min(&self) -> f64 { self.low.iter().copied().fold(f64::INFINITY, f64::min) }
}

/// Decides how far behind the microphone the voice is read. For every block
/// it notes how many samples had arrived in time beyond those the output has
/// used up by then. The lowest of these over the last seconds is what can be
/// relied on, whatever the two block sizes and the phase between them are.
/// It does not depend on how the voice is being read, so steering is not
/// chasing its own past.
pub(super) struct Backlog {
    /// Microphone samples the output's time has used up, at the plain rate.
    used: f64,
    /// Samples taken from the ring, on the count of [`Arrivals`].
    pub(super) taken: u64,
    /// In time with little to spare, and in time with more to spare. The
    /// voice moves back on the first and forward only on the second.
    tight: Floor,
    loose: Floor,
    heard_secs: f64,
    odd_secs: f64,
    newest: Option<(f64, f64)>,
}

impl Backlog {
    pub(super) fn new() -> Self {
        Backlog { used: 0., taken: 0, tight: Floor::EMPTY, loose: Floor::EMPTY, heard_secs: 0., odd_secs: 0., newest: None }
    }

    /// Start again with nothing known, the ring having been read up to `taken`.
    pub(super) fn restart(&mut self, taken: u64) {
        *self = Backlog { taken, used: taken as f64, ..Backlog::new() };
    }

    /// Enough has been seen to say where to read.
    pub(super) fn knows(&self) -> bool { self.heard_secs >= 0.06 }

    /// The output's time moves on by a block worth `samples` microphone
    /// samples, whether the voice is read for it or the output missed it.
    pub(super) fn pass(&mut self, samples: f64) { self.used += samples; }

    /// What had arrived in time for the last block: for certain by
    /// `tight_us`, and with room to spare by `loose_us`. `packet` is the
    /// usual packet size, `rate` the microphone's.
    pub(super) fn observe(&mut self, arrivals: &Arrivals, tight_us: u64, loose_us: u64, secs: f64, packet: usize, rate: u32) {
        let (Some(tight), Some(loose)) = (arrivals.by(tight_us), arrivals.by(loose_us)) else { return };
        let (tight, loose) = (tight as f64 - self.used, loose as f64 - self.used);
        let floor = self.tight.min();
        let (packet, ms) = (packet as f64, rate as f64 / 1e3);
        if floor.is_finite() {
            if tight > floor + packet * 2. + 20. * ms {
                // The output stood still: what waited meanwhile is old news.
                self.restart_window();
            } else if tight < floor - packet - 8. * ms {
                // The microphone stands still. One such pause says nothing
                // about the next packets; if it lasts, start afresh.
                self.newest = None;
                self.odd_secs += secs;
                if self.odd_secs < 0.2 { return; }
                self.restart_window();
            }
        }
        self.odd_secs = 0.;
        self.heard_secs += secs;
        // The first block of such a pause looks like one late packet: a
        // reading counts for good only once the next one has come.
        if let Some((tight, loose)) = self.newest.replace((tight, loose)) {
            self.tight.see(tight, secs);
            self.loose.see(loose, secs);
        }
    }

    fn restart_window(&mut self) {
        self.tight = Floor::EMPTY;
        self.loose = Floor::EMPTY;
        self.newest = None;
        self.heard_secs = 0.;
        self.odd_secs = 0.;
    }

    fn floors(&self) -> (f64, f64) {
        let (tight, loose) = self.newest.unwrap_or((f64::INFINITY, f64::INFINITY));
        (self.tight.min().min(tight), self.loose.min().min(loose))
    }

    /// The count up to which the ring may be read by the end of the current
    /// block, `guard` samples being kept back.
    pub(super) fn wanted(&self, guard: f64) -> f64 { self.used + self.floors().0 - guard }

    /// How much faster (or slower) to read: a fraction of the plain rate.
    /// `ahead` is how far into the next sample reading has got.
    pub(super) fn haste(&self, guard: f64, ahead: f64, rate: u32) -> f64 {
        if !self.knows() { return 0.; }
        let at = self.taken as f64 + ahead;
        let secs = |samples: f64| samples / rate as f64;
        let back = secs(self.wanted(guard) - at);
        if back < 0. { return back.max(-0.005); }
        let on = secs(self.used + self.floors().1 - guard - at);
        if on > 0. { (on * 0.5).min(0.003) } else { 0. }
    }
}

/// What one wake-up of the voice's own output stream has to do. Times are
/// in 100 ns units of the performance counter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Turn {
    /// Frames to hand over now (none if the last ones are still waiting).
    pub(super) frames: u32,
    /// Wait for the microphone no longer than this.
    pub(super) until: u64,
    /// When the engine will take the first of these frames.
    pub(super) heard: u64,
    /// Frames of time that passed without the voice.
    pub(super) lost: u32,
}

/// Keeps the appointments with the audio engine, which takes one period from
/// the stream at every pass and wakes the thread right after it. Nothing is
/// kept queued beyond that: a block that is late misses its pass whatever
/// was queued below a whole period. A missed pass moves the appointment
/// forward, in the end to right after the wake-up, and only then queues more.
pub(super) struct Pace {
    rate: u32,
    frames: u32,
    capacity: u32,
    /// The last pass, following the wake-ups that came soonest after one.
    pass: f64,
    /// Passes seen. The first ones come irregularly: learn fast from them.
    seen: f64,
    queued: u32,
    extra: u32,
    margin: f64,
    /// How long all has gone well, and how long it must before less is tried.
    calm: f64,
    patience: f64,
    started: bool,
    /// Missed appointments, forgotten at one in [`FORGET`] seconds.
    missed: f64,
}

/// A stream of its own is given up at this many missed appointments ...
const TOO_MANY: f64 = 12.;
/// ... of which one is forgotten in this many seconds.
const FORGET: f64 = 5.;

const MS: f64 = 10_000.;

impl Pace {
    pub(super) fn new(rate: u32, frames: u32, capacity: u32) -> Self {
        let mut p = Pace { rate, frames, capacity, pass: 0., seen: 0., queued: 0, extra: 0, margin: 0., calm: 0., patience: 30., started: false, missed: 0. };
        p.margin = p.least();
        p
    }
    fn period(&self) -> f64 { self.frames as f64 / self.rate as f64 * 1e7 }
    /// Time for a wake-up that is a little late, and for the work itself.
    /// Timers here ran at most 1.4 ms late with every core busy.
    fn least(&self) -> f64 { (1.5 * MS).min(self.period() * 0.45) }

    pub(super) fn turn(&mut self, now: u64, padding: u32) -> Turn {
        let (now, period) = (now as f64, self.period());
        let since = now - self.pass;
        // At the first event the engine may have taken any part of the silence.
        let taken = self.queued.saturating_sub(padding) as f64;
        // Late is not missed: only a whole further period makes another pass.
        // And a wake-up left over from a pass already dealt with is none.
        let passes = if self.started { (since / period + 0.1).floor().max(if taken > 0. { 1. } else { 0. }) } else { 1. };
        let next = self.pass + passes * period;
        if passes > 0. { self.seen += 1.; }
        let learn = (2. / self.seen.max(1.)).clamp(0.02, 1.);
        self.pass = if !self.started || now < next { now } else if passes > 0. { next + (now - next) * learn } else { self.pass };
        let lost = if self.started { (passes * self.frames as f64 - taken).max(0.) as u32 } else { 0 };
        self.missed = (self.missed - passes * period / (FORGET * 1e7)).max(0.) + f64::from(u8::from(lost > 0));
        if lost > 0 {
            if self.margin >= period {
                // Only a whole period more helps a block that is this late.
                let room = (self.capacity / self.frames.max(1)).saturating_sub(1).min(3) * self.frames;
                self.extra = (self.extra + self.frames).min(room);
            } else if self.margin > self.least() {
                self.margin = period;
            } else {
                self.margin = (self.margin + 2. * MS).min(period);
            }
            // The next attempt at less comes later each time it fails.
            if self.calm > 0. { self.patience = (self.patience * 2.).min(240.); }
            self.calm = 0.;
        } else if self.extra > 0 || self.margin > self.least() {
            self.calm += period;
            if self.calm >= self.patience * 1e7 {
                self.calm = 0.;
                if self.extra > 0 { self.extra -= self.frames; }
                else if self.margin >= period { self.margin = (self.least() + 2. * MS).min(period * 0.99).max(self.least()); }
                else { self.margin = self.least(); }
            }
        } else { self.patience = 30.; }
        self.started = true;
        let frames = (self.frames + self.extra).min(self.capacity).saturating_sub(padding);
        self.queued = padding;
        Turn {
            frames, lost,
            until: (self.pass + period - self.margin).max(now) as u64,
            heard: (self.pass + period + padding as f64 / self.rate as f64 * 1e7) as u64,
        }
    }

    pub(super) fn wrote(&mut self, frames: u32) { self.queued += frames; }

    /// However early it hands over, the stream keeps missing the engine.
    pub(super) fn hopeless(&self) -> bool { self.missed >= TOO_MANY }
}

const PHASES: usize = 128;
/// Samples on both sides of the point read. Half of it is delay.
const TAPS: usize = 12;
const MOST_TAPS: usize = 48;

/// Reads the ring at any speed close to the ratio of the two rates, with a
/// short windowed sine cardinal. A straight line between two samples dulls
/// the voice and makes the dullness come and go with the clocks' drift.
/// Everything is allocated by `new`.
pub(super) struct Reader {
    table: Vec<f32>,
    taps: usize,
    /// Microphone rate over output rate the table was made for.
    ratio: f64,
    /// The last samples, twice, so that a run of them is always in one piece.
    past: [f32; MOST_TAPS * 2],
    at: usize,
    pub(super) phase: f64,
    gain: f32,
}

/// Samples of fading in and out where the voice has to stop or start.
const FADE: f32 = 96.;

impl Reader {
    pub(super) fn new() -> Self {
        let mut r = Reader { table: vec![0.; (PHASES + 1) * MOST_TAPS], taps: 0, ratio: 0., past: [0.; MOST_TAPS * 2], at: 0, phase: 0., gain: 0. };
        r.tune(1.);
        r
    }

    /// Prepare for a microphone at `ratio` times the output's rate. Costs
    /// something only when more than the output can carry must be removed.
    pub(super) fn tune(&mut self, ratio: f64) {
        let ratio = ratio.max(1.);
        if (ratio - self.ratio).abs() < 1e-3 { return; }
        self.ratio = ratio;
        self.taps = (((TAPS as f64 * ratio) as usize).div_ceil(2) * 2).min(MOST_TAPS);
        let (half, cut) = (self.taps as f64 / 2., if ratio > 1.001 { 0.94 / ratio } else { 1. });
        for p in 0..=PHASES {
            let row = &mut self.table[p * self.taps..(p + 1) * self.taps];
            let mut sum = 0.;
            for (i, c) in row.iter_mut().enumerate() {
                let x = i as f64 - (half - 1.) - p as f64 / PHASES as f64;
                let sinc = if x.abs() < 1e-9 { cut } else { (std::f64::consts::PI * x * cut).sin() / (std::f64::consts::PI * x) };
                let w = (std::f64::consts::FRAC_PI_2 * x / half).cos().max(0.);
                *c = (sinc * w.powf(1.4)) as f32;
                sum += *c;
            }
            row.iter_mut().for_each(|c| *c /= sum);
        }
    }

    /// How long a sample stays inside, in samples.
    pub(super) fn delay(&self) -> f64 { self.taps as f64 / 2. }

    /// Samples `frames` output frames will take from the ring.
    pub(super) fn needs(&self, frames: usize, step: f64) -> usize { (self.phase + frames as f64 * step + 1e-9) as usize }

    /// Fade in from here.
    pub(super) fn hush(&mut self) { self.gain = 0.; }

    pub(super) fn clear(&mut self) {
        self.past = [0.; MOST_TAPS * 2];
        self.phase = 0.;
        self.gain = 0.;
    }

    /// The next output sample; nothing when the ring is empty. `left` is how
    /// many more output samples it can serve, for fading out in time.
    pub(super) fn next(&mut self, feed: &mut rtrb::Consumer<f32>, step: f64, left: usize, taken: &mut u64) -> Option<f32> {
        self.phase += step;
        while self.phase >= 1. {
            let x = feed.pop().ok()?;
            self.phase -= 1.;
            *taken += 1;
            self.past[self.at] = x;
            self.past[self.at + self.taps] = x;
            self.at = (self.at + 1) % self.taps;
        }
        let place = self.phase * PHASES as f64;
        let (row, part) = (place as usize, place.fract() as f32);
        let (a, b) = (&self.table[row * self.taps..][..self.taps], &self.table[(row + 1) * self.taps..][..self.taps]);
        let y: f32 = self.past[self.at..][..self.taps].iter().zip(a.iter().zip(b)).map(|(x, (a, b))| x * (a + (b - a) * part)).sum();
        self.gain = (self.gain + 1. / FADE).min(1.).min(left as f32 / FADE);
        Some(y * self.gain * self.gain * (3. - 2. * self.gain))
    }
}

/// The voice on an output stream of its own, beside the music's on the same
/// device: it can wait for the microphone without the music ever waiting.
pub(super) struct VoiceOut {
    shared: Arc<Shared>,
    monitor: MonitorOut,
    begun: bool,
    active: bool,
}

impl VoiceOut {
    /// Everything is allocated here.
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        VoiceOut { monitor: MonitorOut::new(shared.rate), shared, begun: false, active: false }
    }

    /// From now on the music's stream leaves the voice alone.
    pub(super) fn take_over(&mut self) {
        self.begun = true;
        self.shared.voice_apart.store(true, Release);
    }
    pub(super) fn begun(&self) -> bool { self.begun }

    /// The engine has just taken a period and wants `frames` more, `wait_us`
    /// from now at the latest; `lost` frames went by without the voice.
    pub(super) fn turn(&mut self, frames: usize, lost: usize, wait_us: u64) {
        let (s, m) = (&self.shared, &mut self.monitor);
        if let Some(t) = s.tester.get() { t.block().skip(lost); }
        self.active = s.monitor_open(m);
        if !self.active { return; }
        let (ratio, secs) = (m.ratio(s.rate), frames as f64 / s.rate as f64);
        if let Some(until) = m.waited_us.take() {
            // Packets have to be there a little before the last moment.
            m.backlog.observe(&s.arrivals, until.saturating_sub(600), until.saturating_sub(1200), secs, s.monitor_block.load(Relaxed) as usize, m.in_rate);
        }
        if lost > 0 && !m.filling {
            // The break has been heard: use it to catch up at once.
            m.filling = true;
            s.monitor_gaps.fetch_add(1, Relaxed);
            s.guard_frames.store(s.rate.saturating_mul(6), Relaxed);
        }
        m.backlog.pass((lost + frames) as f64 * ratio);
        let guard = 0.0005 + 0.001 * s.unrest() as f64 / 1000.;
        s.place_voice(m, frames, m.in_rate as f64 * guard, true);
        m.waited_us = Some(s.now_us() + wait_us);
    }

    /// Nothing to be gained by waiting any longer: the packet is there and,
    /// when the voice is being tuned, its pitch as well. When the block is
    /// heard does not depend on it.
    pub(super) fn enough(&self, frames: usize) -> bool {
        let (s, m) = (&self.shared, &self.monitor);
        if !self.active || m.filling { return true; }
        let there = m.feed.as_ref().is_none_or(|f| f.slots() >= m.owed + m.reader.needs(frames, m.step));
        there && (f32::from_bits(s.monitor_tune.load(Relaxed)) <= 0. || s.pitch_is_current())
    }

    /// Fill a block that is heard `ahead_us` from now.
    pub(super) fn render(&mut self, out: &mut [f32], channels: usize, ahead_us: u64) {
        out.fill(0.);
        if !self.active || channels == 0 { return; }
        let (s, m) = (&self.shared, &mut self.monitor);
        let frames = out.len() / channels;
        let before = s.monitor_gaps.load(Relaxed);
        m.skip_owed();
        s.report_waiting(m);
        s.voice_out_us.store(ahead_us, Relaxed);
        s.begin_voice(m, frames);
        let gain = f32::from_bits(s.monitor_gain.load(Relaxed));
        let reverb = f32::from_bits(s.monitor_reverb.load(Relaxed));
        let mut peak = 0.0f32;
        let mut test = s.tester.get().map(|t| t.block());
        for frame in out.chunks_exact_mut(channels) {
            let dry = m.pull(m.step, &s.monitor_gaps);
            let (mut l, mut r) = m.fx.process(m.tuner.process(dry), reverb, gain);
            if let Some(t) = &mut test { l = t.swap(l); r = l; }
            peak = peak.max(l.abs()).max(r.abs());
            if channels == 1 { frame[0] = 0.5 * (l + r); } else { (frame[0], frame[1]) = (l, r); }
        }
        for x in out { *x = if x.is_finite() { x.clamp(-1., 1.) } else { 0. }; }
        s.note_gaps(m, before, frames);
        s.monitor_peak.fetch_max(peak.to_bits(), Relaxed);
    }
}

/// However the stream ends, the microphone goes back to the music's stream.
impl Drop for VoiceOut {
    fn drop(&mut self) {
        if !self.begun { return; }
        // If it never got that far, the music's stream still has it.
        self.shared.return_ring(&mut self.monitor);
        self.shared.voice_apart.store(false, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: u64 = 100_000;

    /// `n` wake-ups on time, each block handed over at once.
    fn calm(p: &mut Pace, from: &mut u64, n: usize) -> Turn {
        let mut last = None;
        for _ in 0..n {
            *from += PERIOD;
            let padding = p.queued.saturating_sub(480);
            let t = p.turn(*from + 300, padding);
            assert_eq!(t.lost, 0);
            p.wrote(t.frames);
            last = Some(t);
        }
        last.unwrap()
    }

    #[test]
    fn the_voice_waits_until_shortly_before_the_engine_comes_again() {
        let (mut p, mut at) = (Pace::new(48_000, 480, 1056), 5_000_000);
        p.wrote(480);
        let t = calm(&mut p, &mut at, 200);
        // 8.5 of 10 ms for the packet, and heard at the very next pass.
        assert_eq!(t.frames, 480);
        assert!((83_000..=86_000).contains(&(t.until - at)), "{}", t.until - at);
        assert!((99_000..=101_000).contains(&(t.heard - at)), "{}", t.heard - at);
        // A wake-up that is late, but not by a period, has lost nothing.
        at += PERIOD;
        let t = p.turn(at + 60_000, 0);
        assert_eq!((t.lost, t.frames), (0, 480));
        assert!(t.until >= at + 60_000 && t.until < at + PERIOD);
        p.wrote(480);
        calm(&mut p, &mut at, 50);
        // The next pass's own wake-up may be waiting already: nothing to do.
        assert_eq!(p.turn(at + 400, 480).frames, 0);
    }

    #[test]
    fn the_irregular_start_of_a_real_stream_does_not_spoil_the_deadline() {
        // Wake-ups of a Realtek output just after Start, in ms.
        for start in [[0., 7.76, 17.45, 27.32], [0., 13.87, 23.86, 33.86], [0., 10.94, 13.04, 23.07]] {
            let mut p = Pace::new(48_000, 480, 1056);
            p.wrote(480);
            let mut last = 0.;
            for k in 0..20 {
                let at = if k < 4 { start[k] } else { start[3] + 10. * (k - 3) as f64 + 0.3 * (k % 3) as f64 };
                let t = p.turn(5_000_000 + (at * MS) as u64, 0);
                p.wrote(t.frames);
                last = (t.until as f64 - 5_000_000.) / MS - (start[3] + 10. * (k as f64 - 3.));
            }
            assert!((7.9..=9.2).contains(&last), "{start:?}: {last:.2} ms after the pass");
        }
    }

    #[test]
    fn a_missed_pass_moves_the_hand_over_forward_and_calm_moves_it_back() {
        let (mut p, mut at) = (Pace::new(48_000, 480, 1056), 5_000_000);
        p.wrote(480);
        let first = calm(&mut p, &mut at, 100);
        let room = |t: &Turn, at: u64| t.until - at;
        let before = room(&first, at);
        let mut rooms = vec![before];
        for _ in 0..3 {
            // Written after the engine had gone: the block is still there.
            at += 2 * PERIOD;
            let t = p.turn(at, 480);
            assert!(t.lost >= 480, "{t:?}");
            p.wrote(t.frames);
            rooms.push(room(&t, at));
        }
        assert!(rooms[1] < before && rooms[2] <= rooms[1], "{rooms:?}");
        assert!(!p.hopeless());
        // Minutes without a fault: as late as at the start again.
        let t = calm(&mut p, &mut at, 60_000);
        assert!(room(&t, at) + 5_000 > before, "{} {before}", room(&t, at));
        assert_eq!(t.frames, 480);
    }

    #[test]
    fn a_stream_that_keeps_missing_the_engine_is_given_up_but_rare_misses_are_not() {
        for (calm_blocks, gives_up) in [(20, true), (3_000, false)] {
            let (mut p, mut at) = (Pace::new(48_000, 480, 1056), 5_000_000);
            p.wrote(480);
            calm(&mut p, &mut at, 10);
            for _ in 0..30 {
                // Longer than even two whole blocks in reserve could cover.
                at += 3 * PERIOD;
                let t = p.turn(at, 0);
                p.wrote(t.frames);
                calm(&mut p, &mut at, calm_blocks);
            }
            assert_eq!(p.hopeless(), gives_up, "a miss every {calm_blocks} blocks");
        }
    }

    /// A deck with ear monitoring on, the microphone's end of its ring, and a
    /// ring for the take that nobody keeps.
    fn monitored() -> (Arc<Shared>, rtrb::Producer<f32>, rtrb::Producer<f32>) {
        let shared = Arc::new(Shared::new(vec![], 48_000));
        let (mic, ring) = rtrb::RingBuffer::<f32>::new(24_000);
        shared.offer_ring(Some((ring, 48_000)));
        shared.monitor_on.store(true, Relaxed);
        shared.monitor_preset.store(0, Relaxed);
        shared.set_test_clock(0.);
        (shared, mic, rtrb::RingBuffer::<f32>::new(16).0)
    }

    /// One period of 10 ms, number `n`: both streams, the packet in between.
    /// `stuck`: the thread of the voice's stream does not run.
    fn period(n: u64, shared: &Shared, music: &mut MonitorOut, voice: Option<&mut VoiceOut>, stuck: bool, sung: &[f32], ends: (&mut rtrb::Producer<f32>, &mut rtrb::Producer<f32>)) -> Vec<f32> {
        let (mut a, mut b, t) = ([0f32; 960], [0f32; 960], n as f64 * 0.01);
        shared.set_test_clock(t);
        shared.render(&mut a, 2, music);
        let mut voice = voice.filter(|v| v.begun() && !stuck);
        shared.set_test_clock(t + 0.0002);
        if let Some(v) = &mut voice { v.turn(480, 0, 8_300); }
        shared.set_test_clock(t + 0.004);
        shared.capture(sung, 1, ends.0, ends.1);
        shared.set_test_clock(t + 0.0085);
        if let Some(v) = voice { v.render(&mut b, 2, 1_500); }
        a.iter().zip(&b).step_by(2).map(|(a, b)| a + b).collect()
    }

    #[test]
    fn the_voice_is_heard_however_long_its_own_stream_took_to_open() {
        for opened in (6..=70).step_by(4) {
            let (shared, mut mic, mut unheard) = monitored();
            shared.voice_due_us.store(shared.now_us() + 600_000, Relaxed);
            let (mut music, mut voice) = (MonitorOut::new(48_000), VoiceOut::new(shared.clone()));
            let mut heard = [0; 3];
            for n in 0..400 {
                if n == opened { voice.take_over(); }
                // Once it runs, its thread stands still for a second and a half.
                let stuck = (200..350).contains(&n);
                let out = period(n, &shared, &mut music, Some(&mut voice), stuck, &[0.1; 480], (&mut unheard, &mut mic));
                heard[(n >= 200) as usize + (n >= 350) as usize] += usize::from(out.iter().any(|x| *x != 0.));
            }
            assert!(heard[0] > 200 - opened.min(60) as usize - 15 && heard[2] > 35, "opened after {opened}0 ms: {heard:?} blocks of 200, 150 and 50");
        }
    }

    #[test]
    fn the_ring_is_not_lost_when_the_voices_stream_ends_at_once() {
        for (turns, handed) in [(0, false), (1, false), (1, true)] {
            let (shared, mut mic, mut unheard) = monitored();
            let (mut music, mut heard) = (MonitorOut::new(48_000), 0);
            for n in 0..100 {
                if n == 50 {
                    let mut voice = VoiceOut::new(shared.clone());
                    voice.take_over();
                    for _ in 0..turns { voice.turn(480, 0, 8_300); }
                    if handed { for _ in 0..2 { shared.render(&mut [0f32; 960], 2, &mut music); } }
                }
                let out = period(n, &shared, &mut music, None, false, &[0.1; 480], (&mut unheard, &mut mic));
                heard += usize::from(n > 55 && out.iter().any(|x| *x != 0.));
            }
            assert_eq!(heard, 44, "{turns} turns, handed over: {handed}");
        }
    }

    /// Both threads are woken by the same pass of the engine: they do meet.
    #[test]
    fn the_ring_is_not_lost_when_both_streams_reach_for_it_at_once() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        const ROUNDS: usize = 40_000;
        let (shared, _mic, _) = monitored();
        let (mut m, mut v) = (MonitorOut::new(48_000), MonitorOut::new(48_000));
        assert!(shared.monitor_open(&mut m));
        shared.voice_apart.store(true, SeqCst);
        let (go, done, m, mut lost) = (AtomicUsize::new(0), AtomicUsize::new(0), std::sync::Mutex::new(m), 0);
        let spin = |n: usize| for _ in 0..n { std::hint::spin_loop(); };
        let await_round = |a: &AtomicUsize, r: usize| while a.load(SeqCst) < r { std::hint::spin_loop(); };
        std::thread::scope(|scope| {
            scope.spawn(|| for r in 1..=ROUNDS {
                await_round(&go, r);
                let mut m = m.lock().unwrap();
                spin(r * 7 % 40);
                shared.hand_back(&mut m);
                drop(m);
                done.store(r, SeqCst);
            });
            for r in 1..=ROUNDS {
                // A new stream of the voice: it has seen nothing yet.
                (v.generation, v.feed) = (0, None);
                go.store(r, SeqCst);
                spin(r * 13 % 40);
                shared.monitor_open(&mut v);
                await_round(&done, r);
                // The next blocks, undisturbed.
                shared.hand_back(&mut m.lock().unwrap());
                shared.monitor_open(&mut v);
                if v.feed.is_none() {
                    lost += 1;
                    v.feed = Some(rtrb::RingBuffer::<f32>::new(16).1);
                }
                // Back to the music's side.
                let mut m = m.lock().unwrap();
                (m.feed, m.generation) = (v.feed.take(), shared.monitor_generation.load(SeqCst));
            }
        });
        assert_eq!(lost, 0, "of {ROUNDS} moves");
    }

    #[test]
    fn the_voice_leaves_the_musics_stream_without_a_click() {
        let (shared, mut mic, mut unheard) = monitored();
        let (mut music, mut voice) = (MonitorOut::new(48_000), VoiceOut::new(shared.clone()));
        let (mut tape, mut at) = (Vec::new(), 0);
        for n in 0..200 {
            if n == 100 { voice.take_over(); }
            let sung: Vec<f32> = (0..480).map(|i| 0.5 * (std::f32::consts::TAU * 210.3 * (at + i) as f32 / 48_000.).sin()).collect();
            at += 480;
            tape.extend(period(n, &shared, &mut music, Some(&mut voice), false, &sung, (&mut unheard, &mut mic)));
        }
        // The tone's own steps are 0.014.
        let step = tape[24_000..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        let silent = tape[24_000..].iter().filter(|x| x.abs() < 1e-4).count() / 48;
        assert!(step < 0.017 && silent < 90, "{step}, {silent} ms of silence");
    }

    /// The voice's stream takes over and ends again before the music's has
    /// let go of the ring: that one is already silent and has to begin anew.
    #[test]
    fn the_voice_comes_back_to_the_musics_stream_without_a_click() {
        let (shared, mut mic, mut unheard) = monitored();
        let (mut music, mut tape) = (MonitorOut::new(48_000), Vec::new());
        for n in 0..150u64 {
            let mut voice = (n == 100).then(|| VoiceOut::new(shared.clone()));
            if let Some(v) = &mut voice { v.take_over(); }
            let sung: Vec<f32> = (0..480).map(|i| 0.5 * (std::f32::consts::TAU * 210.3 * (n * 480 + i) as f32 / 48_000.).sin()).collect();
            tape.extend(period(n, &shared, &mut music, voice.as_mut(), false, &sung, (&mut unheard, &mut mic)));
        }
        let step = tape[24_000..].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        assert!(step < 0.017 && tape[60_000..].iter().any(|x| x.abs() > 0.4), "{step}");
    }

    /// The microphone is closed, or opened anew, while either stream still
    /// holds the ring of before: nobody may bring that one back.
    #[test]
    fn the_ring_of_a_closed_microphone_does_not_come_back() {
        for (apart, anew) in [(false, false), (false, true), (true, false), (true, true)] {
            let (shared, _mic, _) = monitored();
            let (mut music, mut voice) = (MonitorOut::new(48_000), VoiceOut::new(shared.clone()));
            let pass = |music: &mut MonitorOut| shared.render(&mut [0f32; 960], 2, music);
            pass(&mut music);
            assert!(music.feed.is_some());
            if apart {
                voice.take_over();
                for _ in 0..2 { pass(&mut music); }
                voice.turn(480, 0, 0);
                assert!(music.feed.is_none() && voice.monitor.feed.is_some());
            }
            // As `close_input` and `open_input` do.
            shared.offer_ring(None);
            if anew { shared.offer_ring(Some((rtrb::RingBuffer::<f32>::new(123).1, 44_100))); }
            // The voice moves the other way at the same moment.
            if apart { drop(voice); } else { voice.take_over(); }
            pass(&mut music);
            pass(&mut music);
            let slot = shared.monitor_feed.lock().unwrap();
            let there = slot.as_ref().map(|f| f.0.buffer().capacity()).or(music.feed.as_ref().filter(|_| apart).map(|f| f.buffer().capacity()));
            assert_eq!(there, anew.then_some(123), "the voice had its own stream: {apart}");
        }
    }

    #[test]
    fn an_output_stream_that_ends_leaves_the_ring_to_the_next() {
        let (shared, mut mic, mut unheard) = monitored();
        for stream in 0..3 {
            let (mut seat, mut heard) = (super::super::Seat::new(shared.clone()), 0);
            for n in 0..50 {
                shared.set_test_clock((stream * 50 + n) as f64 * 0.01);
                shared.capture(&[0.1f32; 480], 1, &mut unheard, &mut mic);
                let mut out = [0f32; 960];
                seat.render(&mut out, 2);
                heard += usize::from(out.iter().any(|x| *x != 0.));
            }
            assert!(heard > 40, "stream {stream}: {heard}");
        }
    }

    /// One callback for both directions (ASIO): nothing may wait in between.
    #[test]
    fn with_one_clock_for_both_the_voice_goes_out_with_the_block_it_came_in() {
        for block in [64, 128, 256] {
            let shared = Shared::new(vec![], 48_000);
            shared.synchronous.store(true, Relaxed);
            let (mut mic, ring) = rtrb::RingBuffer::<f32>::new(24_000);
            *shared.monitor_feed.lock().unwrap() = Some((ring, 48_000));
            shared.monitor_generation.fetch_add(1, Relaxed);
            shared.monitor_on.store(true, Relaxed);
            shared.monitor_preset.store(0, Relaxed);
            let (mut unheard, mut monitor) = (rtrb::RingBuffer::<f32>::new(16).0, MonitorOut::new(48_000));
            let (mut out, mut late) = (vec![0.; block * 2], 0);
            for n in 0..500 {
                let sung: Vec<f32> = (0..block).map(|i| ((n * block + i) % 1_000) as f32 / 4_000. + 0.01).collect();
                shared.capture(&sung, 1, &mut unheard, &mut mic);
                shared.render(&mut out, 2, &mut monitor);
                if n > 2 { late += out.chunks_exact(2).zip(&sung).filter(|(y, x)| (y[0] - **x).abs() > 1e-5).count(); }
            }
            assert_eq!((late, shared.monitor_gaps.load(Relaxed)), (0, 0), "{block}");
        }
    }

    #[test]
    fn the_musics_stream_holds_the_voice_back_only_while_the_other_is_about_to_open() {
        let shared = Shared::new(vec![], 48_000);
        let (mut mic, ring) = rtrb::RingBuffer::<f32>::new(24_000);
        *shared.monitor_feed.lock().unwrap() = Some((ring, 48_000));
        shared.monitor_generation.fetch_add(1, Relaxed);
        shared.monitor_on.store(true, Relaxed);
        shared.monitor_preset.store(0, Relaxed);
        shared.set_test_clock(0.);
        shared.voice_due_us.store(shared.now_us() + 600_000, Relaxed);
        let (mut unheard, mut monitor) = (rtrb::RingBuffer::<f32>::new(16).0, MonitorOut::new(48_000));
        let mut first = None;
        for n in 0..100 {
            shared.set_test_clock(n as f64 * 0.01);
            shared.capture(&[0.1f32; 480], 1, &mut unheard, &mut mic);
            let mut out = [0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
            if out.iter().any(|x| *x != 0.) { first.get_or_insert(n); }
        }
        // It never came: heard at once when the time is over, and not late.
        assert!((60..=62).contains(&first.unwrap()), "{first:?}");
        assert!(shared.monitor_reported_ms() < 25., "{}", shared.monitor_reported_ms());
        assert_eq!(shared.monitor_gaps.load(Relaxed), 0);
    }

    #[test]
    fn a_tuned_voice_waits_for_the_pitch_of_its_newest_packet_and_an_untuned_one_does_not() {
        let shared = Arc::new(Shared::new(vec![], 48_000));
        let (mut mic, ring) = rtrb::RingBuffer::<f32>::new(24_000);
        *shared.monitor_feed.lock().unwrap() = Some((ring, 48_000));
        shared.monitor_generation.fetch_add(1, Relaxed);
        shared.monitor_on.store(true, Relaxed);
        let mut unheard = rtrb::RingBuffer::<f32>::new(16).0;
        let mut out = VoiceOut::new(shared.clone());
        out.take_over();
        let mut packet = |n: u64| {
            shared.set_test_clock(n as f64 * 0.01 + 0.004);
            shared.capture(&[0.1f32; 480], 1, &mut unheard, &mut mic);
        };
        for n in 0..40 {
            shared.set_test_clock(n as f64 * 0.01);
            out.turn(480, 0, 8_500);
            packet(n);
            out.render(&mut [0.; 960], 2, 0);
        }
        // The packet for the next block is not there yet.
        shared.set_test_clock(0.4);
        out.turn(480, 0, 8_500);
        assert!(!out.enough(480));
        packet(40);
        assert!(out.enough(480));
        shared.monitor_tune.store(1f32.to_bits(), Relaxed);
        assert!(!out.enough(480));
        shared.analysed.store(41 * 480, Relaxed);
        assert!(out.enough(480));
    }

    /// A tone read at `step` input samples an output sample: its level, and
    /// everything that is not the tone, in dB.
    fn tone(ratio: f64, step: f64, hz: f64) -> (f64, f64) {
        let (mut tx, mut rx) = rtrb::RingBuffer::<f32>::new(200_000);
        let w = std::f64::consts::TAU * hz / (48_000. * ratio);
        for i in 0..190_000 { tx.push((w * i as f64).sin() as f32 * 0.5).unwrap(); }
        let mut r = Reader::new();
        r.tune(ratio);
        let mut taken = 0;
        let y: Vec<f64> = (0..48_000).map(|_| r.next(&mut rx, step, usize::MAX, &mut taken).unwrap() as f64).skip(1_000).collect();
        let (mut c, mut s) = (0., 0.);
        for (i, v) in y.iter().enumerate() { let (a, b) = (w * step * i as f64).sin_cos(); s += v * a; c += v * b; }
        let (s, c) = (s * 2. / y.len() as f64, c * 2. / y.len() as f64);
        let rest = y.iter().enumerate().map(|(i, v)| { let (a, b) = (w * step * i as f64).sin_cos(); (v - s * a - c * b).powi(2) }).sum::<f64>() / y.len() as f64;
        (20. * (s.hypot(c) / 0.5).log10(), 10. * (rest / 0.125).log10())
    }

    #[test]
    fn following_the_clock_does_not_dull_the_voice() {
        // A straight line between samples: -1.3 dB and -24 dB at 10 kHz.
        for (ratio, step) in [(1., 1.0001), (44.1 / 48., 44.1 / 48. * 1.00003), (2., 2.00006)] {
            for (hz, noise) in [(1_000., -60.), (5_000., -50.), (10_000., -50.)] {
                let (level, rest) = tone(ratio, step, hz);
                assert!(level.abs() < 0.1 && rest < noise, "{ratio} {hz}: {level:.2} dB, rest {rest:.0} dB");
            }
        }
    }

    #[test]
    fn the_voice_fades_out_where_the_ring_ends_and_in_where_it_starts() {
        let (mut tx, mut rx) = rtrb::RingBuffer::<f32>::new(4_096);
        for _ in 0..1_000 { tx.push(0.5).unwrap(); }
        let (mut r, mut taken) = (Reader::new(), 0);
        let y: Vec<f32> = (0..1_000).map(|i| r.next(&mut rx, 1., 1_000 - i, &mut taken).unwrap()).collect();
        assert!(r.next(&mut rx, 1., 0, &mut taken).is_none());
        assert_eq!(taken, 1_000);
        let jump = y.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
        assert!(y[0].abs() < 0.02 && y[999].abs() < 0.02 && jump < 0.02, "{} {} {jump}", y[0], y[999]);
        assert!((y[500] - 0.5).abs() < 1e-3);
    }
}
