//! What singing costs on a device with little of everything: the work of the
//! two audio callbacks and of the capture worker, each by itself and on one
//! thread, and proof that the callbacks allocate nothing. No audio device.
use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Instant;

thread_local!(pub(super) static CALLS: Cell<u32> = const { Cell::new(0) });
struct Counting;
#[global_allocator]
static COUNTING: Counting = Counting;
fn count() {
    let _ = CALLS.try_with(|c| c.set(c.get() + 1));
}
// SAFETY: the system's allocator, counted for each thread.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        count();
        System.dealloc(at, layout)
    }
}

const RATE: u32 = 48_000;

/// Somebody singing: five harmonics, vibrato, a new note every half second,
/// and a breath after every third.
fn voice(secs: usize) -> Vec<f32> {
    let mut phase = 0.0f64;
    (0..secs * RATE as usize).map(|i| {
        let t = i as f64 / RATE as f64;
        let note = (t * 2.0) as usize;
        let midi = 57.0 + [0.0, 2.0, 4.0, 5.0, 7.0, 4.0, 2.0][note % 7] + 0.3 * (t * 34.0).sin() + 0.2;
        phase += 440.0 * 2f64.powf((midi - 69.0) / 12.0) / RATE as f64;
        let hiss = ((i as u32).wrapping_mul(2_654_435_761) >> 16) as f64 / 65_536.0 - 0.5;
        if note % 4 == 3 { return (hiss * 0.004) as f32; }
        ((1..=5).map(|h| (phase * h as f64 * std::f64::consts::TAU).sin() / h as f64).sum::<f64>() * 0.12 + hiss * 0.004) as f32
    }).collect()
}

fn music(secs: usize) -> SmallTrack {
    let samples = (0..secs * RATE as usize * 2).map(|i| ((i as f32 * 0.021).sin() * 6_000.0) as i16 + ((i as u32).wrapping_mul(2_654_435_761) >> 21) as i16).collect();
    SmallTrack { samples: Arc::new(samples), scale: 1.0, gain: 0.8 }
}

/// How long the voice waits between a phone's two devices, in virtual time
/// around the real ring, steering and mixing code.
#[cfg(windows)]
mod delay {
    use super::super::monitor_bench::clocks::{Dice, Meter, Outcome, STEP, WRAP};
    use super::*;

    #[derive(Clone, Copy)]
    struct Phone { input: usize, output: usize, phase: f64, jitter_ms: f64, late: f64, ppm: f64, secs: f64, seed: u64 }

    /// The voice from the microphone's converter to the output's: with a
    /// callback for each device, or (`in_step`) with one for both.
    fn run(p: Phone, in_step: bool) -> Outcome {
        let s = Arc::new(Shared::new(vec![], RATE));
        let (mut voice, heard) = RingBuffer::<f32>::new(RATE as usize / 2);
        s.offer_ring(Some((heard, RATE)));
        s.monitor_on.store(true, Relaxed);
        s.monitor_preset.store(0, Relaxed);
        s.hand_held.store(in_step, Relaxed);
        s.in_step.store(in_step, Relaxed);
        let (mut unheard, mut monitor, mut dice) = (RingBuffer::<f32>::new(16).0, MonitorOut::new(RATE), Dice(p.seed));
        let (real_in, period) = (RATE as f64 * (1.0 + p.ppm * 1e-6), p.output as f64 / RATE as f64);
        let origin = -p.phase * p.input as f64 / real_in;
        let done = |n: u64| origin + (n + 1) as f64 * p.input as f64 / real_in;
        let lateness = |dice: &mut Dice| {
            let usual = -p.jitter_ms * (1.0 - dice.next()).ln();
            (usual + if dice.next() < p.late { 1.0 + 3.0 * dice.next() } else { 0.0 }) * 1e-3
        };
        let mut meter = Meter::new(origin, real_in, RATE);
        meter.settled = 5.0;
        let (mut out, mut block, mut n) = (vec![0.0f32; p.output * 2], vec![0.0f32; p.input], 0u64);
        let mut arrives = done(0) + if in_step { 0.0 } else { lateness(&mut dice) };
        let mut called = 0.0f64;
        for k in 0..(p.secs / period) as u64 {
            // After a late call the next one follows at once, not before it.
            called = (k as f64 * period + lateness(&mut dice)).max(called + 5e-5);
            while arrives <= called {
                for (i, x) in block.iter_mut().enumerate() { *x = (((n as usize * p.input + i) as u64 % WRAP) as f64 * STEP) as f32; }
                s.set_test_clock(if in_step { called } else { arrives });
                s.capture(&block, 1, &mut unheard, &mut voice);
                n += 1;
                arrives = (done(n) + if in_step { 0.0 } else { lateness(&mut dice) }).max(arrives + if in_step { 0.0 } else { 5e-5 });
            }
            s.set_test_clock(called);
            // The meter reads the time from the level: leave that alone.
            monitor.fx.care(false);
            s.render(&mut out, 2, &mut monitor);
            // The output is kept two bursts ahead.
            for i in 0..p.output { meter.hear(out[i * 2], (k + 2) as f64 * period + i as f64 / RATE as f64); }
        }
        meter.finish(0.0)
    }

    fn both(p: Phone) -> [Outcome; 2] {
        [false, true].map(|in_step| {
            let all: Vec<Outcome> = (0..8).map(|i| run(Phone { phase: (i as f64 + 0.5) / 8.0, seed: p.seed + i * 7919, ..p }, in_step)).collect();
            Outcome {
                mean: all.iter().map(|o| o.mean).sum::<f64>() / 8.0,
                max: all.iter().map(|o| o.max).fold(0.0, f64::max),
                voice_gaps: all.iter().map(|o| o.voice_gaps).sum(),
                ..Default::default()
            }
        })
    }
    const PHONE: Phone = Phone { input: 96, output: 96, phase: 0.0, jitter_ms: 0.1, late: 0.0005, ppm: 0.0, secs: 30.0, seed: 0x9e37_79b9 };

    /// `cargo test --release -p ams-engine --lib phone_bench::delay -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn delay_table() {
        println!("{:<34} {:>28} {:>28}", "microphone to headphones, ms", "two callbacks (gaps)", "one callback (gaps)");
        for (name, p) in [
            ("2 ms bursts", PHONE),
            ("4 ms bursts", Phone { input: 192, output: 192, ..PHONE }),
            ("5 ms bursts", Phone { input: 240, output: 240, ..PHONE }),
            ("2 ms in, 4 ms out", Phone { input: 96, output: 192, ..PHONE }),
            ("4 ms in, 2 ms out", Phone { input: 192, output: 96, ..PHONE }),
            ("10 ms bursts", Phone { input: 480, output: 480, ..PHONE }),
            ("20 ms bursts", Phone { input: 960, output: 960, ..PHONE }),
            ("4 ms, USB microphone +100 ppm", Phone { input: 192, output: 192, ppm: 100.0, secs: 90.0, ..PHONE }),
            ("4 ms, busy phone", Phone { input: 192, output: 192, jitter_ms: 0.4, late: 0.004, ..PHONE }),
        ] {
            let [a, b] = both(p);
            println!("{name:<34} {:>9.1} max {:>5.1} ({:>3}) {:>9.1} max {:>5.1} ({:>3})", a.mean, a.max, a.voice_gaps, b.mean, b.max, b.voice_gaps);
        }
    }

    #[test]
    fn a_microphone_read_by_the_output_is_heard_sooner_and_never_breaks() {
        for (input, output) in [(96, 96), (192, 192), (96, 192), (480, 480)] {
            let [a, b] = both(Phone { input, output, secs: 12.0, ..PHONE });
            assert!(b.mean < a.mean - 0.7 && b.voice_gaps == 0, "{input}/{output}: {:.2} -> {:.2} ms, {} gaps", a.mean, b.mean, b.voice_gaps);
        }
    }
}

struct Rig { shared: Arc<Shared>, seat: Seat, microphone: Microphone, capture: Capture, _pitches: Receiver<LivePitch> }

/// A deck as the phone opens it, with a guide to follow.
fn rig(secs: usize) -> Rig {
    let tracks = (0..2).map(|_| { let t = music(secs); (Samples::Small(t.samples, 1.0 / 32_767.0), t.gain) }).collect();
    let shared = Arc::new(Shared::from_tracks(tracks, RATE));
    shared.hand_held.store(true, Relaxed);
    let guide = ams_dsp::pitch::PitchTrack { hop_secs: 0.01, midi: vec![60.0; secs * 100], confidence: vec![1.0; secs * 100], ..Default::default() };
    shared.monitor_guide.get_or_init(|| live_tune::Guide::from_track(&guide, 0));
    let (ring, consumer) = RingBuffer::<f32>::new(RATE as usize * 4);
    let (heard, feed) = RingBuffer::<f32>::new(RATE as usize / 2);
    let (preview, _) = RingBuffer::<f32>::new(RATE as usize / 2);
    shared.offer_ring(Some((feed, RATE)));
    let (tx, pitches) = channel();
    let capture = Capture::new(shared.clone(), consumer, RATE, Arc::default(), tx).unwrap();
    Rig { seat: Seat::new(shared.clone()), microphone: Microphone::new(shared.clone(), ring, heard, preview, Wake::default(), RATE), capture, shared, _pitches: pitches }
}

/// (microphone callback, worker, output callback): microseconds for each
/// second of singing, and the worst single output callback.
fn cost(rig: &mut Rig, sung: &[f32], frames: usize) -> (Vec<[f64; 3]>, f64) {
    let mut out = vec![0.0f32; frames * 2];
    let (mut each, mut worst) = (Vec::new(), 0.0f64);
    for (n, second) in sung.chunks_exact(RATE as usize).enumerate() {
        let mut spent = [0.0; 3];
        for (b, block) in second.chunks_exact(frames).enumerate() {
            rig.shared.set_test_clock(n as f64 + (b * frames) as f64 / RATE as f64);
            let mut block = block.to_vec();
            let (a, _) = (Instant::now(), rig.microphone.hear(&mut block, 1));
            spent[0] += a.elapsed().as_secs_f64();
            let a = Instant::now();
            rig.capture.step();
            spent[1] += a.elapsed().as_secs_f64();
            let a = Instant::now();
            rig.seat.render(&mut out, 2);
            let took = a.elapsed().as_secs_f64();
            spent[2] += took;
            worst = worst.max(took);
        }
        each.push(spent.map(|s| s * 1e6));
    }
    (each, worst * 1e6)
}

/// `cargo test --release -p ams-engine --lib phone_bench -- --ignored --nocapture --test-threads=1`
#[test]
#[ignore = "a measurement"]
fn what_a_second_of_singing_costs() {
    let sung = voice(24);
    println!("µs of one core per second of sound: middle (least) of {} seconds", sung.len() / RATE as usize - 2);
    println!("{:>5}  {:<34} {:>15} {:>15} {:>15} {:>10}", "block", "", "microphone", "worker", "output", "worst out");
    for frames in [96, 192, 480] {
        for (name, playing, recording, monitor, tune, preset) in [
            ("music", true, false, false, 0.0, 0),
            ("music, recording", true, true, false, 0.0, 0),
            ("+ ear monitor dry", true, true, true, 0.0, 0),
            ("+ live tuning", true, true, true, 0.8, 0),
            ("+ live tuning, ktv reverb", true, true, true, 0.8, 1),
            ("+ live tuning, ethereal reverb", true, true, true, 0.8, 4),
        ] {
            let mut rig = rig(26);
            let s = &rig.shared;
            s.playing.store(playing, Relaxed);
            s.recording.store(recording, SeqCst);
            s.monitor_on.store(monitor, Relaxed);
            s.monitor_tune.store(f32::to_bits(tune), Relaxed);
            s.monitor_reverb.store(1f32.to_bits(), Relaxed);
            s.monitor_preset.store(preset, Relaxed);
            let (each, worst) = cost(&mut rig, &sung, frames);
            let shown = |part: usize| {
                let mut one: Vec<f64> = each[2..].iter().map(|s| s[part]).collect();
                one.sort_by(f64::total_cmp);
                format!("{:.0} ({:.0})", one[one.len() / 2], one[0])
            };
            println!("{frames:>5}  {name:<34} {:>15} {:>15} {:>15} {worst:>10.0}", shown(0), shown(1), shown(2));
        }
    }
}

#[test]
fn neither_callback_allocates_while_somebody_sings_and_hears_themself() {
    let sung = voice(6);
    let mut rig = rig(4);
    let shared = rig.shared.clone();
    shared.playing.store(true, Relaxed);
    shared.monitor_on.store(true, Relaxed);
    shared.monitor_reverb.store(1f32.to_bits(), Relaxed);
    let mut out = vec![0.0f32; 480 * 2];
    let (mut at, mut n, mut loud) = (0, 0usize, 0.0f32);
    let mut calls = 0;
    // The song ends after four of the six seconds.
    while at + 480 <= sung.len() {
        let frames = [96, 192, 480][n / 50 % 3];
        if n == 100 { shared.recording.store(true, SeqCst); }
        shared.monitor_tune.store(f32::to_bits(if n / 80 % 2 == 0 { 0.8 } else { 0.0 }), Relaxed);
        shared.monitor_preset.store((n / 130 % 5) as u32, Relaxed);
        shared.set_test_clock(at as f64 / RATE as f64);
        let mut block = sung[at..at + frames].to_vec();
        let before = CALLS.with(Cell::get);
        rig.microphone.hear(&mut block, 1);
        rig.seat.render(&mut out[..frames * 2], 2);
        calls += CALLS.with(Cell::get) - before;
        rig.capture.step();
        loud = out[..frames * 2].iter().fold(loud, |m, x| m.max(x.abs()));
        (at, n) = (at + frames, n + 1);
    }
    assert!(loud > 0.2, "nothing was heard");
    assert_eq!(calls, 0);
}

/// A track in 16 bit sounds as the same track in floating point, to within
/// one step, also where it goes over full scale.
#[test]
fn a_small_track_plays_as_the_large_one() {
    let large: Vec<f32> = (0..9_600).map(|i| 1.3 * (i as f32 * 0.05).sin()).collect();
    let small = large.iter().map(|x| (x / 1.3 * 32_767.0).round() as i16).collect();
    let play = |samples: Samples| {
        let shared = Arc::new(Shared::from_tracks(vec![(samples, 0.5)], RATE));
        shared.playing.store(true, Relaxed);
        let mut out = vec![0.0f32; 9_600];
        Seat::new(shared.clone()).render(&mut out, 2);
        (out, shared.track_peaks[0].load(Relaxed))
    };
    let (a, peak) = play(Samples::Stem(Arc::new(large)));
    let (b, _) = play(Samples::Small(Arc::new(small), 1.3 / 32_767.0));
    assert!(f32::from_bits(peak) > 0.64);
    assert!(a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 2.1e-5));
}

/// The phone's own devices, or an emulator's silent ones: the output's
/// callback reads the microphone, music and ear monitoring run, a take comes
/// back whole, and closing and opening again under way does no harm.
/// `--ignored --nocapture the_devices_of_this_phone`
#[cfg(target_os = "android")]
#[test]
#[ignore = "opens the sound devices"]
fn the_devices_of_this_phone_play_and_listen() {
    let wait = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
    let rate = Deck::output_format().unwrap().0;
    let mut deck = Deck::open_small(vec![music(30)], rate).unwrap();
    deck.hand_held();
    deck.set_monitor_tuning(true, 0.8);
    deck.set_monitor(true, 1.0, 0.3);
    for round in 0..3 {
        deck.open_input().unwrap();
        let in_step = deck.shared.in_step.load(Relaxed);
        deck.play();
        wait(700);
        deck.start_take().unwrap();
        let began = Instant::now();
        wait(3000);
        let sung = began.elapsed().as_secs_f64();
        let (out, mic) = crate::phone_status();
        println!("round {round}: in step {in_step}\n  out {out:?}\n  mic {mic:?}\n  input, wait, tuning, output (s): {:.4?}, gaps {}, packets of {}, take placed by {:.4}",
            deck.monitor_latency_parts(), deck.monitor_gaps(), deck.shared.monitor_block.load(Relaxed), deck.latency_secs());
        let until = Instant::now() + std::time::Duration::from_secs(2);
        let take = loop {
            match deck.stop_take() {
                Err(_) if deck.finalizing() && Instant::now() < until => wait(20),
                other => break other.unwrap().unwrap(),
            }
        };
        println!("  sang {sung:.2} s, kept {:.2} s, lost {}", take.samples.len() as f64 / rate as f64, take.dropped_samples);
        assert!((take.samples.len() as f64 / rate as f64 - sung).abs() < 0.3 && take.dropped_samples == 0);
        assert!(!deck.sound_lost());
        deck.close_input();
        assert!(deck.shared.tapped.lock().unwrap().is_none() && !deck.shared.in_step.load(Relaxed));
        assert!(!crate::phone_status().1.open);
        wait(200);
    }
}
