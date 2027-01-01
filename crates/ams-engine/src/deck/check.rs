//! The check of every way the voice can take through this computer. The user
//! starts it with an ear cup held against the microphone. On each way the
//! real monitoring code runs, but in place of the voice a short, quiet,
//! voice-like word is played twice, and what the monitoring would play at
//! that moment is kept: how much later the word turns up there is the whole
//! delay from the microphone to the ear, whatever the drivers report.
//! What else turns up is what the way adds: a trail, or a repetition.

use std::sync::atomic::{AtomicU32, Ordering::{AcqRel, Acquire}};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

mod choice;
mod judge;
#[cfg(windows)] mod run;
pub use judge::{Channel, Check, Route, Skip, Way};
#[cfg(windows)] pub(super) use run::Running;
#[cfg(all(test, windows))]
mod pretend;
#[cfg(all(test, windows))]
mod challenge;

/// What the interface shows. Poll it with `Deck::poll_check`.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum CheckState {
    #[default]
    Idle,
    /// The way being measured, from 1, and how many there are.
    Running { way: u32, of: u32 },
    /// Done; where the report was written, if it could be.
    Done { check: Arc<Check>, report: Option<PathBuf> },
    /// Stopped because the microphone became loud: feedback, or speech.
    Loud,
    /// The devices did not come back afterwards.
    Failed(String),
}

/// Elsewhere there is only one way, and nothing to compare it with.
#[cfg(not(windows))]
impl super::Deck {
    pub fn check_ready(&self) -> ams_core::Result<(super::AudioConfig, String)> {
        Err(ams_core::Error::Device("only for Windows audio".into()))
    }
    pub fn start_check(&mut self, _report: Option<PathBuf>) -> ams_core::Result<()> {
        Err(ams_core::Error::Device("only for Windows audio".into()))
    }
    pub fn poll_check(&mut self) -> CheckState { CheckState::Idle }
    pub fn cancel_check(&self) {}
    pub fn close_check(&mut self) {}
}

/// What a driver does to a stream on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectKind {
    /// Noise reduction, echo cancelling and beam forming: cut words short or
    /// make them trail, and always take time.
    Noise,
    /// Surround, virtual headphones, rooms: add sound after the sound.
    Space,
    /// Loudness, equalizers and the like.
    Tone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effect {
    /// In English, for the report.
    pub name: &'static str,
    pub kind: EffectKind,
    pub on: bool,
}

/// Never louder than the two tones of the older test.
const PEAK: f32 = 0.032;
/// Seconds of silence, word, silence, the word upside down, silence.
const BEFORE: f64 = 0.3;
const WORD: f64 = 0.24;
const AFTER: f64 = 0.7;
const SECOND: f64 = BEFORE + WORD + AFTER;
const ALL: f64 = SECOND + WORD + AFTER;
/// Channels of a microphone that are looked at.
const CHANNELS: usize = 8;

/// A sung "a" gliding up and down, with the overtones of a voice, so that a
/// noise reduction lets it pass; none of it lasts, so that it can be found
/// to the sample. The phases keep its peak low.
fn word(rate: u32) -> Vec<f32> {
    const TONES: usize = 30;
    let count = (WORD * rate as f64) as usize;
    let mut phase = 0.0f64;
    let mut out: Vec<f32> = (0..count).map(|n| {
        let t = n as f64 / rate as f64;
        let u = t / WORD;
        let f0 = if u < 0.5 { 110.0 + 240.0 * u } else { 230.0 - 180.0 * (u - 0.5) };
        phase += std::f64::consts::TAU * f0 / rate as f64;
        let sum: f64 = (1..=TONES).map(|k| (k, k as f64 * f0)).filter(|(_, f)| *f < 5500.0).map(|(k, f)| {
            let formants = [(650.0f64, 220.0, 1.0), (1300.0, 260.0, 0.7), (2600.0, 350.0, 0.5), (3600.0, 500.0, 0.35)];
            let level: f64 = formants.iter().map(|(at, wide, much)| much / (1.0 + ((f - at) / wide).powi(2))).sum();
            (level + 0.06) * (k as f64 * phase - std::f64::consts::PI * (k * k) as f64 / TONES as f64).sin()
        }).sum();
        let edge = (t / 0.012).min((WORD - t) / 0.010).clamp(0.0, 1.0);
        (sum * (0.5 - 0.5 * (std::f64::consts::PI * edge).cos())) as f32
    }).collect();
    let peak = out.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    out.iter_mut().for_each(|x| *x *= PEAK / peak);
    out
}

/// What the callbacks of one way play and keep. They only ever try a lock;
/// the thread that reads takes it when all is over.
pub(super) struct Tester {
    state: AtomicU32,
    sound: Mutex<Sound>,
    mic: Mutex<Raw>,
}
const WAITS: u32 = 0;
const PLAYS: u32 = 1;
const DONE: u32 = 2;
const LOUD: u32 = 3;
const STOPPED: u32 = 4;

pub(super) struct Sound { play: Vec<f32>, heard: Vec<f32>, at: usize }
pub(super) struct Raw { data: Vec<f32>, channels: usize, at: usize, loudest: f32, rising: usize, rate: u32 }

impl Tester {
    /// Everything is allocated here.
    pub(super) fn new(out_rate: u32, in_rate: u32) -> Self {
        let word = word(out_rate);
        let mut play = vec![0.0; (ALL * out_rate as f64) as usize];
        for (from, sign) in [(BEFORE, 1.0), (SECOND, -1.0)] {
            let from = (from * out_rate as f64) as usize;
            for (y, x) in play[from..].iter_mut().zip(&word) { *y = sign * x; }
        }
        let heard = vec![0.0; play.len()];
        let raw = Raw { data: vec![0.0; ((ALL + 0.3) * in_rate as f64) as usize * CHANNELS], channels: 0, at: 0, loudest: 0.0, rising: 0, rate: in_rate };
        Tester { state: AtomicU32::new(WAITS), sound: Mutex::new(Sound { play, heard, at: 0 }), mic: Mutex::new(raw) }
    }

    pub(super) fn go(&self) { let _ = self.state.compare_exchange(WAITS, PLAYS, AcqRel, Acquire); }
    /// Silent from the next block on.
    pub(super) fn stop(&self) { self.end(STOPPED); }
    fn end(&self, how: u32) {
        let mut now = self.state();
        while now < DONE {
            match self.state.compare_exchange(now, how, AcqRel, Acquire) { Ok(_) => break, Err(other) => now = other }
        }
    }
    fn state(&self) -> u32 { self.state.load(Acquire) }

    /// For one output block: what to play in place of the voice. Nothing of
    /// the microphone reaches the output while a tester is there.
    pub(super) fn block(&self) -> Turn<'_> {
        Turn { tester: self, sound: if self.state() == PLAYS { self.sound.try_lock().ok() } else { None } }
    }

    /// The microphone's packet as the driver delivered it.
    pub(super) fn hear(&self, data: &[f32], channels: usize) {
        if self.state() != PLAYS || channels == 0 { return; }
        let Ok(mut raw) = self.mic.try_lock() else { return };
        let kept = channels.min(CHANNELS);
        raw.channels = kept;
        let (mut peak, mut power) = (0.0f32, 0.0f32);
        for frame in data.chunks_exact(channels) {
            let at = raw.at * kept;
            if at + kept > raw.data.len() { break; }
            for (y, x) in raw.data[at..at + kept].iter_mut().zip(frame) {
                *y = *x;
                peak = peak.max(x.abs());
                power += x * x;
            }
            raw.at += 1;
        }
        // Far above such a quiet sound, or growing on and on: not ours.
        let rms = (power / data.len().max(1) as f32).sqrt();
        let frames = data.len() / channels;
        let grown = raw.loudest > 0.0 && rms > 0.02 && rms > 4.0 * raw.loudest;
        raw.rising = if grown { raw.rising + frames } else { 0 };
        // The first half second says how loud it is here.
        if (raw.at as f64) < (BEFORE + WORD) * raw.rate as f64 { raw.loudest = raw.loudest.max(rms).max(1e-4); }
        if peak >= 0.7 || raw.rising * 10 > raw.rate as usize { self.end(LOUD); }
    }
}

/// See [`Tester::block`].
pub(super) struct Turn<'a> { tester: &'a Tester, sound: Option<MutexGuard<'a, Sound>> }
impl Turn<'_> {
    /// The voice at this moment, and the sound that is played instead.
    pub(super) fn swap(&mut self, voice: f32) -> f32 {
        let Some(s) = self.sound.as_deref_mut() else { return 0.0 };
        let Some(&x) = s.play.get(s.at) else { return 0.0 };
        s.heard[s.at] = voice;
        s.at += 1;
        x
    }
    /// Time that went by without a block.
    pub(super) fn skip(&mut self, frames: usize) {
        if let Some(s) = self.sound.as_deref_mut() { s.at = (s.at + frames).min(s.play.len()); }
    }
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if self.sound.as_ref().is_some_and(|s| s.at >= s.play.len()) { self.tester.end(DONE); }
    }
}
