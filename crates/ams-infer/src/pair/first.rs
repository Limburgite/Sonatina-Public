//! The first network, Spleeter's two stems: from the size of the spectrum
//! (4096 samples, up to 11 kHz, 512 of them = 11.9 s at a time) one half of
//! it guesses the voice's, the other the accompaniment's. Their squares give
//! the share of the voice in every spot of the song's spectrum.
//!
//! As its makers do it: one stretch of silence in front, blocks side by
//! side, nothing above 11 kHz.

use super::fourier::{Fourier, HOP};
use super::pcm::Pcm;
use super::{open, FIRST, SILENT};
use crate::runtime::rt;
use ams_core::{Error, Result};
use ort::session::Session;
use ort::value::TensorRef;
use realfft::num_complex::Complex32;
use std::path::Path;

const N: usize = 4096;
const BINS: usize = 1024;
const FRAMES: usize = 512;
/// Samples a block touches, and from one block to the next.
const LEN: usize = (FRAMES - 1) * HOP + N;
const STEP: usize = FRAMES * HOP;

pub(super) struct Net {
    /// `None` for the tests of what is around the networks: everything is voice.
    nets: Option<[Session; 2]>,
    fourier: Fourier,
}

impl Net {
    pub fn open(models: &Path, threads: usize) -> Result<Self> {
        let nets = [open(models, FIRST[0].0, threads)?, open(models, FIRST[1].0, threads)?];
        Ok(Net { nets: Some(nets), fourier: Fourier::new(N) })
    }

    #[cfg(test)]
    pub fn without() -> Self {
        Net { nets: None, fourier: Fourier::new(N) }
    }

    /// The voice of the whole song, piece by piece, to `out` (interleaved).
    /// `going` hears the share that is done and may end it. Returns the
    /// song's loudest sample.
    pub fn voice(
        &mut self, song: &mut Pcm, out: &mut dyn FnMut(&[f32]) -> Result<()>, going: &mut dyn FnMut(f32) -> Result<()>,
    ) -> Result<f32> {
        let frames = song.frames();
        let blocks = (frames + N).div_ceil(HOP).div_ceil(FRAMES);
        let mut x = vec![0.0f32; 2 * LEN];
        let mut y = vec![0.0f32; 2 * LEN];
        let mut spectra = vec![Complex32::default(); 2 * FRAMES * BINS];
        let mut sizes = vec![0.0f32; 2 * FRAMES * BINS];
        let mut shares = vec![1.0f32; 2 * FRAMES * BINS];
        let mut piece = Vec::with_capacity(2 * STEP);
        let mut loudest = 0.0f32;
        for block in 0..blocks {
            going(block as f32 / blocks as f32)?;
            let at = (block * STEP) as i64 - N as i64;
            let level = song.read_apart(at, &mut x)?;
            loudest = loudest.max(level);
            if level > SILENT {
                for (i, bins) in spectra.as_chunks_mut::<BINS>().0.iter_mut().enumerate() {
                    bins.copy_from_slice(&self.fourier.spectrum(&x[place(i)])?[..BINS]);
                }
                sizes.iter_mut().zip(&spectra).for_each(|(size, s)| *size = s.norm());
                if let Some(nets) = &mut self.nets {
                    shares_of_voice(nets, &sizes, &mut shares)?;
                }
                for (i, (bins, shares)) in spectra.as_chunks::<BINS>().0.iter().zip(shares.as_chunks::<BINS>().0).enumerate() {
                    self.fourier.add_sound(|s| s.iter_mut().zip(bins).zip(shares).for_each(|((s, b), k)| *s = b * k), &mut y[place(i)])?;
                }
            }
            // The next block adds nothing before its start.
            piece.clear();
            let (left, right) = y.split_at(LEN);
            let from = (-at).max(0) as usize;
            let to = (frames as i64 - at).clamp(from as i64, STEP as i64) as usize;
            piece.extend(left[from..to].iter().zip(&right[from..to]).flat_map(|(l, r)| [*l, *r]));
            out(&piece)?;
            for channel in y.as_chunks_mut::<LEN>().0 {
                channel.copy_within(STEP.., 0);
                channel[LEN - STEP..].fill(0.0);
            }
        }
        going(1.0)?;
        Ok(loudest)
    }
}

/// Where stretch `i` of a block lies: first all of the left channel.
fn place(i: usize) -> std::ops::Range<usize> {
    let from = i / FRAMES * LEN + i % FRAMES * HOP;
    from..from + N
}

fn shares_of_voice([voice, rest]: &mut [Session; 2], sizes: &[f32], shares: &mut [f32]) -> Result<()> {
    let input = || TensorRef::from_array_view(([2usize, 1, FRAMES, BINS], sizes)).map_err(rt);
    let (voice, rest) = (voice.run(ort::inputs![input()?]).map_err(rt)?, rest.run(ort::inputs![input()?]).map_err(rt)?);
    let (_, voice) = voice[0].try_extract_tensor::<f32>().map_err(rt)?;
    let (_, rest) = rest[0].try_extract_tensor::<f32>().map_err(rt)?;
    if voice.len() != shares.len() || rest.len() != shares.len() {
        return Err(Error::Invalid("the network's answer has the wrong size".into()));
    }
    let mut total = 0.0;
    for ((share, v), r) in shares.iter_mut().zip(voice).zip(rest) {
        let (v, r) = (v * v, r * r);
        *share = (v + 5e-11) / (v + r + 1e-10);
        total += *share;
    }
    if total.is_finite() { Ok(()) } else { Err(Error::Invalid("the network's answer is no number".into())) }
}
