//! From what was kept on one way to its delay, level and trail; and from all
//! ways to the one worth taking.
use super::*;
use crate::deck::AudioConfig;
use ams_dsp::fx::Biquad;
use ams_dsp::response::response;

/// One microphone channel of a way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Channel {
    /// The word here against the word as sent (dB); nothing if it is not in it.
    pub level_db: Option<f32>,
    /// Upside down, and later by so much, against the loudest channel.
    pub inverted: bool,
    pub late_ms: f32,
    /// Level of the noise before the word, dBFS.
    pub noise_db: f32,
}

/// What was measured on one way.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    /// From the microphone to the ear, everything included.
    pub delay_ms: f32,
    /// Of this, what the voice waits inside the program.
    pub waiting_ms: f32,
    /// What the deck would show for it (`Deck::monitor_latency_secs`), from
    /// what the drivers report. What they do to the sound is missing in it.
    pub reported_ms: f32,
    /// How loud the word came back against how it was sent, in dB.
    pub level_db: f32,
    pub channels: Vec<Channel>,
    /// What still sounds 50, 100, 200 and 400 ms after the word has ended,
    /// in dB against the word; `true`: no more than the noise that is there
    /// anyway.
    pub tail: [(f32, bool); 4],
    /// Milliseconds after its end until the word has fallen by 30 dB.
    pub trail_ms: f32,
    /// Separate repetitions: ms after the first arrival, dB against it.
    pub repeats: Vec<(f32, f32)>,
    /// As far as Windows knows them (Windows 11).
    pub mic_effects: Vec<Effect>,
    pub out_effects: Vec<Effect>,
    /// Frames of a packet and of an output block.
    pub frames: (u32, u32),
    /// The voice had a stream of its own.
    pub own_stream: bool,
}

/// Why a way was left out.
#[derive(Clone, Debug, PartialEq)]
pub enum Skip {
    /// The devices do not offer it; what they said.
    Refused(String),
    /// The word did not come back.
    NotHeard,
    /// The two words came back differently.
    Unsteady,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Way {
    /// To be stored and handed to [`crate::choose_audio`] to use this way.
    pub config: AudioConfig,
    pub result: Result<Route, Skip>,
}

/// The finished check, today's way first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Check { pub ways: Vec<Way>, pub sample_rate: u32 }

fn db(x: f32) -> f32 { 20.0 * x.max(1e-9).log10() }
fn rms(x: &[f32]) -> f32 { (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt() }

/// The strongest place of `h` (sample, value) if it stands out from the rest.
fn peak(h: &[f32], rate: u32) -> Option<(usize, f32)> {
    let (at, value) = h.iter().enumerate().fold((0, 0.0f32), |m, (i, v)| if v.abs() > m.1.abs() { (i, *v) } else { m });
    // The rest without what surrounds it, and without what follows closely.
    let (near, far) = (rate as usize / 300, rate as usize / 20);
    let rest: Vec<f32> = h.iter().enumerate().filter(|(i, _)| i + near < at || *i > at + far).map(|(_, v)| *v).collect();
    (value.abs() > 7.0 * rms(&rest) && value.abs() > 3e-4).then_some((at, value))
}

/// Where the word is: without rumble, hum and hiss, which are not its trail.
const LOW: f64 = 150.0;
const HIGH: f64 = 5500.0;
fn voice_only(x: &[f32], rate: u32) -> Vec<f32> {
    let q = std::f32::consts::FRAC_1_SQRT_2;
    let mut filters = [Biquad::highpass(rate, 0.8 * LOW as f32, q), Biquad::lowpass(rate, HIGH as f32, q), Biquad::lowpass(rate, HIGH as f32, q)];
    x.iter().map(|x| filters.iter_mut().fold(*x, |x, f| f.process(x))).collect()
}

/// The part of `x` from `from` seconds for `secs`, as far as it goes.
fn part(x: &[f32], rate: u32, from: f64, secs: f64) -> &[f32] {
    let at = |t: f64| ((t.max(0.0) * rate as f64) as usize).min(x.len());
    &x[at(from)..at(from + secs)]
}

fn search(x: &[f32], word: &[f32], rate: u32, from: f64, secs: f64) -> Vec<f32> {
    response(part(x, rate, from, secs + WORD), word, rate, LOW, HIGH).into_iter().take((secs * rate as f64) as usize).collect()
}

pub(super) struct Kept { pub heard: Vec<f32>, pub out_rate: u32, pub mic: Vec<f32>, pub mic_channels: usize, pub in_rate: u32 }

pub(super) fn judge(kept: &Kept) -> Result<Route, Skip> {
    let rate = kept.out_rate;
    let sent = voice_only(&word(rate), rate);
    let x = &voice_only(&kept.heard, rate)[..];
    let (first, second) = (search(x, &sent, rate, BEFORE, AFTER), search(x, &sent, rate, SECOND, AFTER));
    let (Some((a, up)), Some((b, down))) = (peak(&first, rate), peak(&second, rate)) else { return Err(Skip::NotHeard) };
    let secs = |n: usize| n as f64 / rate as f64;
    // The second word was sent upside down, which nothing else in the room does.
    if (secs(a) - secs(b)).abs() > 0.004 || (up > 0.0) == (down > 0.0) || db(up.abs() / down.abs()).abs() > 9.0 { return Err(Skip::Unsteady); }
    let noise = rms(part(x, rate, 0.05, BEFORE - 0.07));
    let words = [(BEFORE + secs(a), a), (SECOND + secs(b), b)].map(|(at, n)| (at, n, rms(part(x, rate, at, WORD))));
    let quieter = |after: f64, secs: f64| words.iter().map(|(at, _, level)| rms(part(x, rate, at + WORD + after, secs)) / level).fold(f32::MAX, f32::min);
    let floor = noise / words[0].2.min(words[1].2);
    // What follows both words alike comes from them, and noise does not:
    // multiplied by one another they show it below the noise.
    let alike = |after: f64, secs: f64| {
        let [a, b] = words.map(|(at, _, _)| part(x, rate, at + WORD + after, secs));
        a.iter().zip(b).map(|(a, b)| -a * b).sum::<f32>() / a.len().min(b.len()).max(1) as f32 / (words[0].2 * words[1].2)
    };
    // Of so many independent values three times the spread of the mean.
    let least = 3.0 * floor * floor / (2.0 * (HIGH - LOW) as f32 * 0.05).sqrt();
    let tail = [0.05, 0.1, 0.2, 0.4].map(|after| {
        let left = quieter(after, 0.02);
        if left > 1.5 * floor { return (db(left), false); }
        let left = alike(after, 0.05);
        (0.5 * db(left.max(least)), left <= least)
    });
    let still = |n: usize| { let left = quieter(n as f64 * 0.01, 0.01); left > 0.0316 && left > 2.0 * floor };
    let trail_ms = (0..45).rev().find(|n| still(*n)).map_or(0.0, |n| (n + 1) as f32 * 10.0);
    // Only a repetition that also goes on after the word has ended is one: a
    // noise reduction that cuts into the word looks like it from within.
    let mut repeats = repeats((&first, a), (&second, b), rate);
    repeats.retain(|(ms, db)| {
        let late = *ms as f64 / 1000.0;
        alike(0.3 * late, 0.6 * late) > 10f32.powf(db / 10.0) / 9.0
    });
    let level_db = db((words[0].2 * words[1].2).sqrt() / rms(&sent));
    Ok(Route {
        delay_ms: ((secs(a) + secs(b)) * 500.0) as f32, waiting_ms: 0.0, reported_ms: 0.0, level_db, channels: channels(kept), tail, trail_ms,
        repeats, mic_effects: vec![], out_effects: vec![], frames: (0, 0), own_stream: false,
    })
}

/// Places where both words come back once more, alike.
fn repeats(first: (&[f32], usize), second: (&[f32], usize), rate: u32) -> Vec<(f32, f32)> {
    let ms = rate as usize / 1000;
    // The strongest within half a millisecond, with its sign, and where.
    let near = |(h, at): (&[f32], usize), i: usize| {
        let (n, v) = h.get(at + i - ms / 2..=at + i + ms / 2).into_iter().flatten().enumerate().fold((0, 0.0f32), |m, (n, v)| if v.abs() > m.1.abs() { (n, *v) } else { m });
        (v / h[at], i + n - ms / 2)
    };
    let noise = |(h, at): (&[f32], usize)| rms(&h[..at.saturating_sub(3 * ms)]) / h[at].abs();
    let least = 0.0316f32.max(4.0 * noise(first)).max(4.0 * noise(second));
    let mut found: Vec<(usize, f32)> = Vec::new();
    for i in (3 * ms..500 * ms).step_by((ms / 4).max(1)) {
        let ((a, i), (b, _)) = (near(first, i), near(second, i));
        let level = a.abs().min(b.abs());
        if level < least || (a > 0.0) != (b > 0.0) { continue; }
        match found.last_mut() {
            // The same one, seen from close by.
            Some(last) if i < last.0 + 4 * ms => if level > last.1 { *last = (i, level); },
            _ => found.push((i, level)),
        }
    }
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    found.truncate(6);
    found.into_iter().map(|(i, level)| (i as f32 * 1000.0 / rate as f32, db(level))).collect()
}

fn channels(kept: &Kept) -> Vec<Channel> {
    let (rate, count) = (kept.in_rate, kept.mic_channels);
    if count == 0 { return Vec::new(); }
    let sent = word(rate);
    let all: Vec<_> = (0..count).map(|c| {
        let x: Vec<f32> = kept.mic.iter().skip(c).step_by(count).copied().collect();
        // Its clock is another one: anywhere in the first half.
        let h = search(&x, &sent, rate, BEFORE * 0.5, SECOND - BEFORE);
        let found = peak(&h, rate).map(|(at, value)| (at, value, rms(part(&x, rate, BEFORE * 0.5 + at as f64 / rate as f64, WORD))));
        (found, rms(part(&x, rate, 0.03, BEFORE * 0.5)))
    }).collect();
    let loudest = all.iter().filter_map(|(f, _)| *f).max_by(|a, b| a.2.total_cmp(&b.2));
    all.into_iter().map(|(found, noise)| Channel {
        level_db: found.map(|f| db(f.2 / rms(&sent))),
        inverted: found.zip(loudest).is_some_and(|(f, l)| (f.1 > 0.0) != (l.1 > 0.0)),
        late_ms: found.zip(loudest).map_or(0.0, |(f, l)| (f.0 as f32 - l.0 as f32) * 1000.0 / rate as f32),
        noise_db: db(noise),
    }).collect()
}
