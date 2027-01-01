//! The same check on a second pretend computer that shares nothing with the
//! first one but the program itself: other rates, uneven callbacks, drifting
//! clocks, effects written another way, devices that vanish. What is true is
//! found with a single click and without the tester.
use super::judge::Kept;
use super::run::{collect, examine, Facts, Fail, Rig, Running, Stage};
use super::*;
use crate::deck::{AudioConfig, Deck, MonitorOut, Output, Shared};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// A driver's effect: sample in, sample out.
type Effect2 = Box<dyn FnMut(f32) -> f32>;
type Maker = fn(f64) -> Effect2;

/// Rates, frames of a packet and of a block, milliseconds the devices hold,
/// how uneven the callbacks are (ms), how fast the microphone's clock runs.
#[derive(Clone)]
struct Pc { rates: (u32, u32), frames: (usize, usize), hold: (f64, f64), uneven: f64, ppm: f64, channels: Vec<f32>, ear: Option<Maker>, mic: Option<Maker>, hiss: f64 }
impl Default for Pc {
    fn default() -> Self { Pc { rates: (48_000, 48_000), frames: (480, 480), hold: (4.0, 12.0), uneven: 0.0, ppm: 0.0, channels: vec![0.25, 0.25], ear: None, mic: None, hiss: 5e-5 } }
}

struct Lcg(u64);
impl Lcg {
    /// Between -1 and 1.
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

/// Runs until `end`; the ear, sample by sample from time 0. With `click` the
/// microphone hears only one sample of 0.5, at that time (s).
fn run(pc: &Pc, stage: Stage, click: Option<f64>, end: &dyn Fn(&Shared, f64) -> bool) -> Vec<f32> {
    let Stage { shared, mut microphone } = stage;
    let (fi, fo) = (pc.rates.0 as f64 * (1.0 + pc.ppm * 1e-6), pc.rates.1 as f64);
    let (pi, po) = (pc.frames.0 as f64 / fi, pc.frames.1 as f64 / fo);
    let mut dice = Lcg(4711);
    let mut ear = vec![0.0f32; (pc.hold.1 / 1000.0 * fo) as usize + pc.frames.1];
    let mut music = MonitorOut::new(pc.rates.1);
    let mut at_ear = pc.ear.map(|m| m(fo));
    let mut at_mic: Vec<_> = pc.channels.iter().map(|_| pc.mic.map(|m| m(fi))).collect();
    let (mut packets, mut blocks) = (0usize, 0usize);
    let late = |dice: &mut Lcg| pc.uneven / 1000.0 * dice.next().abs();
    let mut next_in = pi * 1.37 + pc.hold.0 / 1000.0;
    let mut next_out = 0.0;
    loop {
        if next_in <= next_out {
            let mut data = Vec::with_capacity(pc.frames.0 * pc.channels.len());
            for i in 0..pc.frames.0 {
                let n = packets * pc.frames.0 + i;
                let t = n as f64 / fi;
                let air = match click {
                    Some(c) => if n == (c * fi).round() as usize { 0.5 } else { 0.0 },
                    None => {
                        let x = t * fo;
                        let (k, part) = (x as usize, x.fract() as f32);
                        ear.get(k).copied().unwrap_or(0.0) * (1.0 - part) + ear.get(k + 1).copied().unwrap_or(0.0) * part
                    }
                };
                for (level, does) in pc.channels.iter().zip(&mut at_mic) {
                    let x = level * air + if click.is_some() { 0.0 } else { (pc.hiss * dice.next()) as f32 };
                    data.push(match does { Some(f) if click.is_none() => f(x), _ => x });
                }
            }
            shared.set_test_clock(next_in);
            shared.in_latency_us.store((pi * 1e6) as u64, Relaxed);
            microphone.hear(&mut data, pc.channels.len());
            packets += 1;
            next_in = (packets + 1) as f64 * pi + 0.37 * pi + pc.hold.0 / 1000.0 + late(&mut dice);
        } else {
            if end(&shared, next_out) || next_out > 25.0 { return ear; }
            shared.set_test_clock(next_out);
            let mut data = vec![0.0f32; pc.frames.1 * 2];
            shared.render(&mut data, 2, &mut music);
            for f in data.chunks_exact(2) { ear.push(match &mut at_ear { Some(e) if click.is_none() => e(f[0]), _ => f[0] }); }
            blocks += 1;
            next_out = blocks as f64 * po + late(&mut dice);
        }
    }
}

/// From the click in the microphone to the click at the ear, ms.
fn truth(pc: &Pc) -> f64 {
    let at = 3.0;
    let ear = run(pc, Stage::new(pc.rates.1, pc.rates.0, false), Some(at), &|_, t| t > 3.6);
    let (n, _) = ear.iter().enumerate().fold((0, 0.0f32), |m, (i, v)| if v.abs() > m.1 { (i, v.abs()) } else { m });
    // The centre of the click, which a change of rate spreads.
    let near = &ear[n - 8..n + 9];
    let weight: f64 = near.iter().map(|v| (*v as f64).powi(2)).sum();
    let centre = near.iter().enumerate().map(|(i, v)| i as f64 * (*v as f64).powi(2)).sum::<f64>() / weight;
    ((n as f64 - 8.0 + centre) / pc.rates.1 as f64 - (at * pc.rates.0 as f64).round() / pc.rates.0 as f64) * 1000.0
}

enum Answer { Works(Pc), Refuses, Vanishes, Loud }
struct Machine { answer: Box<dyn Fn(usize, &AudioConfig) -> Answer + Send>, asked: usize }
impl Rig for Machine {
    fn run(&mut self, config: &AudioConfig, quit: &AtomicBool) -> Result<(Kept, Facts), Fail> {
        self.asked += 1;
        let pc = match (self.answer)(self.asked, config) {
            Answer::Works(pc) => pc,
            Answer::Refuses => return Err(Fail::Refused("0x88890008".into())),
            Answer::Loud => Pc { channels: vec![40.0], ..Pc::default() },
            Answer::Vanishes => {
                // The callbacks stop for good in the middle of the first word.
                let stage = Stage::new(48_000, 48_000, true);
                let shared = stage.shared.clone();
                run(&Pc::default(), stage, None, &|s, t| { if t > 0.6 { s.tester.get().unwrap().go(); } t > 1.0 });
                return Err(collect(&shared, (48_000, 48_000)).err().expect("not finished"));
            }
        };
        let stage = Stage::new(pc.rates.1, pc.rates.0, true);
        let shared = stage.shared.clone();
        run(&pc, stage, None, &|s, t| {
            let tester = s.tester.get().unwrap();
            if quit.load(Acquire) { tester.stop(); }
            if t > 1.0 { tester.go(); }
            tester.state() >= DONE
        });
        let kept = collect(&shared, (pc.rates.1, pc.rates.0))?;
        Ok((kept, Facts { waiting_ms: 0.0, reported_ms: 0.0, frames: (pc.frames.0 as u32, pc.frames.1 as u32), own_stream: false, mic_effects: vec![], out_effects: vec![] }))
    }
}

fn measure(pc: Pc) -> Result<Route, Skip> {
    let mut m = Machine { answer: Box::new(move |_, _| Answer::Works(pc.clone())), asked: 0 };
    let Ok(mut check) = examine(&mut m, &[AudioConfig::default()], 48_000, &AtomicBool::new(false), &Default::default()) else { panic!("broke off") };
    check.ways.remove(0).result
}

/// A room as noise that dies away: `level` times the direct sound's power in
/// all, by 60 dB in `secs`.
fn room(rate: f64, level: f64, secs: f64) -> Effect2 {
    let mut dice = Lcg(99);
    let mut h: Vec<f64> = (0..(secs * rate * 0.8) as usize).map(|i| if (i as f64) < 0.005 * rate { 0.0 } else { dice.next() * 10f64.powf(-3.0 * i as f64 / rate / secs) }).collect();
    let sum = h.iter().map(|v| v * v).sum::<f64>().sqrt();
    h.iter_mut().for_each(|v| *v *= level.sqrt() / sum);
    h[0] = 1.0;
    // Every fourth tap is plenty for a test and four times as fast.
    let taps: Vec<(usize, f32)> = h.iter().enumerate().filter(|(i, _)| *i == 0 || i % 4 == 0).map(|(i, v)| (i, if i == 0 { 1.0 } else { 2.0 * *v as f32 })).collect();
    let (mut line, mut at) = (vec![0.0f32; h.len()], 0usize);
    Box::new(move |x| {
        let n = line.len();
        line[at % n] = x;
        let y = taps.iter().map(|(k, v)| v * line[(at + n - k) % n]).sum();
        at += 1;
        y
    })
}

/// Lets nothing pass but the first 25 ms of any sound: a noise reduction that
/// takes the word for noise.
fn swallows(rate: f64, much: f32) -> Effect2 {
    let (mut fast, mut since) = (0.0f32, 0.0f64);
    Box::new(move |x| {
        fast = fast.max(x.abs()) * (1.0 - 60.0 / rate as f32);
        since = if fast > 1e-3 { since + 1.0 / rate } else { 0.0 };
        if fast > 1e-3 && since > 0.025 { 0.0 } else { x * much }
    })
}

#[test]
fn the_delay_agrees_with_a_single_click_at_every_rate_and_with_uneven_clocks() {
    for (name, pc) in [
        ("44.1 microphone", Pc { rates: (44_100, 48_000), frames: (441, 480), ..Pc::default() }),
        ("16 kHz microphone, clocks 300 ppm apart", Pc { rates: (16_000, 48_000), frames: (160, 480), ppm: 300.0, ..Pc::default() }),
        ("44.1 output, very late drivers", Pc { rates: (48_000, 44_100), frames: (480, 441), hold: (60.0, 180.0), ..Pc::default() }),
        ("96/96, 3 ms", Pc { rates: (96_000, 96_000), frames: (288, 288), hold: (1.0, 2.0), ..Pc::default() }),
        ("uneven", Pc { uneven: 2.0, ..Pc::default() }),
    ] {
        let (found, due) = (measure(pc.clone()).unwrap_or_else(|e| panic!("{name}: {e:?}")), truth(&pc));
        println!("{name}: {:.2} ms, by the click {due:.2}; level {:.1} dB, trail {:.0} dB {:?} {:?}", found.delay_ms, found.level_db, found.trail_db(), found.tail, found.repeats);
        // Uneven callbacks: the reserve is another one at another time.
        let most = if pc.uneven > 0.0 { 2.0 * pc.uneven } else { 0.5 };
        assert!((found.delay_ms as f64 - due).abs() < most, "{name}: {} instead of {due}", found.delay_ms);
        assert!(found.trail_db() < -30.0, "{name}: {:?}", found);
    }
}

#[test]
fn channels_trails_and_a_swallowed_sound() {
    for (name, channels, level) in [("alike", vec![0.25, 0.25], -12.0), ("upside down", vec![0.25, -0.25], -12.0), ("one silent", vec![0.25, 0.0], -12.0), ("other silent", vec![0.0, 0.25], -12.0), ("quieter and upside down", vec![0.25, -0.12], -12.0), ("three", vec![0.25, -0.25, 0.0], -12.0)] {
        let r = measure(Pc { channels, ..Pc::default() }).unwrap();
        println!("{name}: {:.1} dB, {:?}", r.level_db, r.channels);
        assert!((r.level_db - level as f32).abs() < 1.5, "{name}: {}", r.level_db);
    }
    for (level, secs) in [(0.3, 0.5), (0.03, 1.0), (0.001, 0.3)] {
        // The word through the room, against its end.
        let rate = 48_000usize;
        let mut x = word(48_000);
        let end = x.len();
        x.resize(end + rate / 2, 0.0);
        let mut e = room(48_000.0, level, secs);
        let y: Vec<f32> = x.iter().map(|x| e(*x)).collect();
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        let due = [100, 200, 400].map(|ms| 20.0 * (rms(&y[end + ms * 48..end + (ms + 20) * 48]) / rms(&y[..end])).log10());
        let maker: Maker = if level > 0.1 { |r| room(r, 0.3, 0.5) } else if level > 0.01 { |r| room(r, 0.03, 1.0) } else { |r| room(r, 0.001, 0.3) };
        for (ear, mic) in [(Some(maker), None), (None, Some(maker))] {
            let r = measure(Pc { ear, mic, ..Pc::default() }).unwrap();
            println!("room {level} {secs} s: {:?}, really {due:.1?}; trail {:.1} dB, {:.0} ms", r.tail, r.trail_db(), r.trail_ms);
            for ((db, noise), due) in r.tail[1..].iter().zip(due) { assert!(*noise && due < db + 3.0 || (db - due).abs() < 4.0, "{db} instead of {due}"); }
        }
    }
    // Swallowed whole, and all but a beginning far too quiet to go by.
    assert_eq!(measure(Pc { mic: Some(|r| swallows(r, 0.0)), ..Pc::default() }), Err(Skip::NotHeard));
    let mut m = Machine { answer: Box::new(|_, _| Answer::Works(Pc { mic: Some(|r| swallows(r, 0.05)), ..Pc::default() })), asked: 0 };
    let Ok(check) = examine(&mut m, &ways(), 48_000, &AtomicBool::new(false), &Default::default()) else { panic!() };
    assert!(check.best().is_none() && check.ways.iter().all(|w| w.route().is_none_or(|r| !check.audible(r))), "{}", check.report());
}

fn ways() -> Vec<AudioConfig> { super::run::ways(&AudioConfig::default()) }

/// An ear cup lies beside the microphone: whatever it hears must not come out
/// of the headphones, not before the words, between them or afterwards.
#[test]
fn the_microphone_itself_is_never_heard_while_a_way_is_checked() {
    const RATE: u32 = 48_000;
    let loudest = |t: &Tester, n: usize| { let mut turn = t.block(); (0..n).map(|_| turn.swap(0.9).abs()).fold(0.0f32, f32::max) };
    let t = Tester::new(RATE, RATE);
    assert_eq!(loudest(&t, 4800), 0.0, "before");
    t.go();
    // Somebody else holds what is to be played: silence, not the voice.
    let held = t.sound.lock().unwrap();
    assert_eq!(loudest(&t, 480), 0.0, "in between");
    drop(held);
    let mut most = 0.0f32;
    for _ in 0..(ALL * 100.0) as usize + 2 { most = most.max(loudest(&t, 480)); }
    assert!(most > 0.02 && most <= PEAK * 1.0001, "the words and nothing else: {most}");
    assert!(t.state() == DONE && loudest(&t, 4800) == 0.0, "afterwards");
    let t = Tester::new(RATE, RATE);
    t.go();
    loudest(&t, 20_000);
    t.stop();
    assert_eq!(loudest(&t, 4800), 0.0, "stopped");
    // Both streams the voice can be in ask the tester, at any level.
    for own in [false, true] {
        let stage = Stage::new(RATE, RATE, true);
        stage.shared.monitor_gain.store(4.0f32.to_bits(), Relaxed);
        let ear = with_a_loud_voice(stage, own);
        assert!(ear > 0.0 && ear <= PEAK * 1.0001, "own stream {own}: {ear}");
    }
}

/// The loudest there was in the headphones while somebody shouts into the
/// microphone and a tester plays.
fn with_a_loud_voice(stage: Stage, own: bool) -> f32 {
    let Stage { shared, mut microphone } = stage;
    let mut music = MonitorOut::new(48_000);
    let mut voice = own.then(|| crate::deck::voice::VoiceOut::new(shared.clone()));
    if let Some(v) = &mut voice { v.take_over(); }
    let mut most = 0.0f32;
    for n in 0..150usize {
        shared.set_test_clock(n as f64 * 0.01);
        let mut heard: Vec<f32> = (0..480).map(|i| 0.5 * (0.03 * (n * 480 + i) as f32).sin()).collect();
        microphone.hear(&mut heard, 1);
        if n == 60 { shared.tester.get().unwrap().go(); }
        let mut out = vec![0.0f32; 960];
        shared.set_test_clock(n as f64 * 0.01 + 0.004);
        if let Some(v) = &mut voice { v.turn(480, 0, 0); v.render(&mut out, 2, 0); } else { shared.render(&mut out, 2, &mut music); }
        most = out.iter().fold(most, |m, v| m.max(v.abs()));
    }
    most
}

#[test]
fn equal_ways_are_not_recommended_and_what_is_refused_or_silent_neither() {
    let of = |answer: fn(usize, &AudioConfig) -> Answer| {
        let Ok(check) = examine(&mut Machine { answer: Box::new(answer), asked: 0 }, &ways(), 48_000, &AtomicBool::new(false), &Default::default()) else { panic!("broke off") };
        println!("{}", check.report());
        check
    };
    // An unprocessed microphone that the maker's effect works on all the
    // same: every opening meets another moment of the output, nothing else.
    let check = of(|n, _| Answer::Works(Pc { hold: ([9.5, 1.0, 6.0, 3.5, 8.0, 2.0][n - 1], 12.0), ..Pc::default() }));
    let delays: Vec<f32> = check.ways.iter().map(|w| w.route().unwrap().delay_ms).collect();
    assert!(delays[0] - delays.iter().copied().fold(f32::MAX, f32::min) > 5.0, "{delays:?}");
    assert!(check.best().is_none(), "{delays:?}");
    // Refused unprocessed and alone; the voice nearly silent on the last way.
    let check = of(|_, c| match (c.driver, c.way) {
        (0, 0) => Answer::Works(Pc { mic: Some(|r| swallows(r, 0.0)), ..Pc::default() }),
        (2, _) => Answer::Works(Pc { channels: vec![0.002, 0.002], hold: (1.0, 1.0), hiss: 1e-6, ..Pc::default() }),
        _ => Answer::Refuses,
    });
    assert_eq!(check.ways[0].result, Err(Skip::NotHeard));
    assert!(check.ways[5].route().is_some_and(|r| r.level_db < -45.0) && check.best().is_none() && check.too_quiet());
}

/// A deck without any device, as it is while a check runs.
fn deck() -> Deck {
    let shared = std::sync::Arc::new(Shared::new(Vec::new(), 48_000));
    Deck { shared, _output: Output::Detached, output_device: "a device that is not there".into(), input: None, fallback: None, notified: AtomicBool::new(false), check: None, checked: CheckState::Idle }
}

#[test]
fn the_monitoring_does_not_come_back_with_the_devices() {
    let mut deck = deck();
    deck.set_monitor(true, 4.0, 0.0);
    assert!(deck.shared.monitor_on.load(Relaxed));
    assert!(!deck.leave_devices());
    assert!(!deck.shared.monitor_on.load(Relaxed), "an ear cup lies beside the microphone");
}

#[test]
fn devices_that_vanish_in_the_middle_end_the_check_and_nothing_breaks() {
    let after = |answer: fn(usize, &AudioConfig) -> Answer| {
        let mut deck = deck();
        let mut running = Running::start(Box::new(Machine { answer: Box::new(answer), asked: 0 }), ways(), 48_000, None).unwrap();
        (running.before, running.had_mic) = (Some(AudioConfig::default()), true);
        deck.check = Some(running);
        assert!(deck.start_check(None).is_err(), "one at a time");
        let mut state = deck.poll_check();
        while matches!(state, CheckState::Running { .. }) {
            std::thread::sleep(std::time::Duration::from_millis(5));
            state = deck.poll_check();
        }
        // The deck lives on without an output, and says so.
        assert!(deck.open_input().is_err() && !deck.monitoring() && !deck.is_recording());
        deck.play();
        deck.pause();
        deck.cancel_check();
        assert_eq!(deck.poll_check(), state);
        deck.close_check();
        assert_eq!(deck.poll_check(), CheckState::Idle);
        state
    };
    // Unplugged during the first word of the second way: neither the ways
    // after it nor the device before it are there any more.
    assert!(matches!(after(|n, _| if n < 2 { Answer::Works(Pc::default()) } else if n == 2 { Answer::Vanishes } else { Answer::Refuses }), CheckState::Failed(_)));
    assert!(matches!(after(|_, _| Answer::Loud), CheckState::Failed(_)));
    // Given up, or the song closed, while it runs.
    let mut deck = deck();
    deck.check = Some(Running::start(Box::new(Machine { answer: Box::new(|_, _| Answer::Works(Pc::default())), asked: 0 }), ways(), 48_000, None).unwrap());
    deck.cancel_check();
    drop(deck);
}
