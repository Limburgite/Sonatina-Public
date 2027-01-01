//! What the singer hears when something is switched while they sing: the
//! phone's whole voice path in virtual time, no audio device.
use super::phone_take_bench::deck;
use crate::monitor_fx::{MonitorFx, MONITOR_PRESETS};
use super::*;
use std::f32::consts::TAU;

const RATE: u32 = 48_000;
const BLOCK: usize = 192;

/// A held note without anything above 2.7 kHz: what is up there is a click.
pub(super) fn note(secs: f32, hz: f32, rms: f32) -> Vec<f32> {
    let amp = rms * 1.13;
    let n = (2700.0 / hz) as usize;
    (0..(secs * RATE as f32) as usize).map(|i| {
        let turn = (hz as f64 * i as f64 / RATE as f64).fract() as f32;
        amp * (1..=n).map(|h| (TAU * turn * h as f32).sin() / h as f32).sum::<f32>()
    }).collect()
}

pub(super) struct Phone { pub deck: Deck, microphone: Microphone, seat: Seat, capture: Capture, at: usize, _pitches: Receiver<LivePitch> }

impl Phone {
    pub fn new(secs: usize) -> Self {
        let song = Samples::Stem(Arc::new(vec![0.0; secs * RATE as usize * 2]));
        let shared = Arc::new(Shared::from_tracks(vec![(song, 1.0)], RATE));
        let (ring, consumer) = RingBuffer::<f32>::new(RATE as usize * 4);
        let (heard, feed) = RingBuffer::<f32>::new(RATE as usize / 2);
        let (preview, listen) = RingBuffer::<f32>::new(RATE as usize / 2);
        shared.offer_ring(Some((feed, RATE)));
        shared.in_step.store(true, Relaxed);
        shared.monitor_preset.store(0, Relaxed);
        shared.in_latency_us.store(8_000, Relaxed);
        shared.out_latency_us.store(14_000, Relaxed);
        let (tx, pitches) = channel();
        let mut capture = Capture::new(shared.clone(), consumer, RATE, Arc::default(), tx).unwrap();
        capture.preview = Some(Preview { ring: listen, stream: PitchStream::new(RATE, HOP_SECS).unwrap(), latest: Arc::default(), echo: echo::Guard::default(), reset: false });
        let deck = deck(shared.clone());
        deck.hand_held();
        Phone { deck, seat: Seat::new(shared.clone()), microphone: Microphone::new(shared.clone(), ring, heard, preview, Wake::default(), RATE), capture, at: 0, _pitches: pitches }
    }

    pub fn begin_take(&self) {
        let s = &self.deck.shared;
        s.take_start_frame.store(NONE, Relaxed);
        s.take_generation.fetch_add(1, Relaxed);
        s.recording.store(true, SeqCst);
    }

    /// Both ears while `voice` is sung.
    pub fn hear(&mut self, voice: &[f32]) -> Vec<[f32; 2]> {
        let mut heard = Vec::with_capacity(voice.len());
        let mut out = [0.0f32; BLOCK * 2];
        for block in voice.chunks_exact(BLOCK) {
            self.at += BLOCK;
            self.deck.shared.set_test_clock(self.at as f64 / RATE as f64);
            self.microphone.hear(&mut block.to_vec(), 1);
            self.seat.render(&mut out, 2);
            // The worker is done before the next block.
            while self.capture.step() {}
            heard.extend(out.chunks(2).map(|f| [f[0], f[1]]));
        }
        heard
    }
}

/// The loudest there is above 6 kHz, for each millisecond.
pub(super) fn clicks(x: &[f32]) -> Vec<f32> {
    let q = std::f32::consts::FRAC_1_SQRT_2;
    let mut cut = [0; 3].map(|_| ams_dsp::fx::Biquad::highpass(RATE, 6000.0, q));
    let y: Vec<f32> = x.iter().map(|x| cut.iter_mut().fold(*x, |x, f| f.process(x))).collect();
    y.chunks(48).map(|c| c.iter().fold(0.0f32, |m, x| m.max(x.abs()))).collect()
}
pub(super) fn db(x: f32) -> f32 { 20.0 * x.max(1e-7).log10() }
fn rms(x: &[f32]) -> f32 { (x.iter().map(|x| x * x).sum::<f32>() / x.len().max(1) as f32).sqrt() }

struct Switched { click: f32, usual: f32, dip: f32, swell: f32, before: f32, after: f32, late: [f32; 2] }

/// Sings a note for six seconds and does `then` after three of them.
fn switched(first: impl Fn(&Deck), then: impl Fn(&Phone)) -> Switched {
    let mut phone = Phone::new(20);
    first(&phone.deck);
    phone.deck.play();
    let voice = note(6.0, 220.0, 0.1);
    let half = voice.len() / 2;
    let mut heard = phone.hear(&voice[..half]);
    let late = |p: &Phone| p.deck.monitor_latency_secs().unwrap_or_else(|| {
        // `input` is not there: what it adds up.
        let s = &p.deck.shared;
        (s.in_latency_us.load(Relaxed) + s.queue_us.load(Relaxed) as u64 + s.out_latency_us.load(Relaxed) + if s.monitor_tune.load(Relaxed) == 0 { 0 } else { s.tune_us.load(Relaxed) as u64 }) as f64 / 1e6
    }) as f32 * 1e3;
    let before_ms = late(&phone);
    then(&phone);
    heard.extend(phone.hear(&voice[half..]));
    let left: Vec<f32> = heard.iter().map(|f| f[0]).collect();
    let high = clicks(&left);
    let at = half / 48;
    let most = |r: std::ops::Range<usize>| high[r].iter().copied().fold(0.0f32, f32::max);
    let levels: Vec<f32> = left.chunks(480).map(|c| db(rms(c))).collect();
    let l = half / 480;
    let near = &levels[l - 1..l + 60];
    let (before, after) = (levels[l - 20], levels[l + 250]);
    Switched {
        click: db(most(at - 2..at + 600)), usual: db(most(at - 1000..at - 10).max(most(at + 2000..at + 2900))),
        dip: near.iter().copied().fold(f32::MAX, f32::min) - before.min(after), swell: near.iter().copied().fold(f32::MIN, f32::max) - before.max(after),
        before, after, late: [before_ms, late(&phone)],
    }
}

/// `--ignored --nocapture what_a_switch_sounds_like`
#[test]
#[ignore = "a measurement"]
fn what_a_switch_sounds_like() {
    type Do = Box<dyn Fn(&Phone)>;
    let set = |on: bool, gain: f32, reverb: f32| -> Do { Box::new(move |p| p.deck.set_monitor(on, gain, reverb)) };
    let preset = |n: u32| -> Do { Box::new(move |p| p.deck.shared.monitor_preset.store(n, Relaxed)) };
    let tune = |on: bool, much: f32| -> Do { Box::new(move |p| p.deck.set_monitor_tuning(on, much)) };
    let style = |s: MonitorStyle| -> Do { Box::new(move |p| p.deck.set_monitor_style(s, 0.0)) };
    println!("{:<44} {:>9} {:>8} {:>7} {:>7} {:>13} {:>13}", "a held note at -20 dBFS", "click dB", "usual", "dip", "swell", "level dB", "delay ms");
    for tuned in [false, true] {
        let cases: Vec<(&str, f32, f32, u32, Do)> = vec![
            ("nothing", 1.0, 0.2, 2, Box::new(|_| ())),
            ("monitor off", 1.0, 0.2, 2, set(false, 1.0, 0.2)),
            ("microphone closed (in a deck)", 1.0, 0.2, 2, Box::new(|p| p.deck.shared.preview_muted.store(true, Relaxed))),
            ("volume 1 -> 1.1", 1.0, 0.0, 0, set(true, 1.1, 0.0)),
            ("volume 1 -> 2", 1.0, 0.0, 0, set(true, 2.0, 0.0)),
            ("volume 2 -> 0", 2.0, 0.0, 0, set(true, 0.0, 0.0)),
            ("reverb 0 -> 100 %", 1.0, 0.0, 2, set(true, 1.0, 1.0)),
            ("reverb 100 -> 0 %", 1.0, 1.0, 2, set(true, 1.0, 0.0)),
            ("dry -> KTV", 1.0, 0.2, 0, preset(1)),
            ("KTV -> distant", 1.0, 0.2, 1, preset(3)),
            ("ethereal -> dry", 1.0, 0.2, 4, preset(0)),
            ("live tuning on", 1.0, 0.0, 0, tune(true, 0.75)),
            ("live tuning off", 1.0, 0.0, 0, tune(false, 0.75)),
            ("strength 75 -> 5 %", 1.0, 0.0, 0, tune(true, 0.05)),
            ("natural -> tight", 1.0, 0.0, 0, style(MonitorStyle::Tight)),
            ("natural -> guide (none there)", 1.0, 0.0, 0, style(MonitorStyle::Guide)),
            ("seek", 1.0, 0.2, 2, Box::new(|p| p.deck.seek(12.0))),
            ("song held", 1.0, 0.2, 2, Box::new(|p| p.deck.pause())),
            ("a take begins", 1.0, 0.2, 2, Box::new(|p| p.begin_take())),
        ];
        println!("live tuning {}", if tuned { "on" } else { "off" });
        for (name, gain, reverb, first, then) in cases {
            let r = switched(|d| {
                d.set_monitor(true, gain, reverb);
                d.set_monitor_tuning(tuned, 0.75);
                d.install_monitor_keys(MonitorKeys::new(MonitorKey { mask: 0xab5, tuning: 0.3 }, Vec::new()));
                d.shared.monitor_preset.store(first, Relaxed);
            }, then);
            println!("{name:<44} {:>9.1} {:>8.1} {:>7.1} {:>7.1} {:>6.1}/{:<6.1} {:>6.1}/{:<6.1}", r.click, r.usual, r.dip, r.swell, r.before, r.after, r.late[0], r.late[1]);
        }
    }
}

/// Headphones laid beside the microphone after eight seconds of singing: how
/// long it is louder than -20 dBFS in the headphones in the next twenty.
/// `loud` is how much of the headphones the microphone hears at the pitch
/// the room likes best, `delay_ms` all of the way round.
fn laid_down(care: bool, preset: usize, level: f32, sung_db: f32, loud: f64, delay_ms: f64, hz: f64) -> (f64, f64, u32) {
    let mut fx = MonitorFx::new(RATE);
    fx.reset(preset, 0.2);
    fx.care(care);
    let voice = note(8.0, 220.0, 10f32.powf(sung_db / 20.0));
    let mut air = vec![0.0f64; (delay_ms / 1000.0 * RATE as f64) as usize];
    let w = std::f64::consts::TAU * hz / RATE as f64;
    let (alpha, cos) = (w.sin() / 4.0, w.cos());
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    let mut noise = 77u32;
    let mut out = Vec::new();
    for i in 0..voice.len() + RATE as usize * 20 {
        if i % BLOCK == 0 { fx.begin(preset); }
        let at = i % air.len();
        let x = if i >= voice.len() { air[at] } else { 0.0 };
        let y = (alpha * x - alpha * x2 + 2.0 * cos * y1 - (1.0 - alpha) * y2) / (1.0 + alpha);
        (x2, x1, y2, y1) = (x1, x, y1, y);
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        // Phrases of 1.6 s with breaths between them.
        let sings = i % (RATE as usize * 2) > RATE as usize * 2 / 5;
        let sung = if sings { voice.get(i).copied().unwrap_or(0.0) } else { 0.0 };
        let heard = (sung as f64 + 0.0003 * (noise as f64 / 2f64.powi(31) - 1.0) + loud * y).clamp(-1.0, 1.0) as f32;
        let (l, _) = fx.process(heard, 0.2, level);
        air[at] = l as f64;
        out.push(l);
    }
    let after = &out[voice.len()..];
    let loud: Vec<bool> = after.chunks(2400).map(|c| rms(c) > 0.1).collect();
    let (mut run, mut most) = (0, 0);
    for l in &loud { run = if *l { run + 1 } else { 0 }; most = most.max(run); }
    (most as f64 * 0.05, loud.iter().filter(|l| **l).count() as f64 * 0.05, fx.howls())
}

/// The compressor of the presets and the automatic level hold a howl just
/// below the limiter: it once stood there for good, never asked about.
#[test]
fn no_howl_stays_below_the_limiter() {
    for (preset, level, loud, delay, hz) in [(1, 1.0, 0.15, 40.0, 1000.0), (1, 1.0, 1.5, 25.0, 700.0), (1, 4.0, 0.07, 30.0, 900.0), (4, 2.0, 0.9, 35.0, 500.0)] {
        let (longest, all, stopped) = laid_down(true, preset, level, -38.0, loud, delay, hz);
        assert!(stopped > 0 && longest < 3.0 && all < 5.0, "{preset} {level} {loud}: {longest:.2} s on end, {all:.2} s of 20, stopped {stopped}");
    }
}

/// What is switched while somebody sings must not click.
#[test]
fn turning_the_voice_down_or_off_does_not_click() {
    for tuned in [false, true] {
        let first = |d: &Deck| { d.set_monitor(true, 1.0, 0.2); d.set_monitor_tuning(tuned, 0.75); };
        let cases: [(&str, Box<dyn Fn(&Phone)>); 4] = [
            ("off", Box::new(|p| p.deck.set_monitor(false, 1.0, 0.2))),
            ("closed", Box::new(|p| p.deck.shared.preview_muted.store(true, Relaxed))),
            ("louder", Box::new(|p| p.deck.set_monitor(true, 2.0, 0.2))),
            ("down to nothing", Box::new(|p| p.deck.set_monitor(true, 0.0, 0.2))),
        ];
        for (name, then) in cases {
            let r = switched(first, then);
            assert!(r.click < -60.0, "{name}, tuned {tuned}: {:.1} dB above 6 kHz, {:.1} as usual", r.click, r.usual);
            assert!(name == "louder" || r.after < -100.0, "{name}: {:.1} dB left", r.after);
        }
    }
}

/// `--ignored --nocapture howls_with_the_lift`
#[test]
#[ignore = "a measurement"]
fn howls_with_the_lift() {
    println!("{:<52} {:>22} {:>22}", "longest / all of 20 s louder than -20 dBFS, stopped", "without the lift", "with it");
    let mut worst = (0.0f64, 0.0f64);
    for preset in [0, 1, 4] {
        for level in [1.0, 2.0, 4.0] {
            for (loud, delay, hz) in [(0.07, 30.0, 900.0), (0.15, 40.0, 1000.0), (0.35, 60.0, 2400.0), (0.6, 45.0, 1500.0), (0.9, 35.0, 500.0), (1.5, 25.0, 700.0), (3.0, 34.0, 3100.0)] {
                let [a, b] = [false, true].map(|care| laid_down(care, preset, level, -38.0, loud, delay, hz));
                worst = (worst.0.max(b.0), worst.1.max(b.1));
                println!("{:<9} volume {level:.0}  back {loud:<5} {delay} ms {hz:>5} Hz {:>19.2} {:>5.2} {:>3} {:>13.2} {:>5.2} {:>3}", MONITOR_PRESETS[preset].key, a.0, a.1, a.2, b.0, b.1, b.2);
            }
        }
    }
    println!("worst with the lift {worst:?}");
}

/// `VOICES` (mono 48 kHz f32, comma) at `AT` dBFS through the effects.
#[test]
#[ignore = "a measurement"]
fn voices_through_the_guard() {
    for f in std::env::var("VOICES").unwrap().split(',') {
        let x: Vec<f32> = std::fs::read(f).unwrap().chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let loud = rms(&x);
        for (preset, level, at) in [(0, 1.0, -30.0), (1, 1.0, -30.0), (1, 4.0, -20.0), (1, 1.0, -14.0), (3, 2.0, -26.0), (4, 1.0, -30.0), (4, 4.0, -20.0)] {
            let mut fx = MonitorFx::new(RATE);
            fx.reset(preset, 0.4);
            fx.care(true);
            let g = 10f32.powf(at / 20.0) / loud;
            let (mut asked, mut low) = (0, false);
            for (i, v) in x.iter().enumerate() {
                if i % BLOCK == 0 { fx.begin(preset); }
                fx.process(v * g, 0.4, level);
                let now = fx.guarded();
                if now && !low { asked += 1; }
                low = now;
            }
            println!("V {} {} volume {level} at {at}: asked {asked} times in {} s, howls {}", f.rsplit('/').next().unwrap(), MONITOR_PRESETS[preset].key, x.len() / RATE as usize, fx.howls());
        }
    }
}
