//! A pretend audio engine, microphone and music stream on real threads, with
//! real timers and priorities, around the real loop of the voice's stream.
//! No sound device is touched.
use super::voice::{speak, Bell, Gate, Line, Sizes, Voice};
use super::*;
use crate::deck::monitor_bench::clocks::{line, Meter, Outcome, STEP, WRAP};
use crate::deck::{MonitorOut, Shared};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release, SeqCst}};
use windows::core::PCWSTR;
use windows::Win32::System::Threading::{CreateWaitableTimerExW, SetEvent, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};

pub(super) const RATE: u32 = 48_000;

pub(super) fn now() -> u64 {
    static HZ: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    qpc_ticks(*HZ.get_or_init(|| { let mut f = 0; unsafe { QueryPerformanceFrequency(&mut f).unwrap() }; f })).unwrap()
}

/// Sleeps until moments of the performance counter.
struct Alarm(Event);
impl Alarm {
    fn new() -> Self { Alarm(Event(unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.unwrap())) }
    fn until(&self, at: u64) {
        let wait = -(at.saturating_sub(now()) as i64);
        if wait < 0 { unsafe { SetWaitableTimer(self.0.0, &wait, 0, None, None, false).unwrap(); WaitForSingleObject(self.0.0, 1000); } }
    }
}

/// One stream's buffer between its thread and the engine.
struct Queue { event: Event, frames: AtomicU32, broken: AtomicBool }
unsafe impl Send for Queue {}
unsafe impl Sync for Queue {}
impl Queue {
    fn new() -> Arc<Self> { Arc::new(Queue { event: Event(unsafe { CreateEventW(None, false, false, None) }.unwrap()), frames: AtomicU32::new(0), broken: AtomicBool::new(false) }) }
}

/// The pretend stream as the voice's loop sees it: mono in the ring.
struct Pipe { queue: Arc<Queue>, ring: Producer<f32> }
impl Line for Pipe {
    fn pass(&mut self) -> Fallible<bool> { Ok(unsafe { WaitForSingleObject(self.queue.event.0, 20) } == WAIT_OBJECT_0) }
    fn padding(&mut self) -> Fallible<u32> {
        if self.queue.broken.load(Acquire) { return Err("unplugged".into()); }
        Ok(self.queue.frames.load(Acquire))
    }
    fn write(&mut self, samples: &[f32]) -> Fallible<()> {
        for x in samples.chunks_exact(2) { self.ring.push(x[0]).map_err(|_| "full")?; }
        self.queue.frames.fetch_add(samples.len() as u32 / 2, Release);
        Ok(())
    }
    fn held_us(&mut self, _pass: u64) -> u64 { 0 }
}

pub(super) struct Rig {
    pub(super) shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    engine: thread::JoinHandle<Outcome>,
    others: Vec<thread::JoinHandle<()>>,
    queue: Arc<Queue>,
    pipe: Option<Pipe>,
    frames: u32,
    /// Samples of the voice heard so far that were not silent.
    pub(super) heard: Arc<AtomicU64>,
}

/// What the pretend microphone hears: zeros, samples that count themselves,
/// or a sung 220 Hz whose pitch the deck's own worker follows.
pub(super) enum Sound { Nothing, Count, Voice(Producer<f32>, crate::deck::Wake) }

/// A packet every so often from `first` on.
pub(super) fn microphone(s: Arc<Shared>, stop: Arc<AtomicBool>, mut voice: Producer<f32>, packet: usize, first: u64, sound: Sound) -> thread::JoinHandle<()> {
    let every = ticks(packet as u32, RATE) as u64;
    thread::spawn(move || {
        let (_pro, alarm) = (hurry(), Alarm::new());
        let (mut unheard, wake, count) = match sound {
            Sound::Voice(ring, wake) => (ring, Some(wake), false),
            Sound::Count => (RingBuffer::<f32>::new(16).0, None, true),
            Sound::Nothing => (RingBuffer::<f32>::new(16).0, None, false),
        };
        let (mut block, mut sent) = (vec![0f32; packet], 0u64);
        for n in 0.. {
            if stop.load(Acquire) { break; }
            alarm.until(first + n * every);
            for x in &mut block {
                if count { *x = (((sent % WRAP) as f64 + 0.5) * STEP) as f32; }
                if wake.is_some() { *x = (0.3 * (std::f64::consts::TAU * 220. * sent as f64 / RATE as f64).sin()) as f32; }
                sent += 1;
            }
            s.in_latency_us.store(every / 10, Relaxed);
            s.capture(&block, 1, &mut unheard, &mut voice);
            if let Some(wake) = &wake { wake.notify(); }
        }
    })
}

/// A deck with ear monitoring on, and the other end of its ring.
pub(super) fn listening() -> (Arc<Shared>, Producer<f32>) {
    let shared = Arc::new(Shared::new(vec![], RATE));
    let (voice, ring) = RingBuffer::<f32>::new(RATE as usize / 2);
    *shared.monitor_feed.lock().unwrap() = Some((ring, RATE));
    shared.monitor_generation.fetch_add(1, SeqCst);
    shared.monitor_on.store(true, SeqCst);
    shared.monitor_preset.store(0, SeqCst);
    let _ = shared.bell.set(Bell::new().unwrap());
    (shared, voice)
}

impl Rig {
    /// Everything runs, the voice is in the music's stream. `phase`: where in
    /// the engine's period packets arrive.
    pub(super) fn start(frames: u32, packet: usize, phase: f64, secs: f64) -> Self {
        let (shared, voice) = listening();
        let stop = Arc::new(AtomicBool::new(false));
        let (music, apart) = (Queue::new(), Queue::new());
        let (mut to_music, from_music) = RingBuffer::<f32>::new(1 << 14);
        let (to_voice, from_voice) = RingBuffer::<f32>::new(1 << 14);
        let period = ticks(frames, RATE) as u64;
        let zero = now() + 500_000;
        let capacity = (RATE * 22 / 1000).max(frames * 3);
        let prime = RenderQueue::default().request(RATE, frames, capacity, Some(0)).0;
        for _ in 0..prime { let _ = to_music.push(0.); }
        music.frames.store(prime, SeqCst);
        let heard = Arc::new(AtomicU64::new(0));
        let packet_ticks = ticks(packet as u32, RATE) as u64;
        let first = zero + (phase * period as f64) as u64;
        let mic = microphone(shared.clone(), stop.clone(), voice, packet, first, Sound::Count);
        let player = { let (s, stop, q) = (shared.clone(), stop.clone(), music.clone()); thread::spawn(move || {
            let (_pro, mut queue, mut monitor) = (hurry(), RenderQueue::default(), MonitorOut::new(RATE));
            let mut work = vec![0f32; capacity as usize * 2];
            while !stop.load(Acquire) {
                if unsafe { WaitForSingleObject(q.event.0, 20) } != WAIT_OBJECT_0 { continue; }
                let (n, queued) = queue.request(RATE, frames, capacity, Some(q.frames.load(Acquire)));
                s.out_latency_us.store(queued as u64 * 1_000_000 / RATE as u64, Relaxed);
                s.render(&mut work[..n as usize * 2], 2, &mut monitor);
                for x in work[..n as usize * 2].chunks_exact(2) { let _ = to_music.push(x[0]); }
                q.frames.fetch_add(n, Release);
            }
        }) };
        let engine = { let (stop, music, apart, heard) = (stop.clone(), music, apart.clone(), heard.clone());
            let origin = (first as f64 - zero as f64 - packet_ticks as f64) / 1e7;
            { let mut meter = Meter::new(origin, RATE as f64, RATE); meter.settled = 1.5; thread::spawn(move || run_engine(frames, period, zero, secs, &stop, [(music, from_music), (apart, from_voice)], meter, &heard)) } };
        Rig { shared, stop, engine, others: vec![mic, player], queue: apart.clone(), pipe: Some(Pipe { queue: apart, ring: to_voice }), frames, heard }
    }

    /// The voice's stream is opened (once).
    pub(super) fn open(&mut self) -> Voice {
        let (mut pipe, shared) = (self.pipe.take().unwrap(), self.shared.clone());
        let size = Sizes { rate: RATE, frames: self.frames, capacity: (RATE * 22 / 1000).max(self.frames * 3), channels: 2 };
        for _ in 0..self.frames { let _ = pipe.ring.push(0.); }
        self.queue.frames.store(self.frames, SeqCst);
        Voice::spawn(move |gate| { let _pro = hurry(); speak(&mut pipe, &shared, size, gate) }).unwrap()
    }

    /// The voice's stream loses its device.
    pub(super) fn unplug(&self) { self.queue.broken.store(true, SeqCst); }

    pub(super) fn finish(self) -> Outcome {
        self.stop.store(true, SeqCst);
        for t in self.others { t.join().unwrap(); }
        self.engine.join().unwrap()
    }
}

/// Takes a period from both streams at once, wakes their threads, and notes
/// what is heard.
fn run_engine(frames: u32, period: u64, zero: u64, secs: f64, stop: &AtomicBool, mut lines: [(Arc<Queue>, Consumer<f32>); 2], mut meter: Meter, heard: &AtomicU64) -> Outcome {
    let (_pro, alarm) = (hurry(), Alarm::new());
    let mut tape: Vec<f32> = Vec::with_capacity((secs * 1.5 + 2.) as usize * RATE as usize);
    let mut music_gaps = 0;
    for k in 0.. {
        if stop.load(Acquire) { break; }
        alarm.until(zero + k * period);
        let mut block = [0f32; 1024];
        for (i, (queue, ring)) in lines.iter_mut().enumerate() {
            let take = queue.frames.load(Acquire).min(frames);
            if i == 0 && take < frames && k > 20 { music_gaps += 1; }
            for x in block.iter_mut().take(take as usize) { *x += ring.pop().unwrap_or(0.); }
            queue.frames.fetch_sub(take, Release);
            unsafe { let _ = SetEvent(queue.event.0); }
        }
        heard.fetch_add(block.iter().filter(|x| **x != 0.).count() as u64, Release);
        if tape.len() + frames as usize <= tape.capacity() { tape.extend(&block[..frames as usize]); }
    }
    for (i, x) in tape.iter().enumerate() { meter.hear(*x, i as f64 / RATE as f64); }
    let mut outcome = meter.finish(0.);
    outcome.music_gaps = music_gaps;
    outcome
}

/// `MONITOR_BENCH_SECS` seconds (default 40) for each period, old way and new.
#[test]
#[ignore = "real threads for MONITOR_BENCH_SECS seconds against a pretend engine; no sound device"]
fn real_threads() {
    let secs: f64 = std::env::var("MONITOR_BENCH_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(40.);
    for (frames, packet) in [(480u32, 480usize), (144, 144), (128, 480)] {
        for apart in [false, true] {
            let mut all = Vec::new();
            for phase in [0.05, 0.3, 0.55, 0.8, 0.97] {
                let mut rig = Rig::start(frames, packet, phase, secs / 5.);
                // As the deck does: not first in the music's stream.
                if apart { rig.shared.voice_due_us.store(rig.shared.now_us() + 600_000, SeqCst); }
                let voice = apart.then(|| rig.open());
                thread::sleep(Duration::from_secs_f64(secs / 5.));
                let kept = !apart || rig.shared.voice_apart.load(SeqCst);
                let gaps = rig.shared.monitor_gaps.load(SeqCst);
                let o = rig.finish();
                drop(voice);
                eprintln!("    phase {phase:.2}: mean={:.2} p99={:.2} max={:.2} gaps={} lost={:.1} ms music gaps={} shown gaps={gaps}{}", o.mean, o.p99, o.max, o.voice_gaps, o.voice_lost_ms, o.music_gaps, if kept { "" } else { "  GAVE UP" });
                all.push(o);
            }
            line(&format!("{frames}/{packet} frames, {}", if apart { "own stream" } else { "music's stream" }), &crate::deck::monitor_bench::clocks::merge(&all));
        }
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !done() {
        assert!(begun.elapsed() < Duration::from_secs(20), "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The voice sounds again: a third of a second of it from now on.
fn wait_for_voice(rig: &Rig) {
    let from = rig.heard.load(SeqCst);
    wait_for("the voice is not heard", || rig.heard.load(SeqCst) > from + RATE as u64 / 3);
}

#[test]
fn the_voice_moves_to_its_own_stream_and_returns_when_that_loses_its_device() {
    let mut rig = Rig::start(480, 480, 0.4, 5.);
    wait_for_voice(&rig);
    let voice = rig.open();
    wait_for("no move", || rig.shared.voice_apart.load(SeqCst));
    wait_for_voice(&rig);
    rig.unplug();
    wait_for("no return", || !rig.shared.voice_apart.load(SeqCst));
    wait_for_voice(&rig);
    drop(voice);
    rig.finish();
}

#[test]
fn closing_the_voices_stream_returns_the_voice_to_the_musics() {
    let mut rig = Rig::start(480, 480, 0.4, 5.);
    let voice = rig.open();
    wait_for("no move", || rig.shared.voice_apart.load(SeqCst));
    wait_for_voice(&rig);
    drop(voice);
    assert!(!rig.shared.voice_apart.load(SeqCst));
    wait_for_voice(&rig);
    rig.finish();
}

#[test]
fn a_failed_stream_is_tried_again_a_few_times_and_closing_ends_that() {
    let short = [0, 30, 30].map(Duration::from_millis);
    for (failures, runs, ok) in [(0, 1, true), (1, 2, true), (9, 3, false)] {
        let (gate, mut n) = (Gate::default(), 0);
        let end = super::voice::attempts(&gate, short, || {
            n += 1;
            // Each attempt may take the voice, whatever became of the last.
            assert!(gate.speak(), "attempt {n}");
            if n > failures { Ok(()) } else { Err("busy".into()) }
        });
        assert_eq!((n, end.is_ok()), (runs, ok));
    }
    let (gate, mut n) = (Gate::default(), 0);
    super::voice::attempts(&gate, [0, 60, 60].map(Duration::from_secs), || { n += 1; gate.close(); Err("busy".into()) }).unwrap();
    assert_eq!(n, 1);
}

/// A driver that takes its time to open keeps nobody waiting who closes the
/// stream meanwhile, and the voice can then no longer move to it.
#[test]
fn closing_a_stream_that_is_still_being_opened_waits_for_nobody() {
    let (moved, tell) = (Arc::new(AtomicU32::new(9)), Arc::new(AtomicBool::new(false)));
    let (m, t) = (moved.clone(), tell.clone());
    let (shared, _feed) = listening();
    let voice = Voice::spawn(move |gate| {
        let begun = Instant::now();
        while !t.load(Acquire) && begun.elapsed() < Duration::from_secs(2) { thread::sleep(Duration::from_millis(1)); }
        // A stream that runs perfectly well from here on.
        let (ring, _engine) = RingBuffer::<f32>::new(1 << 14);
        let mut pipe = Pipe { queue: Queue::new(), ring };
        let _ = speak(&mut pipe, &shared, Sizes { rate: RATE, frames: 480, capacity: 1056, channels: 2 }, gate);
        m.store(u32::from(shared.voice_apart.load(SeqCst)) + 2 * u32::from(gate.closed()), Release);
        Ok(())
    }).unwrap();
    let begun = Instant::now();
    drop(voice);
    assert!(begun.elapsed() < Duration::from_millis(200), "{:?}", begun.elapsed());
    assert_eq!(moved.load(Acquire), 9);
    tell.store(true, Release);
    super::voice::wait_for_the_last();
    wait_for("the thread does not end", || moved.load(Acquire) != 9);
    assert_eq!(moved.load(Acquire), 2);
}

#[test]
fn the_voice_moves_only_before_the_stream_is_closed_and_is_waited_for_after_that() {
    let gate = Gate::default();
    assert!(gate.speak() && !gate.closed());
    assert!(gate.close() && gate.closed());
    let gate = Gate::default();
    assert!(!gate.close() && !gate.speak());
}

/// The engine never comes for this stream: the voice must not be taken away.
#[test]
fn a_stream_that_never_starts_leaves_the_voice_alone() {
    let mut rig = Rig::start(480, 480, 0.4, 5.);
    rig.queue = Queue::new();
    let mut pipe = rig.pipe.take().unwrap();
    pipe.queue = rig.queue.clone();
    rig.pipe = Some(pipe);
    let voice = rig.open();
    wait_for("the attempt does not end", || {
        assert!(!rig.shared.voice_apart.load(SeqCst), "taken by a stream that does not run");
        voice.ended()
    });
    wait_for_voice(&rig);
    rig.finish();
}

/// Of the blocks handed over with tuning on, how many knew the pitch of the
/// newest packet, waiting for it or not. Nobody listens; the engine is a timer.
#[test]
#[ignore = "real threads and the pitch worker for 2 x 10 seconds; no sound device"]
fn freshness_of_the_pitch() {
    use crate::deck::{voice::{Pace, VoiceOut}, Capture, CaptureWorker, Wake};
    for wait in [false, true] {
        for phase in [0.1, 0.4, 0.7] {
            let (shared, feed) = listening();
            shared.monitor_tune.store(1f32.to_bits(), SeqCst);
            let (ring, kept) = RingBuffer::<f32>::new(RATE as usize);
            let (tx, _rx) = mpsc::channel();
            let mut capture = Capture::new(shared.clone(), kept, RATE, Default::default(), tx).unwrap();
            capture.preview = None;
            let wake = Wake::default();
            let worker = CaptureWorker::start(capture, wake.clone());
            shared.recording.store(true, SeqCst);
            let stop = Arc::new(AtomicBool::new(false));
            let zero = now() + 1_000_000;
            let mic = microphone(shared.clone(), stop.clone(), feed, 480, zero + (phase * 1e5) as u64, Sound::Voice(ring, wake));
            let (alarm, mut out, mut pace) = (Alarm::new(), VoiceOut::new(shared.clone()), Pace::new(RATE, 480, 1056));
            out.take_over();
            let _pro = hurry();
            pace.wrote(480);
            let (mut fresh, mut blocks, mut work, mut left) = (0, 0, vec![0f32; 960], Vec::new());
            for k in 0..330u64 {
                alarm.until(zero + k * 100_000);
                let turn = pace.turn(now(), 0);
                out.turn(480, 0, turn.until.saturating_sub(now()) / 10);
                shared.monitor_tune.store(if wait { 1f32 } else { 0. }.to_bits(), SeqCst);
                while !out.enough(480) && now() < turn.until { thread::yield_now(); }
                shared.monitor_tune.store(1f32.to_bits(), SeqCst);
                if k > 60 { blocks += 1; fresh += usize::from(shared.pitch_is_current()); left.push(turn.heard as f64 / 1e4 - now() as f64 / 1e4); }
                out.render(&mut work, 2, 0);
                pace.wrote(480);
            }
            left.sort_by(f64::total_cmp);
            eprintln!("waiting for the pitch: {wait:<5} phase {phase}: newest pitch in {fresh} of {blocks} blocks; ms left before the engine: least {:.2}, median {:.2}", left[0], left[left.len() / 2]);
            stop.store(true, SeqCst);
            mic.join().unwrap();
            drop(worker);
        }
    }
}
