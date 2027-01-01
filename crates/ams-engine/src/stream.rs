//! A player for a song that is still being written: the song-writing worker
//! appends sound to a file as it renders it, and this plays what has
//! arrived so far, waits (with a short fade) where the sound has not come
//! yet, and goes on by itself when it has.
//!
//! The sound published while a song is written has not been levelled yet:
//! the worker scales the finished file so that it does not clip, but what
//! it streams before the end can go over full scale. So everything that
//! reaches the speakers here first passes a look-ahead limiter
//! ([`Limiter`], ceiling [`CEILING_DB`]); the saved file is the worker's
//! and is not touched.
//!
//! Real-time rules as in the deck: the device callback only reads atomics.
//! The sound is kept in one-second segments of packed 16-bit stereo frames
//! (one `AtomicU32` each), allocated by a feeder thread as the song grows
//! and published with a frame count; the callback never allocates or locks.
//! Reading the stream file, limiting and resampling happen on the feeder.

use crate::dev_err;
use ams_core::{Error, Result};
use ams_dsp::StreamResampler;
use crate::host::{self as cpal, traits::{DeviceTrait, HostTrait, StreamTrait}};
use crate::host::{FromSample, SizedSample};
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Loudest level the preview lets through, in dBFS. A little under full
/// scale, so that resampling to the device's rate cannot push it over.
pub const CEILING_DB: f32 = -1.0;
/// Longest song the player holds (the model writes at most ten minutes).
const MAX_SECS: usize = 12 * 60;
/// Fades where the sound stops (pause, or waiting for more) and starts.
const FADE_SECS: f64 = 0.012;
/// Sound to have in hand before playing on after waiting for it.
const RESUME_SECS: f64 = 2.0;
const NONE: u64 = u64::MAX;

/// A look-ahead peak limiter for interleaved stereo, for listening only.
///
/// The gain each frame needs (ceiling / peak) goes through a minimum over
/// the look-ahead window and then a moving average over the same window,
/// so the gain is already down when a peak arrives and gets there along a
/// straight line rather than a step; it recovers with a 200 ms release, so
/// that it does not follow the waveform of low notes. The sound is delayed
/// by the window (5 ms) and given out as long as it came in.
pub struct Limiter {
    ceiling: f32,
    window: usize,
    /// (frame number, required gain), increasing gains: a running minimum.
    minimum: VecDeque<(u64, f32)>,
    /// The last `window` minimums, and their sum.
    recent: VecDeque<f32>,
    sum: f64,
    /// Frames waiting out the look-ahead.
    delay: VecDeque<[f32; 2]>,
    gain: f32,
    release: f32,
    frame: u64,
    /// Frames still to be dropped at the start (the delay's own silence).
    skip: usize,
    /// Frames given out turned down.
    pub reduced: u64,
}

impl Limiter {
    pub fn new(rate: u32, ceiling_db: f32) -> Limiter {
        let window = ((rate as f64 * 0.005).round() as usize).max(2);
        Limiter {
            ceiling: 10f32.powf(ceiling_db / 20.0),
            window,
            minimum: VecDeque::with_capacity(window + 1),
            recent: std::iter::repeat(1.0).take(window).collect(),
            sum: window as f64,
            delay: std::iter::repeat([0.0; 2]).take(window - 1).collect(),
            gain: 1.0,
            release: (-1.0 / (0.2 * rate as f64)).exp() as f32,
            frame: 0,
            skip: window - 1,
            reduced: 0,
        }
    }

    /// Limit interleaved stereo `input`; what is ready is appended to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        for frame in input.chunks_exact(2) {
            self.step([frame[0], frame[1]], out);
        }
    }

    /// The end: give out what the look-ahead still holds.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        let held = self.window - 1 - self.skip;
        let before = out.len();
        for _ in 0..self.window - 1 {
            self.step([0.0; 2], out);
        }
        out.truncate(before + held * 2);
        self.skip = self.window - 1;
    }

    fn step(&mut self, [l, r]: [f32; 2], out: &mut Vec<f32>) {
        let peak = l.abs().max(r.abs());
        let need = if peak > self.ceiling && peak.is_finite() { self.ceiling / peak } else if peak.is_finite() { 1.0 } else { 0.0 };
        while self.minimum.back().map_or(false, |&(_, g)| g >= need) {
            self.minimum.pop_back();
        }
        self.minimum.push_back((self.frame, need));
        while self.minimum.front().map_or(false, |&(n, _)| n + self.window as u64 <= self.frame) {
            self.minimum.pop_front();
        }
        self.frame += 1;
        let low = self.minimum.front().map_or(1.0, |&(_, g)| g);
        self.sum += low as f64 - self.recent.pop_front().unwrap_or(1.0) as f64;
        self.recent.push_back(low);
        let average = (self.sum / self.window as f64) as f32;
        self.gain = if average < self.gain { average } else { average - (average - self.gain) * self.release };
        self.delay.push_back([l, r]);
        let [dl, dr] = self.delay.pop_front().unwrap_or([0.0; 2]);
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        if self.gain < 0.9999 {
            self.reduced += 1;
        }
        // The gain keeps the peak under the ceiling; the clamp only catches
        // rounding.
        let finite = |x: f32| if x.is_finite() { x } else { 0.0 };
        out.push((finite(dl) * self.gain).clamp(-self.ceiling, self.ceiling));
        out.push((finite(dr) * self.gain).clamp(-self.ceiling, self.ceiling));
    }
}

fn pack(l: f32, r: f32) -> u32 {
    let q = |x: f32| ((x.clamp(-1.0, 1.0) * 32767.0).round() as i16) as u16 as u32;
    q(l) | (q(r) << 16)
}

fn unpack(v: u32) -> (f32, f32) {
    ((v as u16 as i16) as f32 / 32767.0, ((v >> 16) as u16 as i16) as f32 / 32767.0)
}

/// State shared between the device callback, the feeder and the app.
pub(crate) struct Shared {
    rate: u32,
    segments: Box<[OnceLock<Box<[AtomicU32]>>]>,
    /// Frames that can be played (published with Release).
    available: AtomicU64,
    /// No more sound will come.
    complete: AtomicBool,
    position: AtomicU64,
    seek_to: AtomicU64,
    playing: AtomicBool,
    /// Playing, but the sound has not come yet.
    waiting: AtomicBool,
    ended: AtomicBool,
    /// Feed requests the feeder has finished.
    fed: AtomicU64,
    /// Frames the limiter turned down.
    reduced: AtomicU64,
}

/// The callback's own fade state.
pub(crate) struct Fade {
    level: f32,
    step: f32,
    edge: u64,
    resume: u64,
    held: bool,
}

impl Fade {
    pub(crate) fn new(rate: u32) -> Fade {
        let edge = ((rate as f64 * FADE_SECS).round() as u64).max(1);
        Fade { level: 0.0, step: 1.0 / edge as f32, edge, resume: (rate as f64 * RESUME_SECS) as u64, held: false }
    }
}

impl Shared {
    fn new(rate: u32) -> Shared {
        Shared {
            rate,
            segments: (0..MAX_SECS).map(|_| OnceLock::new()).collect(),
            available: AtomicU64::new(0),
            complete: AtomicBool::new(false),
            position: AtomicU64::new(0),
            seek_to: AtomicU64::new(NONE),
            playing: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            fed: AtomicU64::new(0),
            reduced: AtomicU64::new(0),
        }
    }

    fn capacity(&self) -> u64 {
        (self.segments.len() as u64) * self.rate as u64
    }

    /// Append frames (feeder only). Frames past the longest song are
    /// dropped.
    fn append(&self, stereo: &[f32]) {
        let rate = self.rate as usize;
        let mut at = self.available.load(Relaxed);
        for frame in stereo.chunks_exact(2) {
            if at >= self.capacity() {
                break;
            }
            let segment = self.segments[at as usize / rate].get_or_init(|| (0..rate).map(|_| AtomicU32::new(0)).collect());
            segment[at as usize % rate].store(pack(frame[0], frame[1]), Relaxed);
            at += 1;
        }
        self.available.store(at, Release);
    }

    fn frame(&self, at: u64) -> (f32, f32) {
        let rate = self.rate as u64;
        match self.segments.get((at / rate) as usize).and_then(OnceLock::get) {
            Some(segment) => unpack(segment[(at % rate) as usize].load(Relaxed)),
            None => (0.0, 0.0),
        }
    }

    /// Fill one device buffer. Called by the audio callback: no allocation,
    /// no lock.
    pub(crate) fn render<T: SizedSample + FromSample<f32>>(&self, out: &mut [T], channels: usize, fade: &mut Fade) {
        if channels == 0 {
            return;
        }
        let available = self.available.load(Acquire);
        let complete = self.complete.load(Acquire);
        let seek = self.seek_to.swap(NONE, Relaxed);
        if seek != NONE {
            // A jump starts from silence: what follows fades in.
            self.position.store(seek.min(available), Relaxed);
            fade.level = 0.0;
            self.ended.store(false, Relaxed);
        }
        let playing = self.playing.load(Relaxed);
        let mut pos = self.position.load(Relaxed);
        if fade.held && (complete || available.saturating_sub(pos) >= fade.resume) {
            fade.held = false;
        }
        for frame in out.chunks_exact_mut(channels) {
            let left = available.saturating_sub(pos);
            if !complete && left <= fade.edge {
                // Fade out in time: the sound ends `edge` frames on.
                fade.held = true;
            }
            let target = if playing && !fade.held { 1.0 } else { 0.0 };
            if fade.level < target {
                fade.level = (fade.level + fade.step).min(target);
            } else if fade.level > target {
                fade.level = (fade.level - fade.step).max(target);
            }
            let (l, r) = if (fade.level > 0.0 || target > 0.0) && pos < available {
                let (l, r) = self.frame(pos);
                pos += 1;
                (l * fade.level, r * fade.level)
            } else {
                (0.0, 0.0)
            };
            match frame {
                [one] => *one = T::from_sample((l + r) * 0.5),
                [a, b, rest @ ..] => {
                    *a = T::from_sample(l);
                    *b = T::from_sample(r);
                    rest.fill(T::EQUILIBRIUM);
                }
                [] => {}
            }
        }
        self.position.store(pos, Relaxed);
        self.waiting.store(playing && fade.held && !complete, Relaxed);
        if playing && complete && pos >= available {
            self.playing.store(false, Relaxed);
            self.ended.store(true, Relaxed);
            fade.level = 0.0;
        }
    }
}

enum Feed {
    /// The stream file now holds this many frames.
    Upto { file: PathBuf, frames: u64, gain_db: Option<f32> },
    /// No more is coming; remove the stream file afterwards if asked.
    Finish { delete: bool },
    /// Frames to append as they are (self-checks).
    Frames(Vec<f32>),
}

/// Reads the stream file as it grows, limits, resamples and appends.
struct Feeder {
    shared: Arc<Shared>,
    limiter: Limiter,
    resampler: Option<StreamResampler>,
    file: Option<PathBuf>,
    /// Bytes of the file taken so far, and the start of a frame not yet
    /// complete.
    read: u64,
    carry: Vec<u8>,
    gain: f32,
}

impl Feeder {
    fn run(mut self, rx: Receiver<Feed>) {
        let mut limited = Vec::new();
        let mut resampled = Vec::new();
        while let Ok(feed) = rx.recv() {
            match feed {
                Feed::Upto { file, frames, gain_db } => {
                    if let Some(db) = gain_db.filter(|d| d.is_finite()) {
                        self.gain = 10f32.powf(db.min(0.0) / 20.0);
                    }
                    if self.file.as_ref() != Some(&file) {
                        self.file = Some(file.clone());
                        self.read = 0;
                        self.carry.clear();
                    }
                    self.read_up_to(&file, frames, &mut limited, &mut resampled);
                }
                Feed::Finish { delete } => {
                    limited.clear();
                    self.limiter.flush(&mut limited);
                    self.publish(&mut limited, &mut resampled, true);
                    self.shared.complete.store(true, Release);
                    if let (true, Some(file)) = (delete, &self.file) {
                        let _ = std::fs::remove_file(file);
                    }
                }
                Feed::Frames(frames) => {
                    limited.clear();
                    self.limiter.process(&frames, &mut limited);
                    self.publish(&mut limited, &mut resampled, false);
                }
            }
            self.shared.reduced.store(self.limiter.reduced, Relaxed);
            self.shared.fed.fetch_add(1, Release);
        }
    }

    fn read_up_to(&mut self, file: &Path, frames: u64, limited: &mut Vec<f32>, resampled: &mut Vec<f32>) {
        let want = frames.saturating_mul(8);
        if self.read >= want {
            return;
        }
        let Ok(mut source) = std::fs::File::open(file) else { return };
        if source.seek(SeekFrom::Start(self.read)).is_err() {
            return;
        }
        let mut bytes = vec![0u8; 1 << 20];
        let mut samples = Vec::with_capacity(bytes.len() / 4);
        while self.read < want {
            let room = ((want - self.read) as usize).min(bytes.len());
            let n = match source.read(&mut bytes[..room]) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            self.read += n as u64;
            // Whole frames only; a part of one waits for the rest.
            self.carry.extend_from_slice(&bytes[..n]);
            let whole = self.carry.len() - self.carry.len() % 8;
            samples.clear();
            samples.extend(self.carry[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) * self.gain));
            self.carry.drain(..whole);
            limited.clear();
            self.limiter.process(&samples, limited);
            self.publish(limited, resampled, false);
        }
    }

    fn publish(&mut self, limited: &mut Vec<f32>, resampled: &mut Vec<f32>, last: bool) {
        match self.resampler.as_mut() {
            None => self.shared.append(limited),
            Some(resampler) => {
                resampled.clear();
                let _ = resampler.push(limited, resampled);
                if last {
                    let _ = resampler.finish(resampled);
                }
                self.shared.append(resampled);
            }
        }
    }
}

/// The player: feed it with the worker's `pcm` events, play it when asked.
pub struct StreamPlayer {
    shared: Arc<Shared>,
    feed: Sender<Feed>,
    sent: u64,
    source_rate: u32,
    device: Option<String>,
    output: Option<cpal::Stream>,
}

impl StreamPlayer {
    /// A player for sound at `source_rate`, kept at the rate of the output
    /// device in use (looked up, not opened: nothing plays until
    /// [`StreamPlayer::play`]).
    pub fn new(source_rate: u32) -> StreamPlayer {
        match crate::Deck::output_format() {
            Ok((rate, name)) => Self::with_rate(source_rate, rate, Some(name)),
            Err(_) => Self::with_rate(source_rate, source_rate, None),
        }
    }

    /// A player that keeps its sound at `rate` for the device `device`.
    pub fn with_rate(source_rate: u32, rate: u32, device: Option<String>) -> StreamPlayer {
        let shared = Arc::new(Shared::new(rate));
        let (tx, rx) = channel();
        let feeder = Feeder {
            shared: shared.clone(),
            limiter: Limiter::new(source_rate, CEILING_DB),
            resampler: if rate == source_rate { None } else { StreamResampler::new(source_rate, rate, 2).ok() },
            file: None,
            read: 0,
            carry: Vec::new(),
            gain: 1.0,
        };
        std::thread::Builder::new().name("stream-feeder".into()).spawn(move || feeder.run(rx)).ok();
        StreamPlayer { shared, feed: tx, sent: 0, source_rate, device, output: None }
    }

    fn send(&mut self, feed: Feed) {
        if self.feed.send(feed).is_ok() {
            self.sent += 1;
        }
    }

    /// The stream file now holds `frames` stereo frames (raw 32-bit float
    /// at the source rate); `gain_db`, when the worker sends one, applies
    /// from here on.
    pub fn feed(&mut self, file: &Path, frames: u64, gain_db: Option<f64>) {
        self.send(Feed::Upto { file: file.to_path_buf(), frames, gain_db: gain_db.map(|g| g as f32) });
    }

    /// Append interleaved stereo frames at the source rate (self-checks).
    pub fn feed_frames(&mut self, frames: Vec<f32>) {
        self.send(Feed::Frames(frames));
    }

    /// Nothing more is coming: play to the end. With `delete`, the stream
    /// file is removed once it has been read.
    pub fn finish(&mut self, delete: bool) {
        self.send(Feed::Finish { delete });
    }

    /// Wait until everything handed over so far has been read (tests).
    pub fn settle(&self, timeout: Duration) -> bool {
        let until = std::time::Instant::now() + timeout;
        while self.shared.fed.load(Acquire) < self.sent {
            if std::time::Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// Start playing, opening the output device the first time.
    pub fn play(&mut self) -> Result<()> {
        if self.output.is_none() {
            self.output = Some(self.open_output()?);
        }
        if self.ended() {
            self.seek(0.0);
        }
        self.shared.ended.store(false, Relaxed);
        self.shared.playing.store(true, Relaxed);
        Ok(())
    }

    /// Mark as playing without a device (self-check screens).
    pub fn show_playing(&self) {
        self.shared.playing.store(true, Relaxed);
    }

    pub fn pause(&self) {
        self.shared.playing.store(false, Relaxed);
    }

    /// Asked to play (it may be waiting for sound).
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Relaxed)
    }

    /// Playing, but waiting for the next sound.
    pub fn waiting(&self) -> bool {
        self.shared.waiting.load(Relaxed)
    }

    pub fn ended(&self) -> bool {
        self.shared.ended.load(Relaxed)
    }

    /// All the sound is in.
    pub fn complete(&self) -> bool {
        self.shared.complete.load(Acquire)
    }

    pub fn seek(&self, secs: f64) {
        let frame = (secs.max(0.0) * self.shared.rate as f64) as u64;
        self.shared.seek_to.store(frame.min(self.shared.available.load(Acquire)), Relaxed);
        if self.output.is_none() {
            // No callback to take it: move now.
            self.shared.position.store(frame.min(self.shared.available.load(Acquire)), Relaxed);
            self.shared.seek_to.store(NONE, Relaxed);
        }
    }

    pub fn position_secs(&self) -> f64 {
        let pending = self.shared.seek_to.load(Relaxed);
        let at = if pending != NONE { pending } else { self.shared.position.load(Relaxed) };
        at as f64 / self.shared.rate as f64
    }

    /// Seconds that can be heard so far.
    pub fn available_secs(&self) -> f64 {
        self.shared.available.load(Acquire) as f64 / self.shared.rate as f64
    }

    /// Whether the limiter had to turn anything down.
    pub fn limited(&self) -> bool {
        self.shared.reduced.load(Relaxed) > 0
    }

    pub fn source_rate(&self) -> u32 {
        self.source_rate
    }

    fn open_output(&self) -> Result<cpal::Stream> {
        let host = cpal::default_host();
        let device = match &self.device {
            Some(name) => host.output_devices().ok().and_then(|mut all| all.find(|d| d.name().ok().as_deref() == Some(name.as_str()))),
            None => None,
        }
        .or_else(|| host.default_output_device())
        .ok_or_else(|| Error::Device("no default output device".into()))?;
        let supported = device.default_output_config().map_err(dev_err)?;
        if supported.sample_rate().0 != self.shared.rate {
            return Err(Error::Device(format!("the output device now runs at {} Hz, not {} Hz", supported.sample_rate().0, self.shared.rate)));
        }
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        let stream = match format {
            cpal::SampleFormat::F32 => build::<f32>(&device, &config, self.shared.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&device, &config, self.shared.clone()),
            cpal::SampleFormat::U16 => build::<u16>(&device, &config, self.shared.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&device, &config, self.shared.clone()),
            other => Err(Error::Device(format!("unsupported output sample format {other:?}"))),
        }?;
        stream.play().map_err(dev_err)?;
        Ok(stream)
    }
}

fn build<T>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let mut fade = Fade::new(shared.rate);
    device
        .build_output_stream(config, move |data: &mut [T], _: &cpal::OutputCallbackInfo| shared.render(data, channels, &mut fade), |_| {}, None)
        .map_err(dev_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, secs: f64, hz: f64, amplitude: f32) -> Vec<f32> {
        (0..(rate as f64 * secs) as usize)
            .flat_map(|i| {
                let v = amplitude * (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin() as f32;
                [v, v]
            })
            .collect()
    }

    fn limit(input: &[f32], rate: u32) -> (Vec<f32>, u64) {
        let mut limiter = Limiter::new(rate, CEILING_DB);
        let mut out = Vec::new();
        // In uneven pieces, as the stream arrives.
        for piece in input.chunks(2 * 977) {
            limiter.process(piece, &mut out);
        }
        limiter.flush(&mut out);
        (out, limiter.reduced)
    }

    #[test]
    fn quiet_sound_passes_untouched() {
        let input = sine(48_000, 1.0, 220.0, 0.5);
        let (out, reduced) = limit(&input, 48_000);
        assert_eq!(out.len(), input.len());
        assert_eq!(reduced, 0);
        assert!(input.iter().zip(&out).all(|(a, b)| a == b));
    }

    #[test]
    fn loud_sound_stays_under_the_ceiling_without_distortion() {
        let rate = 48_000;
        let ceiling = 10f32.powf(CEILING_DB / 20.0);
        // A steady tone 4 dB over full scale, with a sudden 12 dB burst.
        let mut input = sine(rate, 2.0, 110.0, 1.6);
        for v in input.iter_mut().skip(2 * 96_000).take(2 * 4_800) {
            *v *= 2.5;
        }
        let (out, reduced) = limit(&input, rate);
        assert_eq!(out.len(), input.len());
        assert!(reduced > 0);
        let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(peak <= ceiling + 1e-6, "peak {peak}");
        // Once settled (after 0.5 s, before the burst) it is the same tone,
        // turned down: no clipped tops.
        let expect = ceiling / 1.6;
        let worst = (2 * 24_000..2 * 90_000).map(|i| (out[i] - input[i] * expect).abs()).fold(0.0f32, f32::max);
        assert!(worst < 0.01, "differs from a clean tone by {worst}");
        // Into and out of the burst the gain moves along lines, not steps:
        // no sample jumps by more than a clean full-scale tone can.
        let jumps = out.chunks_exact(2).collect::<Vec<_>>().windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0f32, f32::max);
        let tone = 2.0 * std::f32::consts::PI * 110.0 / rate as f32;
        assert!(jumps < tone * 1.5, "{jumps} vs {tone}");
    }

    #[test]
    fn nothing_odd_gets_through() {
        let mut input = sine(48_000, 0.1, 440.0, 0.3);
        input[100] = f32::NAN;
        input[201] = f32::INFINITY;
        let (out, _) = limit(&input, 48_000);
        assert!(out.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
    }

    fn render(shared: &Shared, fade: &mut Fade, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; frames * 2];
        for block in out.chunks_mut(512) {
            shared.render(block, 2, fade);
        }
        out
    }

    #[test]
    fn it_waits_for_sound_with_a_fade_and_goes_on_by_itself() {
        let rate = 48_000;
        let shared = Shared::new(rate);
        let mut fade = Fade::new(rate);
        shared.append(&vec![0.5; 2 * rate as usize]); // one second
        shared.playing.store(true, Relaxed);
        // Wait at the start until two seconds are in hand? One second is
        // all there is, and the song is not complete: it plays what there
        // is (it never waited), fading out before the end.
        let out = render(&shared, &mut fade, rate as usize * 2);
        let pos = shared.position.load(Relaxed);
        assert!(pos <= rate as u64, "never past what has arrived: {pos}");
        assert!(shared.waiting.load(Relaxed));
        let jumps = out.chunks_exact(2).collect::<Vec<_>>().windows(2).map(|w| (w[1][0] - w[0][0]).abs()).fold(0.0f32, f32::max);
        assert!(jumps < 0.5 / 400.0, "fades, no clicks: {jumps}");
        assert!(out[out.len() - 2..].iter().all(|v| *v == 0.0), "silent while waiting");

        // A little more arrives: not enough to go on.
        shared.append(&vec![0.5; rate as usize]);
        render(&shared, &mut fade, 4800);
        assert_eq!(shared.position.load(Relaxed), pos, "still waiting");
        // Two seconds in hand: it plays on, fading in.
        shared.append(&vec![0.5; 4 * rate as usize]);
        let out = render(&shared, &mut fade, 4800);
        assert!(shared.position.load(Relaxed) > pos);
        assert!(out[0].abs() < 0.01 && (out[out.len() - 1] - 0.5).abs() < 1e-4, "faded in");
        assert!(!shared.waiting.load(Relaxed));

        // The end of the song: plays out and stops.
        shared.complete.store(true, Release);
        render(&shared, &mut fade, rate as usize * 4);
        assert!(shared.ended.load(Relaxed) && !shared.playing.load(Relaxed));
        assert_eq!(shared.position.load(Relaxed), shared.available.load(Relaxed));
    }

    #[test]
    fn pausing_fades_and_keeps_the_place() {
        let rate = 48_000;
        let shared = Shared::new(rate);
        let mut fade = Fade::new(rate);
        shared.append(&vec![0.25; 2 * 3 * rate as usize]);
        shared.complete.store(true, Release);
        shared.playing.store(true, Relaxed);
        render(&shared, &mut fade, 4800);
        shared.playing.store(false, Relaxed);
        let out = render(&shared, &mut fade, 4800);
        let at = shared.position.load(Relaxed);
        assert!(out[0] > 0.2 && out[out.len() - 1] == 0.0);
        assert!(at < 4800 + 1000, "it stops within the fade");
        render(&shared, &mut fade, 4800);
        assert_eq!(shared.position.load(Relaxed), at);
        // A jump past what has arrived lands at the end of it.
        shared.seek_to.store(10 * rate as u64, Relaxed);
        render(&shared, &mut fade, 16);
        assert_eq!(shared.position.load(Relaxed), 3 * rate as u64);
    }

    #[test]
    fn the_stream_file_is_read_as_it_grows() {
        let dir = std::env::temp_dir().join(format!("ams-stream-{}-{:?}", std::process::id(), std::time::Instant::now()).replace([':', ' ', '.'], ""));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("song.wav.pcm");
        let tone = sine(48_000, 1.5, 220.0, 1.4);
        let bytes: Vec<u8> = tone.iter().flat_map(|v| v.to_le_bytes()).collect();
        std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
        let mut player = StreamPlayer::with_rate(48_000, 48_000, None);
        player.feed(&file, tone.len() as u64 / 4, None);
        assert!(player.settle(Duration::from_secs(10)));
        let half = player.available_secs();
        assert!((half - (0.75 - 0.005)).abs() < 0.002, "{half}");
        std::fs::write(&file, &bytes).unwrap();
        player.feed(&file, tone.len() as u64 / 2, None);
        player.finish(true);
        assert!(player.settle(Duration::from_secs(10)));
        assert!(player.complete() && (player.available_secs() - 1.5).abs() < 1e-9);
        assert!(player.limited(), "a stream over full scale is turned down");
        assert!(!file.exists(), "the stream file is removed once read");
        // Played back, nothing is over the ceiling.
        let mut fade = Fade::new(48_000);
        player.shared.playing.store(true, Relaxed);
        let out = render(&player.shared, &mut fade, 48_000 * 2);
        assert!(out.iter().all(|v| v.abs() <= 10f32.powf(CEILING_DB / 20.0) + 1e-4));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_device_rate_is_resampled() {
        let mut player = StreamPlayer::with_rate(48_000, 44_100, None);
        player.feed_frames(sine(48_000, 1.0, 440.0, 0.5));
        player.finish(false);
        assert!(player.settle(Duration::from_secs(10)));
        assert!((player.available_secs() - 1.0).abs() < 0.01, "{}", player.available_secs());
    }
}
