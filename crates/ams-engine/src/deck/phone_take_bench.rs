//! Where a phone's take lands on the song: two devices in virtual time around
//! the real callbacks, with everything that goes wrong on a phone. Every
//! sample of the microphone says when it was sung, every frame of the song
//! which one it is, so the two can be laid side by side. No audio device.
use super::phone_bench::CALLS;
use super::monitor_bench::clocks::{Dice, Meter, Outcome, STEP, WRAP};
use super::*;

const RATE: u32 = 48_000;
const HZ: f64 = RATE as f64;

#[derive(Clone)]
pub(super) struct Phone {
    pub input: usize,
    pub output: usize,
    /// What converters and drivers take beyond the buffers, ms.
    pub behind: [f64; 2],
    /// The microphone's clock against the output's.
    pub ppm: f64,
    /// Frames the microphone's stream holds before it loses some.
    pub holds: usize,
    /// The delay the system tells is off by up to this much, ms; or it tells none.
    pub noise: f64,
    pub tells: bool,
    /// For so long it is off by so many ms besides.
    pub errs: Option<(f64, f64, f64)>,
    /// Lateness of a call in ms, on average.
    pub jitter: f64,
    /// The song begins with the microphone just opened, from `take` on.
    pub take: f64,
    pub secs: f64,
    /// From, to (seconds): the singer holds; the callback stands still; the
    /// microphone's packets are gone.
    pub held: Vec<(f64, f64)>,
    pub stalls: Vec<(f64, f64)>,
    pub deaf: Vec<(f64, f64)>,
    /// From here on the output asks for so many frames at once.
    pub turns: Option<(f64, usize)>,
    /// The microphone calls by itself, each packet as late as it likes (a
    /// phone that refuses to be read).
    pub apart: bool,
    pub seed: u64,
}

impl Default for Phone {
    fn default() -> Self {
        Phone { input: 192, output: 192, behind: [3.0, 6.0], ppm: 0.0, holds: 8192, noise: 0.3, tells: true, errs: None, jitter: 0.15, take: 0.5, secs: 20.0,
            held: vec![], stalls: vec![], deaf: vec![], turns: None, apart: false, seed: 0x9e37_79b9 }
    }
}

/// How far (ms) the take lies behind where the singer was in the song, for
/// each tenth of a second of the take: song second, middle error.
pub(super) struct Placed { pub each: Vec<(f64, f64)>, pub kept: f64, pub played: f64, pub interrupted: bool, pub dropouts: u32, pub allocated: u32 }

impl Placed {
    pub fn worst(&self) -> f64 { self.each.iter().map(|e| e.1).fold(0.0, |a, b| if b.abs() > f64::abs(a) { b } else { a }) }
    pub fn last(&self) -> f64 { let n = self.each.len(); middle(self.each[n.saturating_sub(10)..].iter().map(|e| e.1).collect()) }
    pub fn middle(&self) -> f64 { middle(self.each.iter().map(|e| e.1).collect()) }
    /// Seconds of the song sung more than `ms` out of place, or not kept at all.
    pub fn lost(&self, ms: f64) -> f64 { self.played - self.each.iter().filter(|e| e.1.abs() <= ms).count() as f64 * 0.1 }
}
fn middle(mut v: Vec<f64>) -> f64 { if v.is_empty() { return f64::NAN; } v.sort_by(f64::total_cmp); v[v.len() / 2] }

pub(super) fn deck(shared: Arc<Shared>) -> Deck {
    Deck { shared, input: None, _output: Output::PreviewOwner(channel().0), output_device: String::new(), fallback: None, notified: AtomicBool::new(false), #[cfg(windows)] check: None, #[cfg(windows)] checked: CheckState::Idle }
}

pub(super) fn sing(p: &Phone) -> Placed { run(p, false).0 }

/// The same with ear monitoring (`tune` or not) and without the song: from
/// mouth to ear, and what the deck says it is.
pub(super) fn listen(p: &Phone) -> (Outcome, Vec<f64>) { let (_, o, told) = run(p, true); (o, told) }

fn run(p: &Phone, monitor: bool) -> (Placed, Outcome, Vec<f64>) {
    let frames = (p.secs * HZ) as usize;
    let mut meter = Meter::new(0.0, HZ * (1.0 + p.ppm * 1e-6), RATE);
    meter.settled = 1.0;
    let mut told = Vec::new();
    let mut allocated = 0;
    let song = Samples::Stem(Arc::new((0..frames).flat_map(|i| [if monitor { 0.0 } else { (i + 1) as f32 }; 2]).collect()));
    let shared = Arc::new(Shared::from_tracks(vec![(song, 1.0)], RATE));
    let deck = deck(shared.clone());
    deck.hand_held();
    shared.in_step.store(!p.apart, Relaxed);
    let mut packet = 0.0f64;
    let (ring, mut taken) = RingBuffer::<f32>::new(RATE as usize * 4);
    let (voice, feed) = RingBuffer::<f32>::new(RATE as usize / 2);
    shared.offer_ring(Some((feed, RATE)));
    shared.monitor_on.store(monitor, Relaxed);
    shared.monitor_preset.store(0, Relaxed);
    let (preview, _) = RingBuffer::<f32>::new(16);
    let mut microphone = Microphone::new(shared.clone(), ring, voice, preview, Wake::default(), RATE);
    let mut seat = Seat::new(shared.clone());
    let mut dice = Dice(p.seed);
    let mic_hz = HZ * (1.0 + p.ppm * 1e-6);
    let inside = |spans: &[(f64, f64)], t: f64| spans.iter().find(|s| t >= s.0 && t < s.1).copied();

    // Frames given to the output, what each was, and the size of its buffer.
    let (mut written, mut heard, mut bursts, mut dropouts) = (p.output * 4, vec![0.0f32; p.output * 4], 4usize, 0u32);
    let (mut since_out, mut since_in, mut told_in) = (4800usize, 4800usize, -1i64);
    let mut read = (p.take * mic_hz) as usize;
    let mut take: Vec<f32> = Vec::new();
    let (mut t, mut began, mut out) = (0.0f64, false, vec![0.0f32; 4096]);
    loop {
        let output = p.turns.filter(|(at, _)| t >= *at).map_or(p.output, |(_, n)| n);
        // Room for a burst; a late or a standing thread comes later.
        let room = (written + output) as f64 / HZ - (bursts * p.output.max(output)) as f64 / HZ;
        t = room.max(t + 5e-5) - p.jitter * 1e-3 * (1.0 - dice.next()).ln();
        if let Some(s) = inside(&p.stalls, t) { t = s.1; }
        if t > p.take + p.secs + p.held.iter().map(|h| h.1 - h.0).sum::<f64>() + 1.0 { break; }
        let open = t >= p.take;
        if open && !began {
            // As `Song::start_take`, right after the microphone was opened.
            began = true;
            deck.seek(0.0);
            shared.last_render_us.store(shared.now_us(), Relaxed);
            shared.take_delay_us.store(0, Relaxed);
            shared.take_generation.fetch_add(1, Relaxed);
            shared.recording.store(true, SeqCst);
            deck.play();
        }
        if began && !shared.ended.load(Relaxed) {
            let holds = inside(&p.held, t).is_some();
            if holds == deck.is_playing() { if holds { deck.pause() } else { deck.play() } }
        }
        shared.set_test_clock(t);
        // The device has run on; what it did not find was silence.
        let gone = (t * HZ) as usize;
        if gone > written {
            heard.resize(gone, 0.0);
            written = gone;
            dropouts += 1;
        }
        let noise = |dice: &mut Dice| (dice.next() - 0.5) * 2.0 * p.noise;
        since_out += output;
        if since_out >= 4800 {
            since_out = 0;
            let wrong = p.errs.filter(|e| t >= e.0 && t < e.1).map_or(0.0, |e| e.2);
            let ahead = (written as f64 / HZ - t) * 1e3 + p.behind[1] + noise(&mut dice) + wrong;
            if p.tells { shared.out_latency_us.store((ahead.max(0.0) * 1e3) as u64, Relaxed); }
            bursts = if open { 2 + dropouts.min(6) as usize } else { 4 };
        }
        if open && p.apart {
            loop {
                // Up to now, one packet after the other.
                let due = (read + p.input) as f64 / mic_hz + p.behind[0] * 1e-3 + packet;
                if due > t { break; }
                let at = read;
                read += p.input;
                packet = -(p.jitter + 1.5) * 1e-3 * (1.0 - dice.next()).ln();
                if inside(&p.deaf, due).is_some() { continue; }
                shared.set_test_clock(due);
                let mut block: Vec<f32> = (at..read).map(|m| m as f32).collect();
                if p.tells { shared.in_latency_us.store((((due - at as f64 / mic_hz) * 1e3 + noise(&mut dice)).max(0.0) * 1e3) as u64, Relaxed); }
                microphone.hear(&mut block, 1);
                shared.set_test_clock(t);
            }
        }
        if open && !p.apart {
            // Whole packets, some time after they were sung.
            let there = (((t - p.behind[0] * 1e-3) * mic_hz).max(0.0) as usize) / p.input * p.input;
            if inside(&p.deaf, t).is_some() { read = there.max(read); }
            if there > read + p.holds { read = there - p.holds; }
            for _ in 0..8 {
                let got = there.saturating_sub(read).min(1024);
                if got == 0 { break; }
                let mut block: Vec<f32> = (read..read + got).map(|m| if monitor { ((m as u64 % WRAP) as f64 * STEP) as f32 } else { m as f32 }).collect();
                read += got;
                since_in += got;
                if since_in >= 4800 {
                    since_in = 0;
                    if p.tells { told_in = (((t - read as f64 / mic_hz) * 1e3 + noise(&mut dice)).max(0.0) * 1e3) as i64; }
                }
                if told_in >= 0 { shared.in_latency_us.store((told_in + got as i64 * 1_000_000 / RATE as i64) as u64, Relaxed); }
                let before = CALLS.get();
                microphone.hear(&mut block, 1);
                allocated += CALLS.get() - before;
                if got < 1024 { break; }
            }
        }
        while let Ok(x) = taken.pop() { take.push(x); }
        // The meter reads the time from the level: leave that alone.
        if monitor { seat.monitor.fx.care(false); }
        let before = CALLS.get();
        seat.render(&mut out[..output * 2], 2);
        allocated += CALLS.get() - before;
        if monitor && open {
            for i in 0..output { meter.hear(out[i * 2], (written + i) as f64 / HZ + p.behind[1] * 1e-3); }
            if t > p.take + 1.0 + told.len() as f64 {
                told.push([&shared.in_latency_us, &shared.out_latency_us].iter().map(|l| l.load(Relaxed) as f64 / 1e3).sum::<f64>() + shared.queue_us.load(Relaxed) as f64 / 1e3);
            }
        }
        heard.extend(out[..output * 2].iter().step_by(2));
        written += output;
    }
    let (start, delay) = (shared.take_start_frame.load(Relaxed) as f64, deck.latency_secs());
    let mut each = Vec::new();
    for (n, tenth) in take.chunks(4800).enumerate() {
        let errors: Vec<f64> = tenth.iter().enumerate().filter_map(|(i, m)| {
            // Not a whole number: faded, at a seam.
            if *m < 1.0 || m.fract() != 0.0 { return None; }
            let at = ((*m as f64 / mic_hz - p.behind[1] * 1e-3) * HZ).round();
            let frame = *heard.get(at.max(0.0) as usize)? as f64;
            (frame > 0.0).then(|| ((start + (n * 4800 + i) as f64 - delay * HZ) - (frame - 1.0)) / 48.0)
        }).collect();
        if errors.len() > 2400 { each.push(((start / HZ) + n as f64 * 0.1, middle(errors))); }
    }
    let mut outcome = meter.finish(0.0);
    outcome.counted = shared.monitor_gaps.load(Relaxed);
    (Placed { each, kept: take.len() as f64 / HZ, played: heard.iter().filter(|x| **x > 0.0).count() as f64 / HZ, interrupted: shared.capture_until_us.load(SeqCst) == 0, dropouts, allocated }, outcome, told)
}

fn cases() -> Vec<(&'static str, Phone)> {
    let p = Phone::default();
    let stall = |ms: f64| vec![(8.0, 8.0 + ms / 1e3)];
    vec![
        ("nothing goes wrong, 2 ms bursts", Phone { input: 96, output: 96, ..p.clone() }),
        ("nothing goes wrong, 4 ms bursts", p.clone()),
        ("nothing goes wrong, 10 ms bursts", Phone { input: 480, output: 480, ..p.clone() }),
        ("nothing goes wrong, 20 ms bursts", Phone { input: 960, output: 960, ..p.clone() }),
        ("held for 1.5 s", Phone { held: vec![(8.0, 9.5)], ..p.clone() }),
        ("held for 5 s", Phone { held: vec![(8.0, 13.0)], ..p.clone() }),
        ("held three times", Phone { held: vec![(4.0, 5.0), (8.0, 8.6), (12.0, 16.0)], ..p.clone() }),
        ("held twice within 50 ms", Phone { held: vec![(8.0, 8.02), (8.05, 9.0)], ..p.clone() }),
        ("stall of 60 ms", Phone { stalls: stall(60.0), ..p.clone() }),
        ("stall of 200 ms", Phone { stalls: stall(200.0), ..p.clone() }),
        ("stall of 200 ms, microphone keeps 40", Phone { stalls: stall(200.0), holds: 1920, ..p.clone() }),
        ("stall of 3 s, microphone keeps 170", Phone { stalls: stall(3000.0), ..p.clone() }),
        ("20 stalls of 25 ms", Phone { stalls: (0..20).map(|i| (3.0 + i as f64 * 0.7, 3.025 + i as f64 * 0.7)).collect(), ..p.clone() }),
        ("microphone gone for 1 s", Phone { deaf: vec![(8.0, 9.0)], ..p.clone() }),
        ("USB microphone, +150 ppm, 4 min", Phone { ppm: 150.0, secs: 240.0, ..p.clone() }),
        ("USB microphone, -150 ppm, 4 min", Phone { ppm: -150.0, secs: 240.0, ..p.clone() }),
        ("bursts grow from 4 to 10 ms", Phone { turns: Some((8.0, 480)), ..p.clone() }),
        ("bursts shrink from 10 to 4 ms", Phone { input: 480, output: 480, turns: Some((8.0, 192)), ..p.clone() }),
        ("delay told badly (3 ms)", Phone { noise: 3.0, ..p.clone() }),
        ("delay told badly, stall of 200 ms", Phone { noise: 3.0, stalls: stall(200.0), ..p.clone() }),
        ("delay told 40 ms wrong for 3 s", Phone { errs: Some((8.0, 11.0, 40.0)), ..p.clone() }),
        ("delay told 40 ms wrong for 2 s at first", Phone { errs: Some((0.0, 2.5, 40.0)), ..p.clone() }),
        ("the same, stall of 200 ms", Phone { errs: Some((0.0, 2.5, 40.0)), stalls: stall(200.0), ..p.clone() }),
        ("no delay told", Phone { tells: false, ..p.clone() }),
        ("no delay told, stall of 200 ms", Phone { tells: false, stalls: stall(200.0), ..p.clone() }),
        ("busy phone", Phone { jitter: 1.5, ..p.clone() }),
        ("microphone apart, 4 ms bursts", Phone { apart: true, ..p.clone() }),
        ("microphone apart, 10 and 20 ms bursts", Phone { apart: true, input: 480, output: 960, ..p.clone() }),
        ("microphone apart, 20 ms bursts, busy", Phone { apart: true, input: 960, output: 960, jitter: 3.0, ..p.clone() }),
        ("microphone apart, held for 1.5 s", Phone { apart: true, held: vec![(8.0, 9.5)], ..p.clone() }),
        ("microphone apart, stall of 200 ms", Phone { apart: true, stalls: stall(200.0), ..p }),
    ]
}

/// `cargo test --release -p ams-engine --lib phone_take_bench -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn where_takes_land() {
    println!("{:<40} {:>8} {:>8} {:>8} {:>12} {:>14} {:>9}", "ms the take lies late", "middle", "at end", "worst", "s over 20 ms", "kept/played s", "dropouts");
    for (name, p) in cases() {
        let r = sing(&p);
        println!("{name:<40} {:>8.1} {:>8.1} {:>8.1} {:>12.1} {:>6.1}/{:<6.1} {:>9}{}", r.middle(), r.last(), r.worst(), r.lost(20.0), r.kept, r.played, r.dropouts, if r.interrupted { "  INTERRUPTED" } else { "" });
    }
}

/// Whatever happens to the sound, a take lies where it was sung and nothing
/// that was sung to the song is missing, without memory asked for on the way.
#[test]
fn a_take_lies_where_it_was_sung_whatever_happens() {
    for (name, p) in cases().into_iter().filter(|(_, p)| p.tells) {
        let r = sing(&p);
        assert!(r.last().abs() < 20.0 && r.middle().abs() < 20.0, "{name}: {:.1} ms late at the end, {:.1} in the middle", r.last(), r.middle());
        // What the microphone never delivered nobody can keep.
        let gone: f64 = p.deaf.iter().map(|d| d.1 - d.0).sum();
        assert!(r.lost(25.0) < 0.5 + gone, "{name}: {:.1} s are more than 25 ms off", r.lost(25.0));
        assert!((r.kept - r.played).abs() < 0.3 && !r.interrupted, "{name}: {:.1} s kept of {:.1} heard", r.kept, r.played);
        assert_eq!(r.allocated, 0, "{name}");
    }
}

/// `--ignored --nocapture what_the_singer_hears`
#[test]
#[ignore = "a measurement"]
fn what_the_singer_hears_of_it() {
    println!("{:<40} {:>9} {:>9} {:>9} {:>9} {:>6} {:>8}", "mouth to ear, ms", "before", "after 1 s", "at end", "told", "gaps", "lost ms");
    for (name, p) in cases().into_iter().filter(|c| c.1.secs < 100.0 && !c.1.apart) {
        let (o, told) = listen(&p);
        let at = |i: usize| o.track.get(i.min(o.track.len().saturating_sub(1))).copied().unwrap_or(f64::NAN);
        println!("{name:<40} {:>9.1} {:>9.1} {:>9.1} {:>9.1} {:>6} {:>8.0}", at(5), at(9), at(o.track.len().saturating_sub(2)), told.last().unwrap(), o.voice_gaps, o.voice_lost_ms);
    }
}
