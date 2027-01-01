//! Keeps a phone's take beside the song it is sung to.
//!
//! A take is one row of samples laid on the song by its first one. That holds
//! only while microphone and song run on together, and on a phone they do not:
//! the singer holds the recording, a busy phone lets the output stand still
//! while the microphone goes on, a microphone loses packets, or its clock is
//! not the headphones'. So microphone and output are compared all the while.
//! What was sung while the song stood is left out of the take, and what is
//! missing becomes silence, so that everything after it lies where it was sung.
//!
//! Only takes: the headphones and the score's pitch have their own ways. No
//! allocation, no lock; it runs where the microphone is read.

use super::{Shared, NONE};
use std::sync::atomic::Ordering::Relaxed;

/// How the two lie to each other is looked at in steps of this many seconds,
/// and believed when all of the last [`KEPT`] say the same.
const STEP: f64 = 0.02;
const KEPT: usize = 8;
/// Steps the delay at the beginning is found from.
const FIRST: usize = 48;
/// So far apart (seconds) they may be: nobody hears it, and it is more than
/// the system errs by when it tells its delay. Where it tells none, a buffer
/// that grows or shrinks looks the same as a stall.
const APART: f64 = 0.012;
const APART_UNTOLD: f64 = 0.045;
/// A delay told differently while the frames say nothing happened is a mistake
/// of the system's. Which of the two was wrong shows the longer one, after so
/// many steps at least.
const DOUBTED: u32 = 100;
/// Frames of fading at a cut, and the most silence put in at once.
const FADE: usize = 240;
const MOST: usize = 4096;

pub(super) struct InTime {
    /// Microphone frames a second.
    rate: f64,
    /// The take this is about.
    take: u64,
    /// Frames handed to the output when it began, and those of them in which
    /// the song stood still, up to now.
    written: u64,
    idle: u64,
    /// Microphone frames since then, less those left out for a stall, with
    /// those put in.
    given: f64,
    /// Whether the system tells its delay.
    told: bool,
    /// The step under way: where it began, sum, number, and how far the
    /// microphone's frames alone were ahead of the output's.
    step: (u64, f64, u32),
    ahead: f64,
    /// The same when all was well last; steps for and against `delay`.
    calm: f64,
    agreed: u32,
    doubted: u32,
    /// The last steps: by how much a microphone sample is late for the frame
    /// of the song heard when it was sung (seconds).
    late: [f64; KEPT],
    first: [f64; FIRST],
    seen: usize,
    /// What it was at first, and what the take is laid by.
    delay: f64,
    /// Frames still to be left out, once `wait` more are kept.
    surplus: f64,
    wait: usize,
    /// Frames of silence still to be put in.
    short: f64,
    gain: f32,
    last: f32,
}

impl InTime {
    pub(super) fn new(rate: u32) -> Self {
        InTime {
            rate: rate.max(1) as f64, take: NONE, written: 0, idle: 0, given: 0.0, told: false, step: (0, 0.0, 0), ahead: 0.0, calm: 0.0, agreed: 0, doubted: 0, late: [0.0; KEPT],
            first: [0.0; FIRST], seen: 0, delay: 0.0, surplus: 0.0, wait: 0, short: 0.0, gain: 1.0, last: 0.0,
        }
    }

    /// `frames` of a take have come from the microphone; first `put` gets
    /// the silence there has to be before them.
    pub(super) fn arrived(&mut self, s: &Shared, frames: usize, mut put: impl FnMut(f32)) {
        let (take, written, idle) = (s.take_generation.load(Relaxed), s.written.load(Relaxed), s.idle.load(Relaxed));
        if take != self.take {
            *self = InTime { take, written, idle, step: (written, 0.0, 0), ..InTime::new(self.rate as u32) };
        }
        let (out, into) = (s.out_latency_us.load(Relaxed), s.in_latency_us.load(Relaxed));
        let told = out > 0 && into > 0;
        let delay = if told { (out + into) as f64 / 1e6 } else { 0.0 };
        if told != self.told {
            (self.told, self.seen, self.step) = (told, 0, (written, 0.0, 0));
        }
        // The song stood: what was sung from when that was heard until it was
        // heard going on again does not belong to it.
        let stood = idle - std::mem::replace(&mut self.idle, idle);
        if stood > 0 {
            if self.surplus < 1.0 { self.wait = ((if self.seen > 0 { self.delay } else { delay }) * self.rate) as usize; }
            self.surplus += stood as f64 * self.rate / s.rate.max(1) as f64;
        }
        let secs = |frames: u64| frames as f64 / s.rate.max(1) as f64;
        self.ahead = self.given / self.rate - secs(written - self.written);
        self.step.1 += self.ahead + delay;
        self.step.2 += 1;
        if secs(written - self.step.0) >= STEP {
            let late = self.step.1 / self.step.2 as f64;
            self.step = (written, 0.0, 0);
            self.compare(late);
            if told { s.take_delay_us.store((self.delay * 1e6).max(1.0) as u64, Relaxed); }
        }
        self.given += frames as f64;
        let now = self.short.min(MOST as f64) as usize;
        for i in 0..now {
            // From where the voice broke off, without a click.
            let left = FADE.saturating_sub(i + 1) as f32 / FADE as f32;
            put(self.last * left);
        }
        if now > 0 {
            self.short -= now as f64;
            (self.gain, self.last) = (0.0, 0.0);
        }
    }

    fn compare(&mut self, late: f64) {
        self.late.rotate_left(1);
        self.late[KEPT - 1] = late;
        self.seen += 1;
        if self.seen <= FIRST {
            self.first[self.seen - 1] = late;
            let mut sorted = self.first;
            let sorted = &mut sorted[..self.seen];
            sorted.sort_unstable_by(f64::total_cmp);
            self.delay = sorted[self.seen / 2];
            (self.calm, self.agreed, self.doubted) = (self.ahead, self.seen as u32, 0);
            return;
        }
        let apart = if self.told { APART } else { APART_UNTOLD };
        let off = self.late.map(|l| l - self.delay);
        if !off.iter().all(|o| *o > apart) && !off.iter().all(|o| *o < -apart) {
            if off[KEPT - 1].abs() < apart / 2.0 { self.calm = self.ahead; }
            self.agreed = self.agreed.saturating_add(1);
            return;
        }
        let mut sorted = off;
        sorted.sort_unstable_by(f64::total_cmp);
        let off = (sorted[KEPT / 2 - 1] + sorted[KEPT / 2]) / 2.0;
        if (self.ahead - self.calm) / off < 0.3 {
            self.doubted += 1;
            if self.doubted > self.agreed.max(DOUBTED) {
                self.delay += off;
                (self.calm, self.agreed, self.doubted) = (self.ahead, self.doubted, 0);
            }
            return;
        }
        self.late.iter_mut().for_each(|l| *l -= off);
        self.doubted = 0;
        let frames = off * self.rate;
        self.given -= frames;
        self.calm = self.ahead - off;
        if frames > 0.0 {
            if self.surplus < 1.0 { self.wait = FADE; }
            self.surplus += frames;
        } else {
            self.short -= frames;
        }
    }

    /// A sample as it is to be kept, if it is.
    #[inline]
    pub(super) fn keep(&mut self, x: f32) -> Option<f32> {
        if self.surplus >= 1.0 {
            if self.wait == 0 {
                self.surplus -= 1.0;
                self.gain = 0.0;
                return None;
            }
            self.wait -= 1;
            self.gain = self.gain.min(self.wait as f32 / FADE as f32);
        } else if self.short >= 1.0 {
            // More silence than fits at once: the voice waits for its place.
            self.gain = 0.0;
        } else if self.gain < 1.0 {
            self.gain = (self.gain + 1.0 / FADE as f32).min(1.0);
        }
        self.last = x * self.gain;
        Some(self.last)
    }
}
