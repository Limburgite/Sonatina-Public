use super::*;
use std::f64::consts::TAU;

const RATE: u32 = 48_000;

struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

/// A sung vowel, 200 Hz with vibrato (`sway`), peaks near `amp`.
fn sung(secs: f64, amp: f64, sway: f64) -> Vec<f32> {
    let mut phase = 0.0;
    let y: Vec<f64> = (0..(secs * RATE as f64) as usize).map(|i| {
        phase += 200.0 * (1.0 + sway * (TAU * 5.5 * i as f64 / RATE as f64).sin()) / RATE as f64;
        (1..=12).map(|k| (TAU * k as f64 * phase + k as f64).sin() / k as f64).sum()
    }).collect();
    let top = y.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    y.iter().map(|v| (v / top * amp) as f32).collect()
}

fn db(x: f64) -> f64 { 20.0 * x.max(1e-9).log10() }
fn rms(x: &[f32]) -> f64 { (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt() }

#[test]
fn four_times_the_level_stays_below_the_ceiling_from_the_first_sample_of_a_burst() {
    let mut c = Ceiling::new(RATE);
    for x in sung(1.0, 0.9, 0.0).into_iter().chain([0.0; 4800]).chain([1.0, -1.0, 1.0]).chain(sung(0.2, 1.0, 0.0)) {
        let (l, r) = c.process(x, x * 4.0, x * -4.0);
        assert!(l.abs() <= CEILING + 1e-6 && r.abs() <= CEILING + 1e-6);
    }
}

#[test]
fn a_loud_voice_at_four_times_the_level_does_not_pump() {
    // Words of 300 ms, 100 ms apart, over a steady hiss 40 dB below: how the
    // hiss moves between the words is the pumping.
    let mut hiss = Noise(5);
    let word = sung(0.3, 0.5, 0.01);
    let mut c = Ceiling::new(RATE);
    let (mut gains, mut inside) = (Vec::new(), Vec::new());
    for n in 0..12 {
        for i in 0..RATE as usize * 4 / 10 {
            let x = word.get(i).copied().unwrap_or(0.0) + (0.003 * hiss.next()) as f32;
            c.process(x, x * 4.0, x * 4.0);
            let g = db((1.0 - c.quick.max(c.slow)) as f64);
            if n < 4 { continue; }
            if i >= word.len() { gains.push(g); } else if i > 2400 { inside.push(g); }
        }
    }
    let span = |v: &[f64]| v.iter().fold(f64::MIN, |a, b| a.max(*b)) - v.iter().fold(f64::MAX, |a, b| a.min(*b));
    assert!(span(&inside) < 2.0, "within a word the level moves {:.1} dB", span(&inside));
    assert!(span(&gains) < 2.5, "between two words the level swells {:.1} dB", span(&gains));
}

#[test]
fn a_single_pop_does_not_duck_the_word_after_it() {
    let mut c = Ceiling::new(RATE);
    for i in 0..480 { let x = if i < 240 { 0.9 } else { -0.9 }; c.process(x, x * 4.0, x * 4.0); }
    for _ in 0..RATE / 4 { c.process(0.0, 0.0, 0.0); }
    let down = db((1.0 - c.quick.max(c.slow)) as f64);
    assert!(down > -1.1, "{down:.1} dB a quarter of a second later");
}

/// Headphones lying `delay_ms` (all of it: devices, program and air) behind
/// a microphone that hears them `loud` times as loud at the room's favourite
/// pitch. Says how loud the headphones were in every 50 ms.
fn room(level: f32, loud: f64, delay_ms: f64, hz: f64, voice: &[f32], c: &mut Ceiling) -> Vec<f64> {
    let mut air = vec![0.0f64; (delay_ms / 1000.0 * RATE as f64) as usize];
    let w = TAU * hz / RATE as f64;
    let (alpha, cos) = (w.sin() / 4.0, w.cos());
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    let mut noise = Noise(77);
    let mut out = Vec::new();
    for (i, v) in voice.iter().enumerate() {
        let at = i % air.len();
        let x = air[at];
        let y = (alpha * x - alpha * x2 + 2.0 * cos * y1 - (1.0 - alpha) * y2) / (1.0 + alpha);
        (x2, x1, y2, y1) = (x1, x, y1, y);
        let heard = (*v as f64 + 0.0005 * noise.next() + loud * y).clamp(-1.0, 1.0) as f32;
        let (l, _) = c.process(heard, heard * level, heard * level);
        air[at] = l as f64;
        out.push(l);
    }
    let _ = x1;
    out.chunks(2400).map(rms).collect()
}

#[test]
fn a_growing_howl_is_stopped_and_stays_away() {
    let voice = vec![0.0f32; RATE as usize * 20];
    for (loud, delay, hz) in [(0.35, 30.0, 900.0), (0.35, 60.0, 2400.0), (0.6, 45.0, 1500.0), (0.9, 35.0, 500.0), (1.5, 25.0, 700.0), (0.5, 160.0, 1200.0), (0.3, 90.0, 3100.0)] {
        let mut c = Ceiling::new(RATE);
        let level = room(4.0, loud, delay, hz, &voice, &mut c);
        let first = level.iter().position(|v| *v > 0.1);
        let loud_for = level.iter().filter(|v| **v > 0.1).count() as f64 * 0.05;
        let stopped = c.howls();
        println!("howl at {hz} Hz, {delay} ms, {loud}: loud for {loud_for:.2} s of 20, stopped {stopped} times");
        assert!(first.is_some() && stopped >= 1, "{loud} {delay} {hz}: it does howl ({first:?}) and is noticed {stopped}");
        // On its way through 160 ms it is a mixture for long before it is a tone.
        let most = if delay > 100.0 { 6.0 } else { 2.0 };
        assert!(loud_for < most, "{loud} {delay} {hz}: loud for {loud_for:.2} s of 20");
    }
}

#[test]
fn singing_is_not_taken_for_a_howl() {
    // A long loud note without vibrato, one with, and a whistle-like "oo"
    // that is all but a pure tone: at most the last one is asked, briefly.
    for (name, voice) in [("straight", sung(6.0, 0.6, 0.0)), ("vibrato", sung(6.0, 0.6, 0.02))] {
        let mut c = Ceiling::new(RATE);
        for x in &voice { c.process(*x, x * 4.0, x * 4.0); assert!(c.howl.gain == 1.0, "{name}"); }
        assert_eq!(c.howls(), 0, "{name}");
    }
    let mut c = Ceiling::new(RATE);
    let mut lowered = 0;
    for i in 0..RATE * 6 {
        let x = 0.5 * (TAU * 480.0 * i as f64 / RATE as f64).sin() as f32;
        c.process(x, x * 4.0, x * 4.0);
        lowered += u32::from(c.howl.gain < 0.9);
    }
    assert_eq!(c.howls(), 0);
    assert!(lowered < RATE / 2, "asked for {lowered} samples");
    assert_eq!(c.howl.gain, 1.0);
    // Whistled below the limiter it passes untouched, however long.
    for level in [1.0f32, 4.0] {
        let mut c = Ceiling::new(RATE);
        for i in 0..RATE * 20 {
            let x = 0.65 / level * (TAU * 700.0 * i as f64 / RATE as f64).sin() as f32;
            assert_eq!(c.process(x, x * level, x * level), (x * level, x * level), "{level} after {} s", i / RATE);
        }
    }
}

#[test]
#[ignore = "real voices from CEILING_FILES through four times the level"]
fn real_voices() {
    for f in std::env::var("CEILING_FILES").unwrap().split(',') {
        let x: Vec<f32> = std::fs::read(f).unwrap().chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let top = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let mut c = Ceiling::new(RATE);
        let mut lowered = 0usize;
        for v in &x { let v = v / top * std::env::var("CEILING_PEAK").map_or(0.5, |p| p.parse::<f32>().unwrap()); c.process(v, v * 4.0, v * 4.0); lowered += usize::from(c.howl.gain < 0.95); }
        println!("{f}: {} s, howls {}, lowered {:.2} s", x.len() / RATE as usize, c.howls(), lowered as f64 / RATE as f64);
    }
}

/// The same room with the microphone's own limit, and the headphones laid
/// beside it only after two seconds of `before`: loudest stretch and all of
/// what is over 0.3 after that, in seconds.
fn laid_down(loud: f64, delay_ms: f64, hz: f64, before: &[f32], c: &mut Ceiling) -> (f64, f64) {
    let mut air = vec![0.0f64; (delay_ms / 1000.0 * RATE as f64) as usize];
    let w = TAU * hz / RATE as f64;
    let (alpha, cos) = (w.sin() / 4.0, w.cos());
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    let mut noise = Noise(77);
    let mut out = Vec::new();
    for i in 0..RATE as usize * 30 {
        let at = i % air.len();
        let x = if i > RATE as usize * 2 { air[at] } else { 0.0 };
        let y = (alpha * x - alpha * x2 + 2.0 * cos * y1 - (1.0 - alpha) * y2) / (1.0 + alpha);
        (x2, x1, y2, y1) = (x1, x, y1, y);
        let heard = (before.get(i).copied().unwrap_or(0.0) as f64 + 0.0005 * noise.next() + loud * y).clamp(-1.0, 1.0) as f32;
        let (l, _) = c.process(heard, heard * 4.0, heard * 4.0);
        air[at] = l as f64;
        out.push(l);
    }
    let (mut run, mut longest, mut all) = (0, 0, 0);
    for piece in out[RATE as usize * 2..].chunks(2400) {
        run = if rms(piece) > 0.3 { run + 1 } else { 0 };
        (longest, all) = (longest.max(run), all + usize::from(run > 0));
    }
    (longest as f64 * 0.05, all as f64 * 0.05)
}

/// What the guard once let pass for good: a howl after a held note that was
/// taken for singing, one so strong that it lives on at half the level (loud
/// headphones, a boosted microphone), and one that only just feeds itself.
#[test]
fn no_howl_stays_after_a_held_note_nor_a_strong_nor_a_weak_one() {
    let note: Vec<f32> = (0..RATE * 2).map(|i| 0.5 * (TAU * 480.0 * i as f64 / RATE as f64).sin() as f32).collect();
    for (loud, delay, hz) in [(0.255, 40.0, 1000.0), (0.254, 20.0, 500.0), (0.26, 34.0, 250.0), (0.35, 60.0, 2400.0), (0.6, 45.0, 1500.0), (0.9, 35.0, 500.0), (0.5, 160.0, 1200.0), (2.0, 200.0, 600.0), (3.0, 20.0, 1000.0), (4.0, 34.0, 5200.0), (6.0, 34.0, 400.0), (12.0, 25.0, 1800.0)] {
        for before in [&[][..], &note] {
            let mut c = Ceiling::new(RATE);
            let (longest, all) = laid_down(loud, delay, hz, before, &mut c);
            let stopped = c.howls();
            println!("{loud} {delay} ms {hz} Hz, sung before {}: {longest:.2} s at most, {all:.2} s in all, stopped {stopped}", !before.is_empty());
            assert!(longest < 1.2 && all < 3.0, "{loud} {delay} {hz}: {longest:.2} s, {all:.2} s of 28");
            assert!(stopped > 0, "{loud} {delay} {hz}: it does howl");
        }
    }
}
