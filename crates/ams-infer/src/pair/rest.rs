//! The accompaniment: what is left of the song without the voice.
//!
//! The song minus the voice still holds what the networks did not dare to
//! call a voice, and that is heard: a faint singer behind one's own singing,
//! and in the finished recording. So where a spot of the spectrum belongs
//! mostly to the voice it is taken out altogether, and where it is shared it
//! is divided in the voice's favour, most of all among the sounds of s and
//! sh, which the networks find worst. Above what they know the voice is
//! assumed to have the share it has just below.
//!
//! Where nobody sings the accompaniment stays the song, bit for bit.
//!
//! Tried with twelve songs of known parts (singers with doubles, echo and
//! reverb over four kinds of band): spots in which the singer could still be
//! heard went from 22 to 14 % with the first network alone and from 15 to
//! 7 % with both, at 0.5 and 1.4 dB less likeness to the true accompaniment.
//! In the finished song, under another singer: from 15 to 10 and from 9 to
//! 4 %.
//!
//! The voice itself keeps the networks' own share: it is what the melody,
//! the score and the lyrics are taken from.

use super::fourier::{Fourier, HOP};
use super::pcm::{Pcm, RATE};
use ams_core::Result;
use realfft::num_complex::Complex32;

const N: usize = 4096;
const BINS: usize = N / 2 + 1;
/// Frames before and after a piece that its spectra reach into.
pub(super) const AROUND: usize = N - HOP;
pub(super) const PIECE: usize = 32 * HOP;
const LEN: usize = PIECE + 2 * AROUND;

/// Hz. The networks' own range ends a little above.
const TOP: f32 = 10_700.0;
/// The range whose share goes on above it.
const BELOW: f32 = 5_000.0;
/// A voice under -80 dB of full scale is none.
const NONE: f32 = 1e-4;

fn bin(hz: f32) -> f32 {
    hz * N as f32 / RATE as f32
}

pub(super) struct Rest {
    fourier: Fourier,
    /// Two channels, one behind the other.
    song: Vec<f32>,
    voice: Vec<f32>,
    out: Vec<f32>,
    air: Vec<f32>,
    spectra: [Vec<Complex32>; 4],
    /// What the voice gets on top, above the networks' range.
    more: [Vec<Complex32>; 2],
    /// How much more a voice counts than instruments of the same strength.
    favour: Vec<f32>,
    keep: Vec<f32>,
    sung: Vec<bool>,
    /// What the voice's share below says about the top: all, or half where
    /// the second network has heard some of it.
    reach: f32,
}

impl Rest {
    pub fn new(both: bool) -> Self {
        let points: [(f32, f32); 4] = if both { [(150.0, 1.3), (350.0, 2.5), (3000.0, 2.5), (5000.0, 6.0)] } else { [(150.0, 1.0), (350.0, 2.0), (3000.0, 2.0), (5000.0, 6.0)] };
        let height = |hz: f32| (hz + 30.0).log2();
        let favour = (0..BINS).map(|k| {
            let hz = k as f32 * RATE as f32 / N as f32;
            let at = points.iter().position(|p| p.0 > hz);
            match at {
                None => points[3].1,
                Some(0) => points[0].1,
                Some(i) => {
                    let (a, b) = (points[i - 1], points[i]);
                    a.1 + (b.1 - a.1) * (height(hz) - height(a.0)) / (height(b.0) - height(a.0))
                }
            }
        }).collect();
        Rest {
            fourier: Fourier::new(N),
            song: vec![0.0; 2 * LEN],
            voice: vec![0.0; 2 * LEN],
            out: vec![0.0; 2 * LEN],
            air: vec![0.0; 2 * LEN],
            spectra: std::array::from_fn(|_| vec![Complex32::default(); BINS]),
            more: std::array::from_fn(|_| vec![Complex32::default(); BINS]),
            favour,
            keep: vec![1.0; BINS],
            sung: Vec::new(),
            reach: if both { 0.5 } else { 1.0 },
        }
    }

    /// The accompaniment to `rest` from frame `at` of the song on, and the
    /// voice with its sounds above the networks' range to `whole`. `voice`:
    /// as the networks gave it, [`AROUND`] frames more on each side.
    pub fn read(&mut self, song: &mut Pcm, voice: &[i16], at: usize, whole: &mut [i16], rest: &mut [i16]) -> Result<()> {
        debug_assert!(at.is_multiple_of(HOP) && rest.len() <= 2 * PIECE && voice.len() == 2 * LEN && whole.len() == rest.len());
        let frames = rest.len() / 2;
        song.read_apart(at as i64 - AROUND as i64, &mut self.song)?;
        for (i, v) in voice.iter().enumerate() {
            self.voice[i / 2 + i % 2 * LEN] = *v as f32 / 32_768.0;
        }
        self.out.fill(0.0);
        self.air.fill(0.0);
        self.sung.clear();
        let (from, top, full) = (bin(BELOW) as usize, bin(TOP) as usize, bin(TOP + 250.0));
        for start in (0..frames + AROUND).step_by(HOP) {
            let sung = [0, LEN].iter().any(|c| self.voice[c + start..c + start + N].iter().any(|v| v.abs() > NONE));
            self.sung.push(sung);
            for (i, s) in self.spectra.iter_mut().enumerate() {
                let sound = if i < 2 { &self.song } else { &self.voice };
                let x = start + i % 2 * LEN;
                s.copy_from_slice(self.fourier.spectrum(&sound[x..x + N])?);
            }
            let [left, right, sung_left, sung_right] = &mut self.spectra;
            let power = |a: &[Complex32], b: &[Complex32]| a.iter().chain(b).map(|x| x.norm_sqr()).sum::<f32>();
            // Of the top, as much as of what is just below.
            let share = if sung {
                (power(&sung_left[from..top], &sung_right[from..top]) / (power(&left[from..top], &right[from..top]) + 1e-9)).clamp(0.0, 1.0).powf(0.8)
            } else { 0.0 };
            for k in 0..BINS {
                let above = ((k as f32 - top as f32) / (full - top as f32)).clamp(0.0, 1.0) * self.reach;
                if above > 0.0 {
                    for (more, (song, voice)) in self.more.iter_mut().zip([(&*left, &mut *sung_left), (&*right, &mut *sung_right)]) {
                        more[k] = (song[k] * share - voice[k]) * above;
                        voice[k] += more[k];
                    }
                }
                let voice = (sung_left[k].norm_sqr() + sung_right[k].norm_sqr()) * self.favour[k];
                let other = (left[k] - sung_left[k]).norm_sqr() + (right[k] - sung_right[k]).norm_sqr();
                self.keep[k] = if sung { (other + 1e-12) / (voice + other + 1e-12) } else { 1.0 };
            }
            for (c, song) in [&*left, &*right].into_iter().enumerate() {
                let place = c * LEN + start..c * LEN + start + N;
                let (keep, more) = (&self.keep, &self.more[c]);
                self.fourier.add_sound(|s| s.iter_mut().zip(song).zip(keep).for_each(|((s, x), k)| *s = x * k), &mut self.out[place.clone()])?;
                if sung {
                    self.fourier.add_sound(|s| s.copy_from_slice(more), &mut self.air[place])?;
                }
            }
        }
        for hop in 0..frames.div_ceil(HOP) {
            let sung = self.sung[hop..(hop + N / HOP).min(self.sung.len())].contains(&true);
            for i in hop * HOP..((hop + 1) * HOP).min(frames) {
                for c in 0..2 {
                    let x = c * LEN + AROUND + i;
                    rest[2 * i + c] = (if sung { self.out[x] } else { self.song[x] } * 32_768.0).round() as i16;
                    whole[2 * i + c] = (voice[2 * (AROUND + i) + c] as f32 + if sung { self.air[x] * 32_768.0 } else { 0.0 }).round() as i16;
                }
            }
        }
        Ok(())
    }
}
