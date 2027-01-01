//! Where both networks hear a voice, the average of their results is closer
//! to the truth than either. Where only one hears one, it has nearly always
//! taken a guitar or a synthesizer for a voice, so what it found goes back
//! to the instruments.

use super::pcm::RATE;
use std::ops::Range;

/// Voices this close in level are both voices ...
const SAME_DB: f32 = -10.0;
/// ... and this far apart, only one of the networks hears one.
const APART_DB: f32 = -20.0;
/// Levels are compared per hundredth of a second, over one second.
const PER_SECOND: usize = 100;
const BLOCK: usize = RATE as usize / PER_SECOND;
const HALF: usize = PER_SECOND / 2;

/// The mean square of each hundredth of a second.
#[derive(Default)]
pub(super) struct Levels {
    done: Vec<f32>,
    sum: f32,
    count: usize,
}

impl Levels {
    pub fn push(&mut self, stereo: &[f32]) {
        for x in stereo {
            self.sum += x * x;
            self.count += 1;
            if self.count == 2 * BLOCK {
                self.done.push(self.sum / self.count as f32);
                (self.sum, self.count) = (0.0, 0);
            }
        }
    }

    pub fn finish(mut self) -> Vec<f32> {
        if self.count > 0 {
            self.done.push(self.sum / self.count as f32);
        }
        self.done
    }
}

/// The levels that decide about these frames of the song.
pub(super) fn reach(frames: Range<usize>, levels: usize) -> Range<usize> {
    (frames.start / BLOCK).saturating_sub(HALF)..(frames.end / BLOCK + HALF + 1).min(levels)
}

/// Per level: 1 where both voices are about as loud, 0 where one is far
/// below the other, over a second around it.
pub(super) fn agreement(a: &[f32], b: &[f32]) -> Vec<f32> {
    let window: Vec<f32> = (0..=2 * HALF).map(|i| 0.5 - 0.5 * (std::f32::consts::PI * i as f32 / HALF as f32).cos()).collect();
    let around = |e: &[f32], i: usize| -> f32 {
        let from = i.saturating_sub(HALF);
        let to = (i + HALF + 1).min(e.len());
        e[from..to].iter().zip(&window[from + HALF - i..]).map(|(e, w)| e * w).sum::<f32>() / HALF as f32 + 1e-12
    };
    (0..a.len().min(b.len()))
        .map(|i| {
            let (a, b) = (around(a, i), around(b, i));
            let apart = 10.0 * (a.min(b) / a.max(b)).log10();
            ((apart - APART_DB) / (SAME_DB - APART_DB)).clamp(0.0, 1.0)
        })
        .collect()
}

/// The agreement at one frame of the song, between the middles of the
/// hundredths around it.
pub(super) fn between(agreement: &[f32], frame: usize) -> f32 {
    let x = ((frame as f32 + 0.5) / BLOCK as f32 - 0.5).max(0.0);
    let last = agreement.len() - 1;
    let k = (x as usize).min(last);
    agreement[k] + (agreement[(k + 1).min(last)] - agreement[k]) * (x - k as f32).min(1.0)
}


/// The gain envelope follows both models. The mix of the two is adapted
/// much more slowly than the individual frequency weights.
pub(super) struct Window {
    pub gain: Vec<f32>,
    pub preserve: Vec<f32>,
    pub toward_second: Vec<f32>,
}

impl Window {
    pub fn new(gain: Vec<f32>) -> Self {
        Self { preserve: vec![0.; gain.len()], toward_second: vec![0.5; gain.len()], gain }
    }
}

/// Cross power is taken while the second voice goes to disk. Equal levels
/// alone cannot distinguish two different instruments from the same singer.
#[derive(Default)]
pub(super) struct Cross {
    dots: Vec<f32>,
    mix: Vec<f32>,
    buffer: Vec<i16>,
    at: usize,
    total: f32,
    energy: f32,
    n: usize,
}
impl Cross {
    pub fn push(&mut self, first: &mut super::Pcm, song: &mut super::Pcm, second: &[f32]) -> ams_core::Result<()> {
        self.buffer.resize(second.len(), 0);
        first.read(self.at as i64, &mut self.buffer)?;
        // Long blocks arrive in arbitrary sizes. Keep the tail of the
        // power and cross power sums on exactly the same 10 ms grid.
        let initial = self.n;
        for (&a, &b) in self.buffer.iter().zip(second) {
            self.total += a as f32 * (1.0 / 32768.) * b;
            self.n += 1;
            if self.n == 2 * BLOCK {
                self.dots.push(self.total / self.n as f32);
                self.total = 0.0;
                self.n = 0;
            }
        }
        song.read(self.at as i64, &mut self.buffer)?;
        self.at += second.len() / 2;
        let mut n = initial;
        for &sample in &self.buffer {
            let x = sample as f32 / 32768.;
            self.energy += x * x;
            n += 1;
            if n == 2 * BLOCK {
                self.mix.push(self.energy / n as f32);
                self.energy = 0.;
                n = 0;
            }
        }
        Ok(())
    }

    pub fn apply(mut self, first: &[f32], second: &[f32], gain: Vec<f32>) -> Window {
        let mut controls = Window::new(gain);
        if self.n > 0 {
            self.dots.push(self.total / self.n as f32);
            self.mix.push(self.energy / self.n as f32);
        }
        if self.dots.len() != controls.gain.len() { return controls; }
        fn window(half: usize) -> Vec<f32> {
            (0..=2*half).map(|i| 0.5 - 0.5 * (std::f32::consts::PI * i as f32 / half as f32).cos()).collect()
        }
        let (long,short) = (window(HALF), window(15));
        let coherence = |i: usize, w: &[f32]| {
            let half = w.len()/2;
            let from = i.saturating_sub(half);
            let to = (i + half + 1).min(self.dots.len());
            let (mut a, mut b, mut ab, mut mix) = (0., 0., 0., 0.);
            for j in from..to {
                let weight = w[j + half - i];
                a += weight * first[j];
                b += weight * second[j];
                ab += weight * self.dots[j];
                mix += weight * self.mix[j];
            }
            (ab / ((a*b).sqrt() + 1e-12), a, b, mix)
        };
        for (i, f) in controls.gain.iter_mut().enumerate() {
            if *f <= 0. { continue; }
            let (close, a, b, mix) = coherence(i,&short);
            let c = 0.4*coherence(i,&long).0 + 0.6*close;
            let trust = 0.20 + 0.80*((c - 0.17)/0.54).clamp(0.0,1.0);
            // When a singer dominates the recording (including doubles and
            // off-centre voices), the quieter estimate can have lost a whole
            // syllable. Ease off the spectral mask and prefer the fuller stem
            // only if the two waveforms are also in agreement.
            let fraction = if mix > 1e-10 { 0.86*((a.max(b) / mix - 0.43) / 0.44).clamp(0.,1.) } else { 0. };
            let scale = trust * (1. - fraction) + fraction;
            *f *= scale;
            controls.preserve[i] = fraction / scale;
            let agree = ((c - 0.1) / 0.32).clamp(0.,1.);
            controls.toward_second[i] = 0.5 + 0.475 * agree * ((b - a)*4. / (mix + 1e-12)).clamp(-1.,1.);
        }
        controls
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_the_dominant_voice_without_preferring_unrelated_instruments() {
        let check = |a: f32, b: f32, cross: f32| {
            let c = Cross { dots: vec![cross; 50], mix: vec![1.; 50], ..Default::default() };
            c.apply(&[a; 50], &[b; 50], vec![1.; 50])
        };
        let weak = check(0.15,0.15,0.);
        assert!(weak.gain[25] < 0.21 && weak.preserve[25] == 0.);
        let full = check(0.9,0.36,0.55);
        assert!(full.gain[25] > 0.98 && full.preserve[25] > 0.85 && full.toward_second[25] < 0.1);
        let swapped = check(0.36,0.9,0.55);
        assert!(swapped.toward_second[25] > 0.9);
        let discord = check(0.9,0.36,0.);
        assert_eq!(discord.toward_second[25],0.5);
    }
}
