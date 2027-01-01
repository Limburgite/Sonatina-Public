//! A pretend computer in virtual time: two streams, a microphone of several
//! channels, the way through the air and whatever the drivers add. Around it
//! runs the real monitoring code. No device is touched.
use super::judge::Kept;
use super::run::{collect, examine, Facts, Fail, Rig, Stage};
use super::*;
use crate::deck::voice::{Pace, VoiceOut};
use crate::deck::wasapi::RenderQueue;
use crate::deck::{MonitorOut, AudioConfig, Shared};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const RATE: usize = 48_000;
const MS: usize = RATE / 1000;

/// What a driver does to its stream.
#[derive(Clone, Copy, Debug)]
enum Does {
    /// Passes what has the pitch of a voice, nothing else; looks ahead for
    /// 20 ms and lets go within 150.
    SpeechOnly,
    /// A room: this level against the sound, down by 60 dB in this time (s).
    Room(f32, f32),
    /// Once more after so many ms.
    Again(usize, f32),
    Late(usize),
}

struct Effects { does: Vec<Does>, lines: Vec<Vec<f32>>, at: usize, gain: f32 }
const LINE: usize = RATE / 2;
impl Effects {
    fn new(does: &[Does]) -> Self {
        Effects { does: does.to_vec(), lines: does.iter().flat_map(|_| std::iter::repeat_n(vec![0.0; LINE], 5)).collect(), at: 0, gain: 0.0 }
    }
    fn next(&mut self, mut x: f32) -> f32 {
        let at = self.at;
        self.at += 1;
        let ago = |n: usize| (at + LINE * 4 - n) % LINE;
        for (n, does) in self.does.iter().enumerate() {
            let lines = &mut self.lines[n * 5..n * 5 + 5];
            lines[0][at % LINE] = x;
            x = match *does {
                Does::Late(ms) => lines[0][ago(ms * MS)],
                Does::Again(ms, level) => x + level * lines[0][ago(ms * MS)],
                Does::Room(level, secs) => x + level * [29.7f32, 37.1, 41.1, 43.7].iter().zip(&mut lines[1..]).map(|(ms, line)| {
                    let y = x + 10f32.powf(-3.0 * ms / 1000.0 / secs) * line[ago((ms * MS as f32) as usize)];
                    line[at % LINE] = y;
                    0.25 * line[ago((ms * MS as f32) as usize)]
                }).sum::<f32>(),
                Does::SpeechOnly => {
                    if at % (5 * MS) == 0 {
                        // A voice repeats itself between 70 and 400 times a second.
                        let past: Vec<f32> = (0..35 * MS).step_by(4).map(|n| lines[0][ago(n)]).collect();
                        let (span, power) = (20 * MS / 4, |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>());
                        let alike = (30..170).map(|lag| {
                            let (a, b) = (&past[..span], &past[lag..(lag + span).min(past.len())]);
                            a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>() / (power(&a[..b.len()]) * power(b)).sqrt().max(1e-9)
                        }).fold(0.0f32, f32::max);
                        let there = alike > 0.75 && power(&past[..span]) / span as f32 > 1e-8;
                        self.gain = if there { 1.0 } else { (self.gain - 5.0 / 150.0).max(0.003) };
                    }
                    self.gain * lines[0][ago(20 * MS)]
                }
            };
        }
        x
    }
}

/// One way through the pretend computer.
#[derive(Clone)]
struct World {
    /// Frames of a microphone packet and of an output block, and where in
    /// the output's period a packet arrives.
    packet: usize, block: usize, phase: f64,
    /// Samples the drivers hold: behind the engine, and before a packet.
    out: usize, mic: usize,
    /// Level and lateness (samples) of each microphone channel.
    channels: Vec<(f32, usize)>,
    voice_does: Vec<Does>, mic_does: Vec<Does>,
    own: bool, noise: f32,
}
impl Default for World {
    fn default() -> Self {
        World { packet: 480, block: 480, phase: 0.4, out: 15 * MS, mic: 3 * MS, channels: vec![(0.4, 0), (0.4, 0)], voice_does: vec![], mic_does: vec![], own: true, noise: 0.0001 }
    }
}

struct Mic { ready: usize, packets: usize, left: Vec<Effects>, air: Vec<f32>, dice: u32 }

/// Let it run until `enough`; hands back what was heard at the ear, sample by
/// sample. `sung`: what a singer sings into the microphone, and from when.
fn play(w: &World, stage: Stage, sung: &[f32], from: usize, enough: &dyn Fn(&Shared, f64) -> bool) -> Vec<f32> {
    let Stage { shared, mut microphone } = stage;
    let period = w.block as f64 / RATE as f64;
    let ticks = |t: f64| (t * 1e7 + 1e7) as u64;
    let mut ear = vec![0.0f32; w.out];
    let mut mic = Mic { ready: 0, packets: 0, left: w.channels.iter().map(|_| Effects::new(&w.mic_does)).collect(), air: vec![], dice: 1 };
    let first = w.phase * period;
    let due = |packets: usize| first + (packets * w.packet + w.mic) as f64 / RATE as f64;
    let mut deliver = |ear: &[f32], until: f64, mic: &mut Mic| {
        while due(mic.packets) <= until {
            let mut data = vec![0.0f32; w.packet * w.channels.len()];
            for frame in data.chunks_exact_mut(w.channels.len()) {
                mic.dice = mic.dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let hiss = w.noise * 1.73 * (mic.dice as f32 / u32::MAX as f32 * 2.0 - 1.0);
                let song = mic.ready.checked_sub(from).and_then(|n| sung.get(n)).copied().unwrap_or(0.0);
                mic.air.push(if sung.is_empty() { ear.get(mic.ready).copied().unwrap_or(0.0) } else { song });
                for ((y, (level, late)), does) in frame.iter_mut().zip(&w.channels).zip(&mut mic.left) {
                    let x = mic.ready.checked_sub(*late).map_or(0.0, |n| mic.air[n]);
                    *y = does.next(level * x + hiss);
                }
                mic.ready += 1;
            }
            shared.set_test_clock(due(mic.packets));
            shared.in_latency_us.store((w.packet * 1_000_000 / RATE) as u64, Relaxed);
            microphone.hear(&mut data, w.channels.len());
            mic.packets += 1;
        }
    };
    let mut does = Effects::new(&w.voice_does);
    let (mut music, mut data) = (MonitorOut::new(RATE as u32), vec![0.0f32; w.block * 8]);
    let mut out = VoiceOut::new(shared.clone());
    let mut pace = Pace::new(RATE as u32, w.block as u32, w.block as u32 * 3);
    pace.wrote(w.block as u32);
    let mut voiced: VecDeque<f32> = std::iter::repeat_n(0.0, w.block).collect();
    if w.own { out.take_over(); }
    for k in 0.. {
        let t = k as f64 * period;
        if enough(&shared, t) || t > 30.0 { break; }
        // The engine takes a block, which is heard after what the driver holds.
        for _ in 0..w.block { ear.push(does.next(voiced.pop_front().unwrap_or(0.0))); }
        let mut now = t + 0.0001;
        deliver(&ear, now, &mut mic);
        shared.set_test_clock(now);
        if !w.own {
            // An exclusive stream wants its whole buffer at every event.
            let n = RenderQueue::default().request(RATE as u32, w.block as u32, w.block as u32, None).0 as usize;
            shared.render(&mut data[..n * 2], 2, &mut music);
            voiced.extend(data[..n * 2].iter().step_by(2));
            continue;
        }
        let turn = pace.turn(ticks(now), voiced.len() as u32);
        let n = turn.frames as usize;
        if n == 0 { continue; }
        out.turn(n, turn.lost as usize, turn.until.saturating_sub(ticks(now)) / 10);
        while !out.enough(n) && ticks(now) < turn.until {
            now = due(mic.packets).min((turn.until - 10_000_000) as f64 / 1e7 + 1e-7);
            deliver(&ear, now, &mut mic);
            shared.set_test_clock(now);
        }
        out.render(&mut data[..n * 2], 2, turn.heard.saturating_sub(ticks(now)) / 10);
        voiced.extend(data[..n * 2].iter().step_by(2));
        pace.wrote(turn.frames);
    }
    ear
}

/// The way the pretend devices answer each config; none: refused.
struct Computer(Box<dyn Fn(&AudioConfig) -> Option<World> + Send>, usize);
impl Rig for Computer {
    fn run(&mut self, config: &AudioConfig, quit: &AtomicBool) -> Result<(Kept, Facts), Fail> {
        self.1 += 1;
        let w = (self.0)(config).ok_or_else(|| Fail::Refused("not offered".into()))?;
        let stage = Stage::new(RATE as u32, RATE as u32, true);
        let shared = stage.shared.clone();
        play(&w, stage, &[], 0, &|s, t| {
            let Some(tester) = s.tester.get() else { return true };
            if quit.load(Acquire) { tester.stop(); }
            if t > 1.0 { tester.go(); }
            tester.state() >= DONE
        });
        let waiting_ms = shared.queue_us.load(Relaxed) as f32 / 1000.0;
        Ok((collect(&shared, (RATE as u32, RATE as u32))?, Facts { waiting_ms, reported_ms: shared.monitor_reported_ms() as f32, frames: (w.packet as u32, w.block as u32), own_stream: w.own, mic_effects: vec![], out_effects: vec![] }))
    }
}

/// How long a sung word really takes to the ear, found without the tester.
fn truth(w: &World) -> f32 {
    let (stage, sung) = (Stage::new(RATE as u32, RATE as u32, false), word(RATE as u32));
    let ear = play(w, stage, &sung.iter().map(|x| x * 3.0).collect::<Vec<_>>(), RATE, &|_, t| t > 2.0);
    let h = ams_dsp::response::response(&ear[RATE..], &sung, RATE as u32, 150.0, 5500.0);
    let at = h.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap().0;
    at as f32 / MS as f32
}

fn measure(w: &World) -> Result<Route, Skip> {
    let w = w.clone();
    let mut computer = Computer(Box::new(move |_| Some(w.clone())), 0);
    let Ok(mut check) = examine(&mut computer, &[AudioConfig::default()], RATE as u32, &AtomicBool::new(false), &AtomicU32::new(0)) else { panic!("broke off") };
    check.ways.remove(0).result
}

mod tests {
    use super::*;

    #[test]
    fn the_whole_delay_is_found_to_half_a_millisecond_on_every_kind_of_way() {
        for (name, w) in [
            ("10 ms shared", World::default()),
            ("another phase", World { phase: 0.9, ..World::default() }),
            ("slow drivers", World { out: 60 * MS, mic: 25 * MS, ..World::default() }),
            ("exclusive microphone", World { packet: 144, mic: 0, ..World::default() }),
            ("both exclusive, 3 ms", World { packet: 144, block: 144, own: false, out: 0, mic: 0, ..World::default() }),
            ("both exclusive, 10 ms", World { own: false, out: 0, mic: 0, ..World::default() }),
            ("noise reduction", World { mic_does: vec![Does::SpeechOnly], ..World::default() }),
        ] {
            let (found, true_ms) = (measure(&w).unwrap_or_else(|e| panic!("{name}: {e:?}")), truth(&w));
            println!("{name}: {:.2} ms, really {true_ms:.2}, {:.2} by the drivers' own figures; level {:.1} dB, trail {:.0} ms {:?} {:?}", found.delay_ms, found.reported_ms, found.level_db, found.trail_ms, found.tail, found.repeats);
            assert!((found.delay_ms - true_ms).abs() < 0.5, "{name}: {} instead of {true_ms}", found.delay_ms);
            // These drivers keep to themselves what they add.
            assert!(found.reported_ms >= found.waiting_ms && found.reported_ms < found.delay_ms, "{name}: {} reported", found.reported_ms);
        }
    }

    /// `x` on its way through a driver.
    fn through(does: &[Does], x: &[f32]) -> Vec<f32> { let mut e = Effects::new(does); x.iter().map(|x| e.next(*x)).collect() }

    #[test]
    fn a_speech_noise_reduction_swallows_the_old_sweeps_and_lets_the_word_pass() {
        use crate::deck::probe::{measure, signal};
        let sweeps: Vec<f32> = (0..RATE).map(|n| signal(n as f64 / RATE as f64 - 0.05)).collect();
        assert!(measure(&sweeps, RATE as u32, 0.0).is_some());
        assert!(measure(&through(&[Does::SpeechOnly], &sweeps), RATE as u32, 0.0).is_none());
        let found = super::measure(&World { mic_does: vec![Does::SpeechOnly], ..World::default() }).unwrap();
        assert!(found.level_db > -20.0 && found.trail_db() < -40.0);
        // No louder than they were, and as short as can be.
        let peak = |x: &[f32]| x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak(&word(RATE as u32)) <= 0.032001 && peak(&sweeps) > 0.031);
    }

    #[test]
    fn a_trail_and_a_repetition_are_told_apart_and_measured() {
        let clean = measure(&World::default()).unwrap();
        assert!(clean.trail_db() < -60.0 && clean.trail_ms <= 10.0 && clean.repeats.is_empty(), "{clean:?}");
        // The same room in numbers: the word through it, against its end.
        for (level, secs) in [(1.0, 0.8), (0.5, 0.4)] {
            let mut x: Vec<f32> = word(RATE as u32);
            let end = x.len();
            x.resize(end + RATE / 2, 0.0);
            let y = through(&[Does::Room(level, secs)], &x);
            let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
            let due = [50, 100, 200, 400].map(|ms| 20.0 * (rms(&y[end + ms * MS..end + (ms + 20) * MS]) / rms(&y[..end])).log10());
            for (voice_does, mic_does) in [(vec![Does::Room(level, secs)], vec![]), (vec![], vec![Does::Room(level, secs)])] {
                let found = measure(&World { voice_does, mic_does, ..World::default() }).unwrap();
                println!("room {level} {secs} s: {:?}, really {due:.1?}; {:.0} ms, repeats {:?}", found.tail, found.trail_ms, found.repeats);
                for ((db, noise), due) in found.tail.into_iter().zip(due) { assert!((db - due).abs() < 2.5 || noise && due < db, "{db} instead of {due}"); }
                assert!(found.trail_db() > -20.0 && found.trail_ms >= 100.0);
            }
        }
        for ms in [12usize, 45, 180] {
            let found = measure(&World { voice_does: vec![Does::Again(ms, 0.3)], ..World::default() }).unwrap();
            println!("again after {ms} ms: {:?} tail {:?}", found.repeats, found.tail);
            let (at, db) = found.repeats[0];
            assert!((at - ms as f32).abs() < 0.1 && (db + 10.5).abs() < 1.5 && found.repeats.len() == 1, "{:?}", found.repeats);
        }
    }

    #[test]
    fn a_trail_is_found_below_the_noise_of_the_room() {
        // The word comes back only about 10 dB above the noise.
        let w = |does| World { voice_does: does, noise: 0.0012, ..World::default() };
        let (clean, trailing) = (measure(&w(vec![])).unwrap(), measure(&w(vec![Does::Room(0.5, 0.8)])).unwrap());
        println!("clean {:?}\ntrailing {:?}", clean.tail, trailing.tail);
        assert!((clean.delay_ms - 25.62).abs() < 0.1 && (trailing.delay_ms - 25.62).abs() < 0.1);
        assert!(clean.tail[1..].iter().all(|t| t.1 && t.0 < -20.0) && !trailing.tail[1].1 && trailing.trail_db() > clean.tail[1].0);
    }

    /// What was asked after the user heard words trail: with "dry", no
    /// reverb and no tuning the program itself adds nothing at all, neither a
    /// trail nor a second voice, at the usual level and at the highest.
    #[test]
    fn the_program_itself_lets_a_word_end_where_it_ends_and_plays_it_once() {
        let sung: Vec<f32> = word(RATE as u32).iter().map(|x| x * 8.0).collect();
        for (own, block) in [(true, 480), (false, 480), (false, 144)] {
            for gain in [1.0f32, 4.0] {
                let w = World { own, block, packet: block, channels: vec![(1.0, 0), (1.0, 0)], noise: 0.0, ..World::default() };
                let stage = Stage::new(RATE as u32, RATE as u32, false);
                stage.shared.monitor_gain.store(gain.to_bits(), Relaxed);
                let ear = play(&w, stage, &sung, RATE, &|_, t| t > 3.0);
                let at = (RATE as f32 + truth(&w) * MS as f32) as usize;
                let (word, rest) = (&ear[at..at + sung.len()], &ear[at + sung.len() + 2 * MS..]);
                assert!(rest.len() > RATE && rest.iter().all(|x| *x == 0.0), "{own} {block} {gain}: something follows");
                assert!(ear[..at - 2 * MS].iter().all(|x| *x == 0.0), "{own} {block} {gain}: something comes before");
                // One voice: what was sung, but for a fraction of a sample.
                if gain == 1.0 {
                    let off = word.iter().zip(&sung).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                    let power = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>();
                    assert!(off < 0.08 && (power(word) / power(&sung) - 1.0).abs() < 0.02, "{own} {block}: {off}");
                }
            }
        }
    }

    #[test]
    fn every_channel_is_measured_for_itself() {
        let w = World { channels: vec![(0.1, 0), (-0.4, 12), (0.0, 0)], ..World::default() };
        let found = measure(&w).unwrap();
        println!("{:?}", found.channels);
        let [a, b, c] = found.channels[..] else { panic!() };
        assert!(!b.inverted && b.late_ms == 0.0 && a.inverted && (a.late_ms + 0.25).abs() < 0.03);
        assert!((b.level_db.unwrap() - a.level_db.unwrap() - 12.0).abs() < 1.0 && c.level_db.is_none());
        // The voice that is monitored survives them.
        assert!(found.level_db > -10.0, "{}", found.level_db);
    }

    #[test]
    fn the_check_passes_over_what_is_refused_and_finds_the_good_way() {
        let mut computer = Computer(Box::new(|c| Some(match (c.driver, c.way) {
            // As on the computer this was made for: a noise reduction, and a
            // room added in the headphones, on everything that is processed.
            (0, 0) => World { mic_does: vec![Does::SpeechOnly, Does::Late(20)], voice_does: vec![Does::Room(0.6, 0.7), Does::Late(10)], ..World::default() },
            (0, 1) => World { voice_does: vec![Does::Room(0.6, 0.7), Does::Late(10)], ..World::default() },
            (0, 2) => World::default(),
            (0, 3) => return None,
            // Alone the microphone is nearly silent there.
            (2, _) => World { packet: 144, block: 144, own: false, out: 0, mic: 0, channels: vec![(0.01, 0), (0.01, 0)], noise: 0.00001, ..World::default() },
            _ => World { channels: vec![(0.0, 0)], ..World::default() },
        })), 0);
        let all = super::super::run::ways(&AudioConfig::default());
        assert_eq!(all.iter().map(|c| (c.driver, c.way)).collect::<Vec<_>>(), [(0, 0), (0, 1), (0, 2), (0, 3), (0, 4), (2, 0)]);
        let Ok(check) = examine(&mut computer, &all, RATE as u32, &AtomicBool::new(false), &AtomicU32::new(0)) else { panic!() };
        println!("{}", check.report());
        assert_eq!(check.best().map(|w| (w.config.driver, w.config.way)), Some((0, 2)));
        assert_eq!((&check.ways[3].result, &check.ways[4].result), (&Err(Skip::Refused("not offered".into())), &Err(Skip::NotHeard)));
        assert!(check.today().unwrap().route().unwrap().trail_db() > -20.0);
    }

    #[test]
    fn it_is_silent_at_once_when_stopped_or_when_the_microphone_gets_loud() {
        let t = Tester::new(RATE as u32, RATE as u32);
        let play = |n: usize| { let mut turn = t.block(); (0..n).map(|_| turn.swap(0.0).abs()).fold(0.0f32, f32::max) };
        assert_eq!(play(480), 0.0, "nothing before it is told to");
        t.go();
        play((BEFORE * RATE as f64) as usize);
        assert!(play(4800) > 0.02);
        t.hear(&[0.01; 960], 2);
        assert!(play(480) > 0.0);
        t.hear(&[0.8; 960], 2);
        assert_eq!((play(4800), t.state()), (0.0, LOUD));
        // Growing, but not that loud yet.
        let t = Tester::new(RATE as u32, RATE as u32);
        t.go();
        for _ in 0..60 { t.hear(&[0.005; 480], 1); }
        assert_eq!(t.state(), PLAYS);
        for _ in 0..12 { t.hear(&[0.1; 480], 1); }
        assert_eq!(t.state(), LOUD);
        // The wish to stop ends the whole check, and nothing further is opened.
        let mut computer = Computer(Box::new(|_| Some(World::default())), 0);
        let quit = AtomicBool::new(true);
        let ways = [AudioConfig::default(), AudioConfig::default()];
        assert!(matches!(examine(&mut computer, &ways, RATE as u32, &quit, &AtomicU32::new(0)), Err(Fail::Stopped)));
        let mut loud = Computer(Box::new(|_| Some(World { channels: vec![(60.0, 0)], ..World::default() })), 0);
        assert!(matches!(examine(&mut loud, &ways, RATE as u32, &AtomicBool::new(false), &AtomicU32::new(0)), Err(Fail::Loud)));
        assert_eq!((computer.1, loud.1), (0, 1));
    }

    #[test]
    fn the_devices_are_put_back_whatever_becomes_of_the_check() {
        use super::super::{run::{once_more, Running}, CheckState};
        let before = AudioConfig { driver: 1, frames: 480, way: 1, ..Default::default() };
        let file = std::env::temp_dir().join(format!("sonatina-check-{}.txt", std::process::id()));
        let run = |world: fn(&AudioConfig) -> Option<World>, stop: bool, works: bool| {
            let mut r = Running::start(Box::new(Computer(Box::new(world), 0)), vec![AudioConfig::default()], RATE as u32, Some(file.clone())).unwrap();
            (r.before, r.had_mic) = (Some(before.clone()), true);
            if stop { r.quit.store(true, Relaxed); }
            let mut back = Vec::new();
            let state = r.end(|config, mic| { back.push((config, mic)); if works { Ok(()) } else { Err(ams_core::Error::Device("gone".into())) } });
            assert_eq!(back, [(before.clone(), true)]);
            state
        };
        let CheckState::Done { check, report } = run(|_| Some(World::default()), false, true) else { panic!() };
        assert!(check.ways[0].result.is_ok() && report.as_deref() == Some(&*file));
        assert!(std::fs::read_to_string(&file).unwrap().contains("delay 25.6 ms"));
        let _ = std::fs::remove_file(&file);
        assert_eq!(run(|_| Some(World { channels: vec![(60.0, 0)], ..World::default() }), false, true), CheckState::Loud);
        assert!(matches!(run(|_| panic!("a driver"), false, true), CheckState::Failed(_)));
        assert_eq!(run(|_| None, false, false), CheckState::Failed(ams_core::Error::Device("gone".into()).to_string()));
        assert_eq!(run(|_| None, true, true), CheckState::Idle);
        let _ = std::fs::remove_file(&file);
        // The device itself several times, and at last in the compatibility mode.
        let last = AudioConfig { driver: 4, ..Default::default() };
        let mut tried = Vec::new();
        assert!(once_more(&[&before, &before, &last], |c| { tried.push(c.driver); if c.driver == 4 { Ok(()) } else { Err(ams_core::Error::Device("busy".into())) } }).is_ok());
        assert_eq!(tried, [1, 1, 4]);
    }
}
