//! What a phone does for the singer that nobody has to set: a voice picked up
//! faintly (a phone's microphone at arm's length is) is made as loud in the
//! headphones as the music needs it, and the reverb steps back while somebody
//! sings, to come forward between the phrases. Both only follow the voice's
//! level; they add no delay and never touch the take.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Where a voice is heard over music mastered as usual (RMS, dBFS).
const GOAL: f32 = -20.0;
/// No more than this: the room and the headphones' own sound come up as well.
const MOST: f32 = 12.0;
/// Quieter than this (dBFS) is no voice, and neither is what stands out less
/// than this (dB) from the steady sound of the room.
const FAINTEST: f32 = -52.0;
const STANDS_OUT: f32 = 10.0;
/// Down by this much from where it was, the voice has ended.
const ENDS: f32 = 18.0;
/// Looks (10 ms) before the room is known.
const BEGINS: u32 = 10;
/// dB per second, up and down.
const UP: f32 = 4.0;
const DOWN: f32 = 20.0;
/// The reverb while somebody sings (-4 dB), and how it gets there and back.
const BACK: f32 = 0.63;
const BACK_MS: f32 = 60.0;
const FORTH_MS: f32 = 350.0;

/// What the last voice needed, for the next song to begin with.
static LAST: AtomicU32 = AtomicU32::new(0);

pub(crate) struct Care {
    rate: f32,
    /// Samples between two looks, and until the next.
    stride: usize,
    left: usize,
    power: f32,
    follow: f32,
    looks: u32,
    /// dBFS: the room, and the voice while it sounds.
    room: f32,
    voice: Option<f32>,
    lift: f32,
    gain: f32,
    wanted_gain: f32,
    glide: f32,
    space: f32,
    wanted_space: f32,
    space_glide: f32,
}

impl Care {
    pub(crate) fn new(rate: u32) -> Self { Self::from(rate, f32::from_bits(LAST.load(Relaxed))) }

    fn from(rate: u32, lift: f32) -> Self {
        let rate = rate.max(1) as f32;
        let lift = if lift.is_finite() { lift.clamp(0.0, MOST) } else { 0.0 };
        Care {
            rate, stride: (rate * 0.01) as usize + 1, left: 1, power: 0.0, follow: 1.0 - (-1.0 / (0.015 * rate)).exp(),
            looks: 0, room: 0.0, voice: None, lift, gain: 10f32.powf(lift / 20.0), wanted_gain: 10f32.powf(lift / 20.0),
            glide: 1.0 - (-1.0 / (0.02 * rate)).exp(), space: 1.0, wanted_space: 1.0, space_glide: 0.0,
        }
    }

    /// The voice as it is to go into the effects, and how much of their
    /// space is to be heard (1 = all that was asked for).
    #[inline]
    pub(crate) fn process(&mut self, x: f32) -> (f32, f32) {
        self.power += (x * x - self.power) * self.follow;
        self.left -= 1;
        if self.left == 0 { self.look(); }
        self.gain += (self.wanted_gain - self.gain) * self.glide;
        self.space += (self.wanted_space - self.space) * self.space_glide;
        (x * self.gain, self.space)
    }

    fn look(&mut self) {
        self.left = self.stride;
        let secs = self.stride as f32 / self.rate;
        if !self.power.is_finite() { self.power = 0.0; }
        let level = 10.0 * self.power.max(1e-12).log10();
        self.looks = self.looks.saturating_add(1);
        if self.looks < BEGINS { return; }
        // Who sings from the first moment is taken for the room until the
        // first breath: rests bring it down to what it is at once.
        self.room = if self.looks == BEGINS { level } else if level < self.room { self.room + (level - self.room) * 0.1 } else { (self.room + 3.0 * secs).min(level) }.max(-90.0);
        let sings = level > FAINTEST.max(self.room + STANDS_OUT);
        let sounds = sings && self.voice.is_none_or(|v| level > v - ENDS);
        self.wanted_space = if sounds { BACK } else { 1.0 };
        self.space_glide = 1000.0 / (if sounds { BACK_MS } else { FORTH_MS } * self.rate);
        // Too loud is too loud, whoever it is.
        if !sings && level + self.lift < GOAL + 3.0 { return; }
        // The loud parts count: quickly up to them, slowly away from them.
        let voice = self.voice.get_or_insert(level);
        let secs_to = if level > *voice { 0.2 } else { 3.0 };
        *voice += (level - *voice) * (secs / secs_to);
        self.lift += ((GOAL - *voice).clamp(0.0, MOST) - self.lift).clamp(-DOWN * secs, UP * secs);
        self.wanted_gain = 10f32.powf(self.lift / 20.0);
        LAST.store(self.lift.to_bits(), Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RATE: u32 = 48_000;

    fn sung(secs: f32, rms_db: f32) -> Vec<f32> {
        // A breath of 0.4 s, a phrase of 1.6 s.
        let amp = 10f32.powf(rms_db / 20.0) * 2f32.sqrt();
        (0..(secs * RATE as f32) as usize).map(|i| {
            let t = i as f32 / RATE as f32;
            let on = if t % 2.0 >= 0.4 { 1.0 } else { 0.0 };
            let hiss = ((i as u32).wrapping_mul(2_654_435_761) >> 16) as f32 / 32_768.0 - 1.0;
            amp * on * (std::f32::consts::TAU * 220.0 * t).sin() + 0.0004 * hiss
        }).collect()
    }
    fn db(x: &[f32]) -> f32 { 10.0 * (x.iter().map(|x| x * x).sum::<f32>() / x.len() as f32).log10() }

    #[test]
    fn a_faint_voice_becomes_as_loud_as_the_music_needs_and_a_loud_one_stays() {
        for (level, heard) in [(-30.0, GOAL), (-26.0, GOAL), (-40.0, -28.0), (-15.0, -15.0)] {
            let mut care = Care::from(RATE, 0.0);
            let y: Vec<f32> = sung(12.0, level).into_iter().map(|x| care.process(x).0).collect();
            let phrase = &y[(10.6 * RATE as f32) as usize..(11.8 * RATE as f32) as usize];
            assert!((db(phrase) - heard).abs() < 1.0, "{level}: {}", db(phrase));
        }
    }

    #[test]
    fn it_begins_where_the_last_song_ended_and_a_louder_microphone_is_turned_down_at_once() {
        let mut care = Care::from(RATE, 12.0);
        let y: Vec<f32> = sung(2.0, -18.0).into_iter().map(|x| care.process(x).0).collect();
        assert!(db(&y[RATE as usize * 40 / 100..RATE as usize * 42 / 100]) > -10.0);
        assert!((db(&y[(1.6 * RATE as f32) as usize..(1.9 * RATE as f32) as usize]) + 18.0).abs() < 0.6);
    }

    #[test]
    fn a_room_without_a_singer_is_not_made_louder() {
        for noise in [0.001f32, 0.02] {
            let mut care = Care::from(RATE, 0.0);
            for i in 0..RATE * 30 {
                let hiss = (i.wrapping_mul(2_654_435_761) >> 16) as f32 / 32_768.0 - 1.0;
                care.process(noise * hiss);
            }
            assert!(care.lift < 3.0, "{noise}: {}", care.lift);
        }
    }

    #[test]
    fn the_space_steps_back_for_the_voice_and_returns_after_it_without_a_jump() {
        let mut care = Care::from(RATE, 0.0);
        let space: Vec<f32> = sung(4.0, -20.0).into_iter().map(|x| care.process(x).1).collect();
        let at = |t: f32| space[(t * RATE as f32) as usize];
        assert!(at(1.9) < BACK + 0.02 && at(2.35) > 0.8, "{} {}", at(1.9), at(2.35));
        assert!(space.windows(2).all(|w| (w[1] - w[0]).abs() < 0.001));
    }
}
