//! Measurements behind the ear-monitoring delay. Nothing here runs in the
//! app or in a normal test run: every device test is ignored, opens no
//! microphone, and the only streams are shared-mode playback of zeros.

#[cfg(windows)]
mod device {
    use crate::deck::wasapi::bench::{self, Shot};

    /// What the endpoints of this computer offer. Opens no stream.
    #[test]
    #[ignore = "reads endpoint capabilities of this computer; opens no stream"]
    fn endpoint_capabilities() {
        for line in bench::capabilities() { eprintln!("{line}"); }
    }

    fn quantile(v: &mut [f64], q: f64) -> f64 {
        if v.is_empty() { return f64::NAN; }
        v.sort_by(f64::total_cmp);
        v[((v.len() - 1) as f64 * q).round() as usize]
    }

    fn describe(name: &str, mut v: Vec<f64>) {
        if v.is_empty() { return; }
        let mean = v.iter().sum::<f64>() / v.len() as f64;
        let (lo, p50, p99, hi) = (quantile(&mut v, 0.), quantile(&mut v, 0.5), quantile(&mut v, 0.99), quantile(&mut v, 1.));
        eprintln!("  {name:<34} n={:<5} mean={mean:8.3} min={lo:8.3} p50={p50:8.3} p99={p99:8.3} max={hi:8.3}", v.len());
    }

    fn report(title: &str, rate: u32, period: u32, shots: &[Shot]) {
        let ms = |t: u64| t as f64 / 1e4;
        let steady = &shots[shots.len().min(20)..];
        eprintln!("{title}: rate={rate} period={period} events={}", shots.len());
        describe("event interval ms", steady.windows(2).map(|w| ms(w[1].event) - ms(w[0].event)).collect());
        describe("padding at event, frames", steady.iter().map(|s| s.padding as f64).collect());
        describe("engine read after event, ms", steady.iter().filter(|s| s.read > 0).map(|s| ms(s.read) - ms(s.event)).collect());
        describe("write finished after event, ms", steady.iter().map(|s| ms(s.written) - ms(s.event)).collect());
        // Time from the write until its first frame is at the converter, by the endpoint's own clock.
        describe("event to first new frame heard, ms", steady.iter().filter(|s| s.clock > 0)
            .map(|s| (s.before as f64 - s.position) / rate as f64 * 1000. + ms(s.clock) - ms(s.event)).collect());
        if std::env::var("MONITOR_BENCH_START").is_ok() {
            // The first events: event ms, padding, frames written before, endpoint position.
            let t0 = shots.first().map_or(0, |s| s.event);
            for s in shots.iter().take(8) {
                eprintln!("    {:7.2} ms  padding {:4}  before {:5}  position {:7.0} at {:+.2} ms", ms(s.event) - ms(t0), s.padding, s.before, s.position, ms(s.clock) - ms(s.event));
            }
        }
    }

    /// The voice's stream beside the music's on the real device, zeros only.
    /// Uses 2 x `MONITOR_BENCH_SECS` - 1 seconds of the ledger.
    #[test]
    #[ignore = "opens two silent shared playback streams of zeros for a few seconds"]
    fn silent_two_streams() {
        let secs: f64 = std::env::var("MONITOR_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(2.);
        let phase = std::env::var("MONITOR_BENCH_PHASE").ok().and_then(|v| v.parse().ok()).unwrap_or(0.75);
        let p = bench::two_streams(secs, phase, std::env::var("MONITOR_BENCH_ALONE").is_ok()).unwrap();
        let (rate, ms) = (p.music.rate as f64, |t: u64| t as f64 / 1e4);
        report("music", p.music.rate, p.music.period, &p.music.shots);
        report("voice", p.music.rate, p.music.period, &p.voice);
        eprintln!("  written, ms after the event: {}", p.voice.iter().skip(8).step_by(4).map(|s| format!("{:.1}", ms(s.written) - ms(s.event))).collect::<Vec<_>>().join(" "));
        eprintln!("voice kept its stream: {}  ended: {:?}  gaps: {}", p.apart, p.ended, p.gaps);
        describe("delay told, ms", p.told[p.told.len().min(60)..].to_vec());
        // A pass that finds nothing makes the written frames fall behind the
        // clock by what was missing, for good.
        for (name, shots) in [("music", &p.music.shots), ("voice", &p.voice)] {
            let Some(t0) = shots.first().map(|s| s.event) else { continue };
            let ahead: Vec<f64> = shots.iter().filter(|s| s.clock > 0 && s.position > 0.).map(|s| (s.before as f64 - s.position) / rate * 1e3 + ms(s.clock) - ms(s.event)).collect();
            let steps: Vec<String> = ahead.windows(2).zip(shots.iter().filter(|s| s.clock > 0 && s.position > 0.).skip(1)).filter(|(w, _)| (w[1] - w[0]).abs() > 1.5)
                .map(|(w, s)| format!("{:.0} ms: {:.1} -> {:.1}", ms(s.event) - ms(t0), w[0], w[1])).collect();
            eprintln!("  {name}: first {:.2}, last {:.2} ms from event to converter; jumps: {steps:?}", ahead[0], ahead[ahead.len() - 1]);
        }
    }

    /// How late the thread that hands over the voice would run. No sound device.
    #[test]
    #[ignore = "times two sleeping audio threads for MONITOR_BENCH_SECS seconds; no sound device"]
    fn wake_lateness() {
        let secs: f64 = std::env::var("MONITOR_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30.);
        let [timer, bell] = bench::wake_lateness(secs).unwrap();
        for (name, v) in [("after a timer, ms", timer), ("after the packet event, ms", bell)] {
            let over = |ms: f64| v.iter().filter(|x| **x > ms).count();
            eprintln!("  over 0.5/1/1.5/2/3/5 ms: {:?} of {}", [0.5, 1., 1.5, 2., 3., 5.].map(over), v.len());
            describe(name, v);
        }
    }

    /// Set `MONITOR_BENCH_SECS` (default 3) and `MONITOR_BENCH_LATE` (ms after
    /// the event at which each block is written, comma separated).
    #[test]
    #[ignore = "opens a silent shared playback stream of zeros for a few seconds"]
    fn silent_output_timing() {
        let secs: f64 = std::env::var("MONITOR_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(3.);
        let raw = std::env::var("MONITOR_BENCH_RAW").is_ok();
        let watch = std::env::var("MONITOR_BENCH_WATCH").is_ok();
        let late = std::env::var("MONITOR_BENCH_LATE").unwrap_or("0".into());
        for ms in late.split(',').filter_map(|v| v.trim().parse::<f64>().ok()) {
            let run = bench::silent(secs, ms, raw, watch).unwrap();
            report(&format!("late={ms} ms raw={raw} watch={watch} latency={:.3} ms capacity={} {}", run.latency as f64 / 1e4, run.capacity, run.note), run.rate, run.period, &run.shots);
        }
    }
}

/// Two device clocks in virtual time around the real ring, steering, queue
/// and mixing code. The microphone signal counts its own samples, so every
/// sample heard says when it was sung.
#[cfg(windows)]
pub(super) mod clocks {
    use crate::deck::voice::{Pace, VoiceOut};
    use crate::deck::wasapi::RenderQueue;
    use crate::deck::{MonitorOut, Shared};
    use rtrb::RingBuffer;
    use std::sync::atomic::Ordering::Relaxed;

    /// Small, seeded, good enough for jitter.
    pub struct Dice(pub u64);
    impl Dice {
        pub fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn exp(&mut self, mean: f64) -> f64 { -mean * (1. - self.next()).ln() }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct World {
        pub in_rate: u32, pub input: usize,
        pub out_rate: u32, pub output: usize,
        /// When a microphone packet arrives after an engine pass, 0..1 of an output period.
        pub phase: f64,
        /// How fast the microphone's clock runs against the output's.
        pub ppm: f64,
        /// Milliseconds: ordinary lateness of a pass, a packet or a wake-up.
        pub jitter: f64,
        /// Chance that a thread wakes 1 to 6 ms late.
        pub late: f64,
        pub secs: f64, pub seed: u64,
        /// Both devices alone: every event wants exactly one whole buffer.
        pub exclusive: bool,
        /// The microphone or the output thread stands still: from, for (seconds).
        pub mic_stall: Option<(f64, f64)>, pub out_stall: Option<(f64, f64)>,
    }
    impl World {
        pub fn new(input: usize, output: usize) -> Self {
            World { in_rate: 48_000, input, out_rate: 48_000, output, phase: 0.5, ppm: 0., jitter: 0.08, late: 0., secs: 20., seed: 0x9e3779b97f4a7c15, exclusive: false, mic_stall: None, out_stall: None }
        }
    }

    #[derive(Clone, Debug, Default)]
    pub struct Outcome {
        /// From the middle of the voice's sample period at the microphone to the
        /// engine pass plus its place in the block, ms. The converters and
        /// whatever the driver holds behind the engine come on top.
        pub mean: f64, pub p99: f64, pub max: f64,
        /// Interruptions of the voice after it first sounded, and how much was lost.
        pub voice_gaps: usize, pub voice_lost_ms: f64,
        /// Engine passes that found less than a period queued (music breaks up).
        pub music_gaps: usize,
        /// The delay each second.
        pub track: Vec<f64>,
        /// The delay the deck reports (without what the driver holds), mean.
        pub reported: f64,
        /// Gaps the deck itself counted and would show.
        pub counted: u64,
    }

    pub const STEP: f64 = 1. / (1u64 << 23) as f64;
    pub const WRAP: u64 = 1 << 21;

    /// Listens to the headphones and tells from each sample when it was sung.
    pub struct Meter {
        origin: f64, real_in: f64, out_rate: f64,
        delays: Vec<f64>, second: Vec<f64>, in_second: usize,
        speaking: bool, silent: bool, since_silence: usize, blend: usize, last: f64,
        outcome: Outcome,
        /// Seconds before the delay counts.
        pub settled: f64,
    }
    impl Meter {
        pub fn new(origin: f64, real_in: f64, out_rate: u32) -> Self {
            Meter { origin, real_in, out_rate: out_rate as f64, delays: vec![], second: vec![], in_second: 1, speaking: false, silent: true, since_silence: 0, blend: 0, last: 20., outcome: Outcome::default(), settled: 8. }
        }
        pub fn hear(&mut self, x: f32, at: f64) {
            if x == 0. {
                // Samples blended into the silence say nothing about time.
                let blend = self.blend.min(128);
                self.delays.truncate(self.delays.len().saturating_sub(blend));
                self.second.truncate(self.second.len().saturating_sub(blend));
                self.blend = 0;
                self.since_silence = 0;
                if self.speaking {
                    self.outcome.voice_lost_ms += 1e3 / self.out_rate;
                    if !self.silent { self.outcome.voice_gaps += 1; }
                }
                self.silent = true;
            } else {
                self.speaking = true;
                self.silent = false;
                self.since_silence += 1;
                if self.since_silence <= 240 { return; }
                let index = x as f64 / STEP;
                // The counter wraps; take the sample nearest to now. Around
                // the wrap the interpolation reads nonsense.
                let now = (at - self.origin) * self.real_in;
                let due = (now - self.last * 1e-3 * self.real_in).rem_euclid(WRAP as f64);
                if (400. ..WRAP as f64 - 400.).contains(&due) {
                    let laps = ((now - index) / WRAP as f64).floor();
                    let delay = (now - index - laps * WRAP as f64) / self.real_in * 1e3;
                    // Fading changes the level and with it the count.
                    if delay < 200. {
                        self.last = delay;
                        if at > self.settled { self.delays.push(delay); self.blend += 1; }
                        self.second.push(delay);
                    }
                }
            }
            if at >= self.in_second as f64 {
                self.outcome.track.push(self.second.iter().sum::<f64>() / self.second.len().max(1) as f64);
                self.second.clear();
                self.in_second += 1;
            }
        }
        pub fn finish(mut self, reported: f64) -> Outcome {
            self.delays.sort_by(f64::total_cmp);
            let (mut o, d) = (self.outcome, self.delays);
            if !d.is_empty() {
                o.mean = d.iter().sum::<f64>() / d.len() as f64;
                o.p99 = d[(d.len() - 1) * 99 / 100];
                o.max = *d.last().unwrap();
            }
            o.reported = reported;
            o
        }
    }

    pub fn run(w: &World) -> Outcome {
        let s = Shared::new(vec![], w.out_rate);
        let (mut voice, heard) = RingBuffer::<f32>::new(w.in_rate as usize / 2);
        *s.monitor_feed.lock().unwrap() = Some((heard, w.in_rate));
        s.monitor_generation.fetch_add(1, Relaxed);
        s.monitor_on.store(true, Relaxed);
        s.monitor_preset.store(0, Relaxed);
        let mut monitor = MonitorOut::new(w.out_rate);
        let mut unheard = RingBuffer::<f32>::new(16).0;
        let mut dice = Dice(w.seed);
        let mut queue = RenderQueue::default();
        let period = w.output as f64 / w.out_rate as f64;
        let real_in = w.in_rate as f64 * (1. + w.ppm * 1e-6);
        let packet = w.input as f64 / real_in;
        let ms = 1e-3;
        // Capture time of microphone sample 0, so that packet 0 is complete at the wanted phase.
        let origin = w.phase * period - packet;
        let capacity = (w.out_rate as usize * 22 / 1000).max(w.output * 3) as u32;

        let mut sent = 0u64;
        let mut packets = 0u64;
        let arrival = |dice: &mut Dice, n: u64| {
            let mut t = origin + packet * (n + 1) as f64 + dice.exp(w.jitter * ms);
            if dice.next() < w.late { t += (1. + 5. * dice.next()) * ms; }
            if let Some((from, len)) = w.mic_stall { if t >= from && t < from + len { t = from + len + n as f64 * 1e-9; } }
            t
        };
        let mut next_packet = arrival(&mut dice, 0);
        // Frames in the endpoint: per frame, the voice sample (0 when silent).
        let capacity = if w.exclusive { w.output as u32 } else { capacity };
        let prime = RenderQueue::default().request(w.out_rate, w.output as u32, capacity, (!w.exclusive).then_some(0)).0 as usize;
        let mut endpoint: std::collections::VecDeque<f32> = std::iter::repeat_n(0., prime).collect();
        let mut buffer = vec![0f32; capacity as usize * 2];
        let mut block = vec![0f32; w.input];
        let mut meter = Meter::new(origin, real_in, w.out_rate);
        let (mut told, mut told_n) = (0., 0u64);
        let mut busy_until = 0f64;
        let mut last_packet = 0f64;
        let passes = (w.secs / period) as u64;
        let mut lateness = 0.;
        let mut woken: Option<f64> = None;
        for k in 0..passes {
            let ideal = k as f64 * period;
            let pass = ideal + lateness;
            // Whatever the output thread still had to do before this pass.
            if let Some(at) = woken.filter(|t| *t < pass) {
                step(&s, &mut monitor, &mut queue, &mut buffer, &mut endpoint, w, capacity, at, &mut voice, &mut unheard, &mut block, &mut sent, &mut packets, &mut next_packet, &mut last_packet, &mut |n| arrival(&mut dice, n), &mut busy_until);
                woken = None;
                if meter.speaking { told += s.monitor_reported_ms(); told_n += 1; }
            }
            // The engine takes one period.
            if endpoint.len() < w.output && k > 20 { meter.outcome.music_gaps += 1; }
            for i in 0..w.output {
                let Some(x) = endpoint.pop_front() else { break };
                meter.hear(x, ideal + i as f64 / w.out_rate as f64);
            }
            if woken.is_none() {
                let mut wake = pass + 0.02 * ms + dice.exp(0.03 * ms);
                if dice.next() < w.late { wake += (1. + 5. * dice.next()) * ms; }
                if let Some((from, len)) = w.out_stall { if wake >= from && wake < from + len { wake = from + len; } }
                woken = Some(wake.max(busy_until));
            }
            lateness = dice.exp(w.jitter * ms);
            if dice.next() < 0.004 { lateness += 2. * dice.next() * ms; }
        }
        meter.outcome.counted = s.monitor_gaps.load(Relaxed);
        meter.finish(told / told_n.max(1) as f64)
    }

    /// The microphone in virtual time.
    struct Mic<'a> { w: &'a World, s: &'a Shared, origin: f64, packet: f64, next: f64, sent: u64, packets: u64, block: Vec<f32>, voice: rtrb::Producer<f32>, unheard: rtrb::Producer<f32> }
    impl Mic<'_> {
        fn due(&self, dice: &mut Dice) -> f64 {
            let mut t = self.origin + self.packet * (self.packets + 1) as f64 + dice.exp(self.w.jitter * 1e-3);
            if dice.next() < self.w.late { t += (1. + 5. * dice.next()) * 1e-3; }
            if let Some((from, len)) = self.w.mic_stall { if t >= from && t < from + len { t = from + len + self.packets as f64 * 1e-9; } }
            t
        }
        fn deliver(&mut self, now: f64, dice: &mut Dice) {
            while self.next <= now {
                for x in self.block.iter_mut() { *x = (((self.sent % WRAP) as f64 + 0.5) * STEP) as f32; self.sent += 1; }
                self.s.set_test_clock(self.next);
                self.s.in_latency_us.store((self.w.input as f64 / self.w.in_rate as f64 * 1e6) as u64, Relaxed);
                self.s.capture(&self.block, 1, &mut self.unheard, &mut self.voice);
                self.packets += 1;
                self.next = self.due(dice).max(self.next);
            }
        }
    }

    enum Doing { Asleep, Woken(f64), Waiting(f64), Writing(f64) }

    /// The voice on a stream of its own beside the music's, both read by the
    /// same engine pass. Real code: deadline, reading, mixing, both queues.
    pub fn run_apart(w: &World) -> Outcome {
        let s = std::sync::Arc::new(Shared::new(vec![], w.out_rate));
        let (voice, heard) = RingBuffer::<f32>::new(w.in_rate as usize / 2);
        *s.monitor_feed.lock().unwrap() = Some((heard, w.in_rate));
        s.monitor_generation.fetch_add(1, Relaxed);
        s.monitor_on.store(true, Relaxed);
        s.monitor_preset.store(0, Relaxed);
        let mut out = VoiceOut::new(s.clone());
        out.take_over();
        let (mut music, mut queue) = (MonitorOut::new(w.out_rate), RenderQueue::default());
        let mut dice = Dice(w.seed);
        let period = w.output as f64 / w.out_rate as f64;
        let real_in = w.in_rate as f64 * (1. + w.ppm * 1e-6);
        let (packet, ms) = (w.input as f64 / real_in, 1e-3);
        let origin = w.phase * period - packet;
        let capacity = (w.out_rate as usize * 22 / 1000).max(w.output * 3) as u32;
        let mut mic = Mic { w, s: &s, origin, packet, next: 0., sent: 0, packets: 0, block: vec![0.; w.input], voice, unheard: RingBuffer::<f32>::new(16).0 };
        mic.next = mic.due(&mut dice);
        let mut pace = Pace::new(w.out_rate, w.output as u32, capacity);
        let ticks = |t: f64| (t * 1e7 + 1e7) as u64;
        let mut turn = pace.turn(ticks(0.), 0);
        pace = Pace::new(w.out_rate, w.output as u32, capacity);
        pace.wrote(w.output as u32);
        let mut voiced: std::collections::VecDeque<f32> = std::iter::repeat_n(0., w.output).collect();
        let mut music_left = queue.request(w.out_rate, w.output as u32, capacity, Some(0)).0;
        queue = RenderQueue::default();
        let (mut data, mut mixed) = (vec![0f32; capacity as usize * 2], vec![0f32; capacity as usize * 2]);
        let mut meter = Meter::new(origin, real_in, w.out_rate);
        let (mut told, mut told_n) = (0., 0u64);
        let (mut doing, mut pending, mut music_at, mut lateness) = (Doing::Asleep, false, None::<f64>, 0.);
        for k in 0..(w.secs / period) as u64 {
            let ideal = k as f64 * period;
            let pass = ideal + lateness;
            loop {
                let at = match doing { Doing::Asleep => f64::INFINITY, Doing::Woken(t) | Doing::Waiting(t) | Doing::Writing(t) => t };
                let t = at.min(music_at.unwrap_or(f64::INFINITY));
                if t >= pass { break; }
                mic.deliver(t, &mut dice);
                s.set_test_clock(t);
                if music_at.take_if(|m| *m <= at).is_some() {
                    let n = queue.request(w.out_rate, w.output as u32, capacity, Some(music_left)).0;
                    s.render(&mut mixed[..n as usize * 2], 2, &mut music);
                    music_left += n;
                    continue;
                }
                doing = match doing {
                    Doing::Woken(_) => {
                        turn = pace.turn(ticks(t), voiced.len() as u32);
                        if turn.frames == 0 {
                            if std::mem::take(&mut pending) { Doing::Woken(t) } else { Doing::Asleep }
                        } else {
                            out.turn(turn.frames as usize, turn.lost as usize, (turn.until - ticks(t).min(turn.until)) / 10);
                            Doing::Waiting(t)
                        }
                    }
                    Doing::Waiting(_) if out.enough(turn.frames as usize) || ticks(t) >= turn.until => {
                        out.render(&mut data[..turn.frames as usize * 2], 2, turn.heard.saturating_sub(ticks(t)) / 10);
                        if meter.speaking { told += s.monitor_reported_ms(); told_n += 1; }
                        Doing::Writing(t + 0.2 * ms)
                    }
                    Doing::Waiting(_) => {
                        let bell = mic.next + 0.005 * ms + dice.exp(0.012 * ms);
                        let mut timer = (turn.until as f64 / 1e7 - 1.).max(t) + 0.1 * ms + dice.exp(0.26 * ms);
                        if dice.next() < w.late { timer += (1. + 5. * dice.next()) * ms; }
                        Doing::Waiting(bell.min(timer))
                    }
                    _ => {
                        voiced.extend(data[..turn.frames as usize * 2].iter().step_by(2));
                        pace.wrote(turn.frames);
                        if std::mem::take(&mut pending) { Doing::Woken(t) } else { Doing::Asleep }
                    }
                };
            }
            if (music_left as usize) < w.output && k > 20 { meter.outcome.music_gaps += 1; }
            music_left = music_left.saturating_sub(w.output as u32);
            for i in 0..w.output { meter.hear(voiced.pop_front().unwrap_or(0.), ideal + i as f64 / w.out_rate as f64); }
            let wake = |dice: &mut Dice| {
                let mut t = pass + 0.02 * ms + dice.exp(0.03 * ms);
                if dice.next() < w.late { t += (1. + 5. * dice.next()) * ms; }
                if let Some((from, len)) = w.out_stall { if t >= from && t < from + len { t = from + len; } }
                t
            };
            if music_at.is_none() { music_at = Some(wake(&mut dice)); }
            if matches!(doing, Doing::Asleep) { doing = Doing::Woken(wake(&mut dice)); } else { pending = true; }
            lateness = dice.exp(w.jitter * ms);
            if dice.next() < 0.004 { lateness += 2. * dice.next() * ms; }
        }
        meter.outcome.counted = s.monitor_gaps.load(Relaxed);
        meter.finish(told / told_n.max(1) as f64)
    }

    /// The output thread as it is now: woken by the event, it renders at once.
    #[allow(clippy::too_many_arguments)]
    fn step(s: &Shared, monitor: &mut MonitorOut, queue: &mut RenderQueue, buffer: &mut [f32], endpoint: &mut std::collections::VecDeque<f32>, w: &World, capacity: u32, now: f64,
            voice: &mut rtrb::Producer<f32>, unheard: &mut rtrb::Producer<f32>, block: &mut [f32], sent: &mut u64, packets: &mut u64, next_packet: &mut f64, last_packet: &mut f64,
            arrival: &mut dyn FnMut(u64) -> f64, busy_until: &mut f64) {
        while *next_packet <= now {
            for x in block.iter_mut() { *x = (((*sent % WRAP) as f64 + 0.5) * STEP) as f32; *sent += 1; }
            s.set_test_clock(*next_packet);
            s.in_latency_us.store((w.input as f64 / w.in_rate as f64 * 1e6) as u64, Relaxed);
            s.capture(block, 1, unheard, voice);
            *packets += 1;
            *last_packet = *next_packet;
            *next_packet = arrival(*packets).max(*next_packet);
        }
        let (n, queued) = queue.request(w.out_rate, w.output as u32, capacity, (!w.exclusive).then_some(endpoint.len() as u32));
        s.set_test_clock(now);
        s.out_latency_us.store(queued as u64 * 1_000_000 / w.out_rate as u64, Relaxed);
        let out = &mut buffer[..n as usize * 2];
        s.render(out, 2, monitor);
        endpoint.extend(out.iter().step_by(2));
        *busy_until = now + 0.15e-3;
    }

    pub fn line(name: &str, o: &Outcome) {
        eprintln!("{name:<44} mean={:6.2} p99={:6.2} max={:6.2} voice gaps={:<4} lost={:7.1} ms music gaps={:<3} reported={:6.2}", o.mean, o.p99, o.max, o.voice_gaps, o.voice_lost_ms, o.music_gaps, o.reported);
    }

    /// Mean and worst over phases or seeds.
    pub fn merge(all: &[Outcome]) -> Outcome {
        let n = all.len() as f64;
        Outcome {
            mean: all.iter().map(|o| o.mean).sum::<f64>() / n,
            p99: all.iter().map(|o| o.p99).fold(0., f64::max),
            max: all.iter().map(|o| o.max).fold(0., f64::max),
            voice_gaps: all.iter().map(|o| o.voice_gaps).sum(),
            voice_lost_ms: all.iter().map(|o| o.voice_lost_ms).sum(),
            music_gaps: all.iter().map(|o| o.music_gaps).sum(),
            track: Vec::new(),
            reported: all.iter().map(|o| o.reported).sum::<f64>() / n,
            counted: all.iter().map(|o| o.counted).sum(),
        }
    }

    pub fn phases(run: fn(&World) -> Outcome, w: World, n: usize) -> Vec<Outcome> {
        (0..n).map(|i| run(&World { phase: (i as f64 + 0.5) / n as f64, seed: w.seed.wrapping_add(i as u64 * 7919), ..w })).collect()
    }

    /// Before: 28.6 ms on average, 33 at worst, and at one phase in twenty a
    /// gap every second.
    #[test]
    fn on_its_own_stream_the_voice_is_a_period_earlier_and_never_breaks_the_music() {
        for (n, mean, most) in [(480, 19.5, 24.), (144, 8.5, 10.5)] {
            let o = merge(&phases(run_apart, World { secs: 14., ..World::new(n, n) }, 8));
            assert_eq!((o.voice_gaps, o.music_gaps), (0, 0), "{n}");
            assert!(o.mean < mean && o.max < most, "{n}: {:.1} {:.1}", o.mean, o.max);
            // What the screen says is what happens.
            assert!((o.reported - o.mean).abs() < 0.5, "{n}: {:.1} told, {:.1} true", o.reported, o.mean);
        }
    }

    /// Before: 23 gaps in 20 seconds.
    #[test]
    fn packets_that_land_on_the_wake_up_do_not_break_the_voice_for_ever() {
        for ppm in [0., -50.] {
            let w = World { phase: 0.975, ppm, secs: 60., ..World::new(480, 480) };
            for (run, most) in [(run as fn(&World) -> Outcome, 4), (run_apart, 0)] {
                let o = run(&w);
                assert!(o.voice_gaps <= most && o.music_gaps == 0, "{} gaps", o.voice_gaps);
            }
        }
    }

    #[test]
    fn after_a_pause_of_the_microphone_the_voice_returns_at_once_and_as_short_as_before() {
        let o = run_apart(&World { mic_stall: Some((15., 0.06)), secs: 24., ..World::new(480, 480) });
        assert_eq!((o.voice_gaps, o.counted), (1, 1));
        assert!(o.voice_lost_ms < 70., "{:.0} ms lost", o.voice_lost_ms);
        assert!((o.track[22] - o.track[13]).abs() < 1.5, "{:.1} then {:.1}", o.track[13], o.track[22]);
    }

    #[test]
    #[ignore = "simulation of two device clocks, about a minute; prints the delay table"]
    fn delay_table() { table(run); }

    /// Before: a gap each time the microphone's packets slipped past the
    /// output's event, which is every few seconds here and at a usual drift
    /// (100 ppm) every half minute.
    #[test]
    fn exclusive_devices_with_different_clocks_do_not_break_the_voice() {
        for (n, ppm, secs, mean) in [(144, -200., 60., 11.), (480, -100., 150., 29.)] {
            let o = merge(&phases(run, World { exclusive: true, ppm, secs, ..World::new(n, n) }, 5));
            line(&format!("exclusive {n}/{n}, {ppm} ppm"), &o);
            assert!(o.voice_gaps <= 2 && o.music_gaps == 0 && o.mean < mean, "{n}: {} gaps, {:.1} ms", o.voice_gaps, o.mean);
            assert!((o.reported - o.mean).abs() < 0.5);
        }
    }

    /// Microphone and headphones both exclusive, one stream each.
    #[test]
    #[ignore = "simulation of exclusive devices; prints the delay table"]
    fn delay_table_exclusive() {
        for n in [144, 480] {
            let base = World { exclusive: true, secs: 60., ..World::new(n, n) };
            for (name, w) in [
                ("one clock", base), ("one clock, late wake-ups", World { late: 0.0003, ..base }),
                ("+100 ppm", World { ppm: 100., secs: 240., ..base }), ("-100 ppm", World { ppm: -100., secs: 240., ..base }),
            ] {
                let all = phases(run, w, 20);
                line(&format!("exclusive {n}/{n}, {name}"), &merge(&all));
                let each: Vec<String> = all.iter().map(|o| format!("{:.1}{}", o.mean, if o.voice_gaps > 0 { format!("({})", o.voice_gaps) } else { String::new() })).collect();
                eprintln!("    by phase 0..1: {}", each.join(" "));
            }
        }
    }

    #[test]
    #[ignore = "the same table with the voice on its own stream"]
    fn delay_table_apart() { table(run_apart); }

    fn table(run: fn(&World) -> Outcome) {
        let seed: u64 = std::env::var("MONITOR_BENCH_SEED").ok().and_then(|v| v.parse().ok()).unwrap_or(1) * 0x2545f4914f6cdd1d;
        let base = |i, o| World { seed, ..World::new(i, o) };
        for (name, w) in [
            ("10 ms / 10 ms, one clock", base(480, 480)),
            ("10 ms / 10 ms, one clock, late wake-ups", World { late: 0.001, ..base(480, 480) }),
            ("3 ms / 3 ms, one clock", base(144, 144)),
            ("2.7 ms / 2.7 ms, one clock, late wake-ups", World { late: 0.0003, ..base(128, 128) }),
            ("10 ms mic / 2.7 ms out", base(480, 128)),
            ("2.7 ms mic / 10 ms out", base(128, 480)),
            ("44.1 kHz 10 ms mic / 48 kHz 10 ms", World { in_rate: 44_100, ..base(441, 480) }),
        ] {
            let all = phases(run, w, 20);
            line(name, &merge(&all));
            if name.ends_with("10 ms, one clock") {
                let each: Vec<String> = all.iter().map(|o| format!("{:.1}{}", o.mean, if o.voice_gaps > 0 { format!("({})", o.voice_gaps) } else { String::new() })).collect();
                eprintln!("    by phase 0..1: {}", each.join(" "));
            }
        }
        for ppm in [50., -50., 200., -200.] {
            let w = World { ppm, secs: 420., ..base(480, 480) };
            line(&format!("10 ms / 10 ms, two clocks {ppm:+} ppm, 7 min"), &run(&w));
        }
        line("3 ms / 3 ms, two clocks +100 ppm, 2 min", &run(&World { ppm: 100., secs: 120., ..base(144, 144) }));
        for (name, w) in [
            ("microphone stands still 60 ms at 15 s", World { mic_stall: Some((15., 0.06)), secs: 40., ..base(480, 480) }),
            ("output stands still 120 ms at 15 s", World { out_stall: Some((15., 0.12)), secs: 60., ..base(480, 480) }),
        ] {
            let o = run(&w);
            line(name, &o);
            eprintln!("    gaps the app would show: {}", o.counted);
            eprintln!("    delay each second: {}", o.track.iter().map(|v| format!("{v:.1}")).collect::<Vec<_>>().join(" "));
        }
    }
}

/// How faithfully the voice survives the trip between two sample rates.
#[cfg(windows)]
pub(super) mod fidelity {
    use crate::deck::MonitorOut;
    use rtrb::RingBuffer;
    use std::f64::consts::TAU;
    use std::sync::atomic::AtomicU64;

    /// A tone of `hz` through the ring at `ratio` microphone samples per
    /// output sample times (1 + ppm): its level and everything that is not
    /// the tone, both in dB against the tone that went in.
    pub fn tone(in_rate: u32, out_rate: u32, hz: f64, ppm: f64) -> (f64, f64) {
        let step = in_rate as f64 / out_rate as f64 * (1. + ppm * 1e-6);
        let n = out_rate as usize;
        let (mut tx, rx) = RingBuffer::<f32>::new((n as f64 * step) as usize + 4096);
        for i in 0..(n as f64 * step) as usize + 4000 { let _ = tx.push((0.5 * (TAU * hz * i as f64 / in_rate as f64).sin()) as f32); }
        let mut m = MonitorOut::new(out_rate);
        m.listen_for_test(rx, in_rate, out_rate);
        let gaps = AtomicU64::new(0);
        let y: Vec<f64> = (0..n).map(|_| m.pull(step, &gaps) as f64).skip(2000).collect();
        assert_eq!(gaps.into_inner(), 0);
        // Fit a sine of the expected frequency; the rest is distortion.
        let w = TAU * hz * step / in_rate as f64;
        let (mut cc, mut ss, mut cs, mut yc, mut ys) = (0., 0., 0., 0., 0.);
        for (i, v) in y.iter().enumerate() {
            let (s, c) = (w * i as f64).sin_cos();
            cc += c * c; ss += s * s; cs += c * s; yc += v * c; ys += v * s;
        }
        let det = cc * ss - cs * cs;
        let (a, b) = ((yc * ss - ys * cs) / det, (ys * cc - yc * cs) / det);
        let rest = y.iter().enumerate().map(|(i, v)| { let (s, c) = (w * i as f64).sin_cos(); (v - a * c - b * s).powi(2) }).sum::<f64>() / y.len() as f64;
        (20. * ((a * a + b * b).sqrt() / 0.5).log10(), 10. * (rest.max(1e-30) / 0.125).log10())
    }

    /// Energy of a tone above the output's range that comes back as something else, dB.
    pub fn alias(in_rate: u32, out_rate: u32, hz: f64) -> f64 {
        let step = in_rate as f64 / out_rate as f64;
        let n = out_rate as usize;
        let (mut tx, rx) = RingBuffer::<f32>::new((n as f64 * step) as usize + 4096);
        for i in 0..(n as f64 * step) as usize + 4000 { let _ = tx.push((0.5 * (TAU * hz * i as f64 / in_rate as f64).sin()) as f32); }
        let mut m = MonitorOut::new(out_rate);
        m.listen_for_test(rx, in_rate, out_rate);
        let gaps = AtomicU64::new(0);
        let y: Vec<f64> = (0..n).map(|_| m.pull(step, &gaps) as f64).skip(2000).collect();
        10. * ((y.iter().map(|v| v * v).sum::<f64>() / y.len() as f64).max(1e-30) / 0.125).log10()
    }

    #[test]
    #[ignore = "prints frequency response and distortion of the voice path"]
    fn response_table() {
        for (i, o, ppm) in [(48_000, 48_000, 100.), (44_100, 48_000, 30.), (48_000, 44_100, 30.), (48_000, 96_000, 30.), (96_000, 48_000, 30.)] {
            let row: Vec<String> = [200., 1_000., 3_000., 5_000., 8_000., 10_000., 12_000., 15_000., 18_000.].iter()
                .map(|&hz| { let (level, rest) = tone(i, o, hz, ppm); format!("{}k {level:+.2}/{rest:.0}", hz / 1e3) }).collect();
            eprintln!("{i} -> {o} {ppm:+} ppm, level dB / residue dB: {}", row.join("  "));
        }
        eprintln!("alias 96000 -> 48000: 30k {:.0} dB, 40k {:.0} dB; 48000 -> 44100: 23.5k {:.0} dB", alias(96_000, 48_000, 30_000.), alias(96_000, 48_000, 40_000.), alias(48_000, 44_100, 23_500.));
    }
}
