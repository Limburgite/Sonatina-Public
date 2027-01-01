//! The second network, URKTV's fast v2: from the complex spectrum (6144
//! samples, up to 14.7 kHz, 256 of them = 5.9 s at a time) to the voice's.
//!
//! Blocks overlap by 6144 samples, whose outer halves know only one side and
//! are thrown away, as is usual for networks of this kind. The joins are
//! faded over a hundredth of a second or two so that none of them clicks.

use super::fourier::{Fourier, HOP};
use super::pcm::{Pcm, RATE};
use super::{open, SECOND};
use crate::runtime::rt;
use ams_core::{Error, Result};
use ort::session::Session;
use ort::value::TensorRef;
use std::ops::Range;
use std::path::Path;

const N: usize = 6144;
const BINS: usize = 2048;
const FRAMES: usize = 256;
/// Samples of a block, thrown away at each end, and from block to block.
const LEN: usize = (FRAMES - 1) * HOP;
const TRIM: usize = N / 2;
const STEP: usize = LEN - 2 * TRIM;
/// How long two blocks sound together at a join.
const FADE: usize = 1024;

pub(super) fn blocks(frames: usize) -> usize {
    frames.div_ceil(STEP)
}

/// The part of the song that block `i` gives.
pub(super) fn span(i: usize, frames: usize) -> Range<usize> {
    (i * STEP).saturating_sub(FADE / 2)..((i + 1) * STEP + FADE / 2).min(frames)
}

/// Above 11 kHz the first network hears nothing. In the average of both that
/// would leave half of every "s" to the instruments: there this one counts
/// twice, with a soft edge of 230 Hz. The gate may listen to the doubled
/// voice as well: that changes the result by -46 dB and less.
pub(super) fn highs_twice() -> Vec<f32> {
    let hz = RATE as f32 / N as f32;
    (0..BINS).map(|b| 1.0 + ((b as f32 * hz - 11_025.0) / 230.0 + 0.5).clamp(0.0, 1.0)).collect()
}

pub(super) struct Net {
    /// `None` for the tests of what is around the network: everything is voice.
    net: Option<Session>,
    fourier: Fourier,
    /// What each bin of the answer is multiplied by.
    gains: Vec<f32>,
}

impl Net {
    pub fn open(models: &Path, threads: usize, gains: Vec<f32>) -> Result<Self> {
        Ok(Net { net: Some(open(models, SECOND.0, threads)?), fourier: Fourier::new(N), gains })
    }

    #[cfg(test)]
    pub fn without() -> Self {
        Net { net: None, fourier: Fourier::new(N), gains: vec![1.0; BINS] }
    }

    /// The voice of the whole song, piece by piece, to `out` (interleaved);
    /// silence in the blocks that are not `wanted`. `going` hears the share
    /// that is done and may end it.
    pub fn voice(
        &mut self, song: &mut Pcm, wanted: &[bool], out: &mut dyn FnMut(&[f32]) -> Result<()>, going: &mut dyn FnMut(f32) -> Result<()>,
    ) -> Result<()> {
        let frames = song.frames();
        let last = blocks(frames).saturating_sub(1);
        let mut x = vec![0.0f32; 2 * LEN];
        // Two channels, each with the N / 2 samples before and after it that
        // the first and the last stretch reach into.
        let mut y = vec![0.0f32; 2 * (LEN + N)];
        let mut spectra = vec![0.0f32; 4 * BINS * FRAMES];
        let mut tail = vec![0.0f32; 2 * FADE];
        let mut piece = Vec::with_capacity(2 * (STEP + FADE));
        let (all, mut done) = (wanted.iter().filter(|w| **w).count().max(1), 0);
        for (block, wanted) in wanted.iter().enumerate() {
            // The last block sees real sound before it, not silence after it.
            let at = ((block * STEP) as i64).min((frames + 2 * TRIM) as i64 - LEN as i64).max(0) - TRIM as i64;
            y.fill(0.0);
            if *wanted {
                going(done as f32 / all as f32)?;
                song.read_apart(at, &mut x)?;
                self.block(&x, &mut spectra, &mut y)?;
                done += 1;
            }
            let from = span(block, frames).start;
            let to = if block == last { frames } else { (block + 1) * STEP - FADE / 2 };
            let (left, right) = y.split_at(LEN + N);
            let place = |frame: usize| (frame as i64 - at) as usize + N / 2;
            let fading = if block == 0 { 0 } else { FADE };
            piece.clear();
            for frame in from..to {
                let (i, k) = (frame - from, place(frame));
                let (mut l, mut r) = (left[k], right[k]);
                if i < fading {
                    let rise = rise(i);
                    (l, r) = (l * rise + tail[2 * i], r * rise + tail[2 * i + 1]);
                }
                piece.extend([l, r]);
            }
            out(&piece)?;
            if block < last {
                for (i, t) in tail.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let (k, fall) = (place(to + i), 1.0 - rise(i));
                    (t[0], t[1]) = (left[k] * fall, right[k] * fall);
                }
            }
        }
        going(1.0)
    }

    /// `x`: two channels of `LEN` samples; the voice is added to `y`.
    fn block(&mut self, x: &[f32], spectra: &mut [f32], y: &mut [f32]) -> Result<()> {
        const PLANE: usize = BINS * FRAMES;
        let mut wide = Vec::with_capacity(LEN + N);
        for (x, planes) in x.as_chunks::<LEN>().0.iter().zip(spectra.as_chunks_mut::<{ 2 * PLANE }>().0) {
            // Mirrored at both ends, as in training.
            wide.clear();
            wide.extend(x[1..=N / 2].iter().rev());
            wide.extend_from_slice(x);
            wide.extend(x[LEN - 1 - N / 2..LEN - 1].iter().rev());
            let (re, im) = planes.split_at_mut(PLANE);
            for t in 0..FRAMES {
                let bins = self.fourier.spectrum(&wide[t * HOP..t * HOP + N])?;
                for (b, s) in bins[..BINS].iter().enumerate() {
                    (re[b * FRAMES + t], im[b * FRAMES + t]) = (s.re, s.im);
                }
            }
        }
        let Net { net, fourier, gains } = self;
        let mut add = |spectra: &[f32]| -> Result<()> {
            for (y, planes) in y.as_chunks_mut::<{ LEN + N }>().0.iter_mut().zip(spectra.as_chunks::<{ 2 * PLANE }>().0) {
                let (re, im) = planes.split_at(PLANE);
                for t in 0..FRAMES {
                    fourier.add_sound(
                        |s| for (b, gain) in gains.iter().enumerate() {
                            (s[b].re, s[b].im) = (re[b * FRAMES + t] * gain, im[b * FRAMES + t] * gain);
                        },
                        &mut y[t * HOP..t * HOP + N],
                    )?;
                }
            }
            if y.iter().sum::<f32>().is_finite() { Ok(()) } else { Err(Error::Invalid("the network's answer is no number".into())) }
        };
        let Some(net) = net else { return add(spectra) };
        let input = TensorRef::from_array_view(([1usize, 4, BINS, FRAMES], &*spectra)).map_err(rt)?;
        let answer = net.run(ort::inputs![input]).map_err(rt)?;
        let (_, answer) = answer[0].try_extract_tensor::<f32>().map_err(rt)?;
        if answer.len() != 4 * PLANE {
            return Err(Error::Invalid("the network's answer has the wrong size".into()));
        }
        add(answer)
    }
}

/// How far the new block has come in at sample `i` of a join.
fn rise(i: usize) -> f32 {
    (i as f32 + 0.5) / FADE as f32
}
