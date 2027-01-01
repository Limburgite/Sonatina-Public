//! Takes through the whole live chain (microphone callback, worker, output
//! callback) with no audio device, for a script to judge what is heard.
//! Ignored; needs `AMS_LIVE`, a file with one run per line, tab-separated:
//! take, guide or "-", guide offset in seconds, style, strength, delay mode
//! (live, mid, hq, near as on a phone), scale mask, input block, output block, worker delay in
//! frames, result, and the song's key as mask:tuning or "-". Takes are mono
//! 48 kHz f32, guides pairs of f32 (MIDI note, confidence) every 10 ms,
//! results mono 48 kHz i16. With `AMS_LIVE_APART` the voice is heard on its
//! own output stream, as on shared devices, instead of the music's.
use super::voice::VoiceOut;
use super::*;
use ams_dsp::pitch::{midi_to_hz, PitchTrack};
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

const RATE: u32 = 48_000;

struct Run<'a> {
    take: &'a str,
    guide: &'a str,
    offset: f64,
    style: u32,
    strength: f32,
    options: MonitorOptions,
    input: usize,
    output: usize,
    worker: usize,
    out: &'a str,
    key: Option<MonitorKey>,
    /// Heard on the voice's own stream (see [`voice`]).
    apart: bool,
    near: bool,
}

impl<'a> Run<'a> {
    fn parse(line: &'a str) -> Self {
        let f: Vec<&str> = line.split('\t').collect();
        assert_eq!(f.len(), 12, "{line}");
        let mask = f[6].parse().unwrap();
        let options = MonitorOptions { mask, live: f[5] == "live", quality: f[5] == "hq", ..Default::default() };
        Run {
            take: f[0], guide: f[1], offset: f[2].parse().unwrap(), style: f[3].parse().unwrap(), strength: f[4].parse().unwrap(),
            options, input: f[7].parse().unwrap(), output: f[8].parse().unwrap(), worker: f[9].parse().unwrap(), out: f[10],
            key: f[11].split_once(':').map(|(mask, tuning)| MonitorKey { mask: mask.parse().unwrap(), tuning: tuning.parse().unwrap() }),
            apart: std::env::var_os("AMS_LIVE_APART").is_some(),
            near: f[5] == "near",
        }
    }
}

fn floats(path: &str) -> Vec<f32> {
    std::fs::read(path).unwrap().chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

/// The time of each call, in microseconds.
#[derive(Default)]
struct Cost(Vec<f32>);
impl Cost {
    fn add(&mut self, from: Instant) {
        self.0.push(from.elapsed().as_nanos() as f32 / 1000.0);
    }
    /// Mean, worst, middle and the slowest in a hundred: on a busy computer
    /// the first two tell of the others at work.
    fn told(&mut self) -> [String; 2] {
        self.0.sort_by(f32::total_cmp);
        let at = |share: f32| self.0[((self.0.len() - 1) as f32 * share) as usize];
        [format!("{:.2}\t{:.1}", self.0.iter().sum::<f32>() / self.0.len() as f32, at(1.0)), format!("{:.2}\t{:.2}", at(0.5), at(0.99))]
    }
}

/// What the headphones get for `voice`, and the time of both callbacks' work.
fn heard(voice: &[f32], run: &Run, guide: Option<&PitchTrack>, strength: f32) -> (Vec<f32>, Cost, Cost, usize) {
    let silence = DeckTrack { name: String::new(), samples: Arc::new(vec![0.0; (voice.len() + RATE as usize) * 2]), gain: 1.0 };
    let shared = Arc::new(Shared::new(vec![silence], RATE));
    let (mut mic, feed) = RingBuffer::<f32>::new(RATE as usize / 2);
    *shared.monitor_feed.lock().unwrap() = Some((feed, RATE));
    shared.monitor_generation.fetch_add(1, Relaxed);
    shared.monitor_on.store(true, Relaxed);
    shared.monitor_preset.store(0, Relaxed);
    let mut monitor = MonitorOut::new(RATE);
    let (mut ring, reader) = RingBuffer::<f32>::new(1 << 16);
    let (tx, pitches) = channel();
    let mut capture = Capture::new(shared.clone(), reader, RATE, Arc::new(Mutex::new(Vec::new())), tx).unwrap();
    if let Some(track) = guide { shared.monitor_guide.get_or_init(|| live_tune::Guide::from_track(track, 0)); }
    if let Some(key) = run.key { shared.monitor_key.get_or_init(|| super::live_tune::MonitorKeys::new(key, Vec::new())); }
    shared.monitor_style.store(run.style, Relaxed);
    shared.hand_held.store(run.near, Relaxed);
    shared.options.store(run.options.pack(), Relaxed);
    shared.monitor_tune.store(strength.to_bits(), Relaxed);
    shared.take_generation.fetch_add(1, Relaxed);
    shared.playing.store(true, Relaxed);
    shared.recording.store(true, Relaxed);
    let (mut render, mut work) = (Cost::default(), Cost::default());
    let (mut lag, mut calls) = (0.0, 0);
    let mut block = vec![0.0f32; run.output * 2];
    let mut out = Vec::with_capacity(voice.len() + run.output);
    let mut own = run.apart.then(|| VoiceOut::new(shared.clone()));
    if let Some(own) = &mut own { own.take_over(); }
    // The two devices call independently: the output half a block later.
    let (mut next_in, mut next_work, mut next_out) = (run.input, usize::MAX, run.output + run.output / 2);
    // The voice's own stream waits for the microphone until `due`, which is
    // 1.5 ms before the engine comes again (see `Pace`).
    let patience = run.output - (RATE as usize * 3 / 2000).min(run.output * 9 / 20);
    let (mut now, mut due) = (0, usize::MAX);
    while next_in <= voice.len() {
        if due != usize::MAX && own.as_ref().is_some_and(|own| own.enough(run.output)) { due = now; }
        now = next_in.min(next_work).min(next_out).min(due);
        shared.set_test_clock(now as f64 / RATE as f64);
        if now == due {
            let from = Instant::now();
            own.as_mut().unwrap().render(&mut block, 2, 0);
            render.add(from);
            out.extend(block.iter().step_by(2));
            due = usize::MAX;
        } else if now == next_in {
            shared.capture(&voice[now - run.input..now], 1, &mut ring, &mut mic);
            next_work = next_work.min(now + run.worker);
            next_in += run.input;
        } else if now == next_work {
            let from = Instant::now();
            while capture.step() {}
            work.add(from);
            while pitches.try_recv().is_ok() {}
            next_work = usize::MAX;
        } else {
            let from = Instant::now();
            // The judge compares levels.
            monitor.fx.care(false);
            shared.render(&mut block, 2, &mut monitor);
            if let Some(own) = &mut own {
                assert!(block.iter().all(|x| *x == 0.0), "the voice is in the music's stream as well");
                own.turn(run.output, 0, patience as u64 * 1_000_000 / RATE as u64);
                due = now + patience;
            } else {
                render.add(from);
                out.extend(block.iter().step_by(2));
            }
            next_out += run.output;
            (lag, calls) = (lag + monitor.tuner.lag(), calls + 1);
        }
    }
    let own = if strength <= 0.0 { 0.0 } else if run.near { lag / calls.max(1) as f64 } else { run.options.delay() };
    (out, render, work, (own * RATE as f64).ceil() as usize)
}

/// Frames between a sample's arrival and its being heard, correction off.
fn queue(run: &Run) -> usize {
    let mut click = vec![0.0f32; 2 * RATE as usize];
    click[RATE as usize] = 0.5;
    let (out, ..) = heard(&click, run, None, 0.0);
    out.iter().enumerate().max_by(|a, b| a.1.abs().total_cmp(&b.1.abs())).unwrap().0 - RATE as usize
}

#[test]
#[ignore = "a benchmark: needs AMS_LIVE"]
fn live_takes() {
    let jobs = std::fs::read_to_string(std::env::var_os("AMS_LIVE").expect("AMS_LIVE")).unwrap();
    let runs: Vec<Run> = jobs.lines().filter(|l| !l.is_empty()).map(Run::parse).collect();
    let threads = std::env::var("AMS_LIVE_THREADS").ok().and_then(|n| n.parse().ok()).unwrap_or(4usize);
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| while let Some(run) = runs.get(next.fetch_add(1, Relaxed)) {
                let guide = (run.guide != "-").then(|| {
                    let (midi, confidence) = floats(run.guide).chunks_exact(2).map(|p| (p[0], p[1])).unzip();
                    PitchTrack { hop_secs: HOP_SECS, offset_secs: run.offset, midi, confidence }
                });
                let (out, mut render, mut work, own) = heard(&floats(run.take), run, guide.as_ref(), run.strength);
                let bytes: Vec<u8> = out.iter().flat_map(|x| ((x.clamp(-1.0, 1.0) * 32_767.0).round() as i16).to_le_bytes()).collect();
                std::fs::write(run.out, bytes).unwrap();
                let ([render, r], [work, w]) = (render.told(), work.told());
                println!("RUN\t{}\t{}\t{own}\t{render}\t{work}\t{r}\t{w}", run.out, queue(run));
            });
        }
    });
}

/// The slowest block of a run with other work on the computer left out: each
/// block's fastest time in nine goes. Same input as `live_takes`.
#[test]
#[ignore = "a benchmark: needs AMS_LIVE"]
fn live_block_costs() {
    let jobs = std::fs::read_to_string(std::env::var_os("AMS_LIVE").expect("AMS_LIVE")).unwrap();
    for run in jobs.lines().filter(|l| !l.is_empty()).map(Run::parse) {
        let guide = (run.guide != "-").then(|| {
            let (midi, confidence) = floats(run.guide).chunks_exact(2).map(|p| (p[0], p[1])).unzip();
            PitchTrack { hop_secs: HOP_SECS, offset_secs: run.offset, midi, confidence }
        });
        let voice = floats(run.take);
        let mut best: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        for _ in 0..9 {
            let (_, render, work, _) = heard(&voice, &run, guide.as_ref(), run.strength);
            for (best, now) in best.iter_mut().zip([render.0, work.0]) {
                if best.is_empty() { *best = now; } else { best.iter_mut().zip(now).for_each(|(b, n)| *b = b.min(n)); }
            }
        }
        for (name, best) in ["output callback", "worker step"].iter().zip(&mut best) {
            best.sort_by(f32::total_cmp);
            let at = |share: f32| best[((best.len() - 1) as f32 * share) as usize];
            println!("BLOCK\t{}\t{}\t{:?}\t{name}\tmiddle {:.1}\t99% {:.1}\tworst {:.1} us of {:.0}", run.input, run.output, run.options.delay(), at(0.5), at(0.99), at(1.0), run.output as f32 * 1e6 / RATE as f32);
        }
    }
}

/// A tune sung `off` semitones off, through the whole chain: cents from the
/// notes meant in the last four, for the middle and for the worst hop.
fn sung_off(off: f32, style: MonitorStyle, with_guide: bool, apart: bool, near: bool) -> (f32, f32) {
    const TUNE: [f32; 12] = [57.0, 59.0, 60.0, 64.0, 62.0, 60.0, 59.0, 55.0, 57.0, 60.0, 62.0, 57.0];
    let mut turn = 0.0f32;
    let voice: Vec<f32> = (0..TUNE.len() * RATE as usize / 2).map(|i| {
        turn = (turn + midi_to_hz(TUNE[i * 2 / RATE as usize] + off) / RATE as f32) % 1.0;
        0.15 * (1..=6).map(|h| (std::f32::consts::TAU * turn * h as f32).sin() / h as f32).sum::<f32>()
    }).collect();
    let midi: Vec<f32> = (0..TUNE.len() * 50).map(|i| TUNE[i / 50]).collect();
    let track = PitchTrack { hop_secs: HOP_SECS, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi };
    let run = Run {
        take: "", guide: "", offset: 0.0, style: style as u32, strength: 1.0, options: MonitorOptions::default(), input: 480, output: 480, worker: 48, out: "",
        key: (!with_guide).then_some(MonitorKey { mask: 0xab5, tuning: 0.0 }), apart, near,
    };
    let (out, ..) = heard(&voice, &run, with_guide.then_some(&track), 1.0);
    let heard = ams_dsp::pitch::track_pitch(&out, RATE, HOP_SECS).unwrap();
    let mut errors: Vec<f32> = heard.midi.iter().enumerate().filter_map(|(i, m)| {
        let at = (heard.offset_secs + i as f64 * heard.hop_secs - 0.0215) / 0.5;
        (at >= 8.0 && (0.2..0.9).contains(&at.fract()) && at < 12.0 && *m > 0.0).then(|| (m - TUNE[at as usize]).abs() * 100.0)
    }).collect();
    assert!(errors.len() > 120, "{}", errors.len());
    errors.sort_by(f32::total_cmp);
    (errors[errors.len() / 2], errors[errors.len() - 1])
}

#[test]
fn off_key_singing_reaches_the_note_that_was_meant() {
    // With the original, however far off; without it in the song's key.
    for (off, style, guided) in [
        (-0.6, MonitorStyle::Guide, true), (-1.5, MonitorStyle::Guide, true), (2.0, MonitorStyle::Guide, true),
        (-0.6, MonitorStyle::Natural, true), (-1.5, MonitorStyle::Natural, true),
        (-0.6, MonitorStyle::Natural, false), (0.65, MonitorStyle::Natural, false), (-0.6, MonitorStyle::Tight, false),
    ] {
        for (apart, near) in [(false, false), (true, false), (false, true)] {
            let (middle, worst) = sung_off(off, style, guided, apart, near);
            assert!(middle < 5.0 && worst < 20.0, "{off}, {style:?}, guide {guided}, own stream {apart}, near {near}: {middle} cents, at worst {worst}");
        }
    }
}
