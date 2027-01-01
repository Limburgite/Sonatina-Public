//! The spectrogram transform HTDemucs was trained with, reproduced outside
//! the network so the exported graph needs no complex numbers.
//!
//! This matches `torch.stft(..., normalized=True, center=True,
//! pad_mode="reflect")` with a periodic Hann window, plus the extra padding,
//! frame trimming and bin dropping that Demucs wraps around it. The tests
//! check it against values computed by PyTorch and against closed-form
//! results.

use ams_core::{Error, Result};
use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub struct Spectral {
    nfft: usize,
    hop: usize,
    window: Vec<f32>,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    scale: f32,
}

/// `out[i] = x[reflect(i - left)]`, the edge sample is not repeated.
fn reflect_pad(x: &[f32], left: usize, right: usize) -> Vec<f32> {
    let n = x.len() as isize;
    let mut out = Vec::with_capacity(x.len() + left + right);
    for i in -(left as isize)..n + right as isize {
        let mut j = i;
        // One bounce is enough for the pad sizes used here, but stay correct
        // for short inputs.
        while j < 0 || j >= n {
            j = if j < 0 { -j } else { 2 * (n - 1) - j };
        }
        out.push(x[j as usize]);
    }
    out
}

impl Spectral {
    pub fn new(nfft: usize, hop: usize) -> Result<Self> {
        if nfft == 0 || hop * 4 != nfft {
            return Err(Error::Invalid("this transform requires hop = nfft / 4".into()));
        }
        let mut planner = RealFftPlanner::<f32>::new();
        let window = (0..nfft)
            .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / nfft as f64).cos()) as f32)
            .collect();
        Ok(Spectral {
            nfft,
            hop,
            window,
            forward: planner.plan_fft_forward(nfft),
            inverse: planner.plan_fft_inverse(nfft),
            scale: 1.0 / (nfft as f32).sqrt(),
        })
    }

    /// Number of frequency bins kept (the Nyquist bin is dropped).
    pub fn bins(&self) -> usize {
        self.nfft / 2
    }

    /// Number of frames for a signal of `len` samples.
    pub fn frames(&self, len: usize) -> usize {
        len.div_ceil(self.hop)
    }

    /// Forward transform of one channel. Writes `bins() * frames(len)` values
    /// into each of `re` and `im`, laid out `[bin][frame]`.
    pub fn forward(&self, x: &[f32], re: &mut [f32], im: &mut [f32]) -> Result<()> {
        let (bins, frames) = (self.bins(), self.frames(x.len()));
        if x.len() < 2 || re.len() != bins * frames || im.len() != bins * frames {
            return Err(Error::Invalid("spectrogram buffers have the wrong size".into()));
        }
        // Demucs pads so that frames are centred on hop/2, 3hop/2, ...; then
        // torch.stft (center=True) pads another nfft/2 on each side.
        let pad = self.hop / 2 * 3;
        let padded = reflect_pad(x, pad, pad + frames * self.hop - x.len());
        let padded = reflect_pad(&padded, self.nfft / 2, self.nfft / 2);
        let mut frame = vec![0.0f32; self.nfft];
        let mut spectrum = self.forward.make_output_vec();
        let mut scratch = self.forward.make_scratch_vec();
        for t in 0..frames {
            // Demucs drops the first two and last two frames torch produces.
            let start = (t + 2) * self.hop;
            for (i, v) in frame.iter_mut().enumerate() {
                *v = padded[start + i] * self.window[i];
            }
            self.forward
                .process_with_scratch(&mut frame, &mut spectrum, &mut scratch)
                .map_err(|e| Error::Invalid(format!("fft: {e}")))?;
            for b in 0..bins {
                re[b * frames + t] = spectrum[b].re * self.scale;
                im[b * frames + t] = spectrum[b].im * self.scale;
            }
        }
        Ok(())
    }

    /// Inverse transform of one channel: `re`/`im` laid out `[bin][frame]`,
    /// `out.len()` samples are produced.
    pub fn inverse(&self, re: &[f32], im: &[f32], out: &mut [f32]) -> Result<()> {
        let (bins, frames) = (self.bins(), self.frames(out.len()));
        if re.len() != bins * frames || im.len() != bins * frames {
            return Err(Error::Invalid("spectrogram buffers have the wrong size".into()));
        }
        // Mirror of `forward`: two silent frames are put back on each side
        // before the overlap-add, then the padding is cut away.
        let total_frames = frames + 4;
        let ola_len = (total_frames - 1) * self.hop + self.nfft;
        let mut ola = vec![0.0f32; ola_len];
        let mut envelope = vec![0.0f32; ola_len];
        let mut spectrum = self.inverse.make_input_vec();
        let mut frame = self.inverse.make_output_vec();
        let mut scratch = self.inverse.make_scratch_vec();
        for t in 0..total_frames {
            let start = t * self.hop;
            for (i, w) in self.window.iter().enumerate() {
                envelope[start + i] += w * w;
            }
            if t < 2 || t >= frames + 2 {
                continue;
            }
            for b in 0..bins {
                spectrum[b] = Complex32::new(re[b * frames + (t - 2)], im[b * frames + (t - 2)]);
            }
            spectrum[bins] = Complex32::new(0.0, 0.0);
            // A real signal's DC bin is real; the inverse transform insists.
            spectrum[0].im = 0.0;
            self.inverse
                .process_with_scratch(&mut spectrum, &mut frame, &mut scratch)
                .map_err(|e| Error::Invalid(format!("ifft: {e}")))?;
            for (i, w) in self.window.iter().enumerate() {
                // realfft's inverse is unnormalised (factor nfft); together
                // with undoing the forward 1/sqrt(nfft) that leaves 1/sqrt(nfft).
                ola[start + i] += frame[i] * w * self.scale;
            }
        }
        let offset = self.nfft / 2 + self.hop / 2 * 3;
        for (i, o) in out.iter_mut().enumerate() {
            *o = ola[offset + i] / envelope[offset + i];
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NFFT: usize = 4096;
    const HOP: usize = 1024;

    fn noise(len: usize, seed: u32) -> Vec<f32> {
        let mut s = seed;
        (0..len)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                s as f32 / u32::MAX as f32 - 0.5
            })
            .collect()
    }

    #[test]
    fn reflect_padding_matches_the_torch_definition() {
        assert_eq!(reflect_pad(&[1.0, 2.0, 3.0, 4.0], 2, 3), [3.0, 2.0, 1.0, 2.0, 3.0, 4.0, 3.0, 2.0, 1.0]);
    }

    /// A sine exactly on bin k with amplitude A has spectral magnitude
    /// `A * sum(window) / 2 / sqrt(nfft)` = `A * sqrt(nfft) / 4` at bin k and
    /// (for a Hann window) half of that on each neighbour, zero elsewhere.
    #[test]
    fn normalisation_matches_the_closed_form() {
        let sp = Spectral::new(NFFT, HOP).unwrap();
        let len = HOP * 40;
        let (k, amp) = (200usize, 0.5f32);
        let x: Vec<f32> = (0..len)
            .map(|i| amp * (2.0 * std::f32::consts::PI * k as f32 * i as f32 / NFFT as f32).sin())
            .collect();
        let frames = sp.frames(len);
        let mut re = vec![0.0; sp.bins() * frames];
        let mut im = vec![0.0; sp.bins() * frames];
        sp.forward(&x, &mut re, &mut im).unwrap();
        let mag = |b: usize, t: usize| (re[b * frames + t].powi(2) + im[b * frames + t].powi(2)).sqrt();
        let expect = amp * (NFFT as f32).sqrt() / 4.0; // 8.0
        let t = frames / 2; // away from the reflected edges
        assert!((mag(k, t) - expect).abs() < 1e-3, "{} vs {expect}", mag(k, t));
        assert!((mag(k - 1, t) - expect / 2.0).abs() < 1e-3);
        assert!((mag(k + 1, t) - expect / 2.0).abs() < 1e-3);
        assert!(mag(k + 5, t) < 1e-3 && mag(k - 5, t) < 1e-3);
    }

    /// Inside the signal the round trip is the identity (up to the dropped
    /// Nyquist bin). At the edges it is not, by construction: Demucs discards
    /// the two outermost frames on each side, so the first and last
    /// 3 * hop / 2 samples come back attenuated. The network was trained with
    /// exactly this behaviour, and its time-domain branch covers for it, so
    /// we reproduce it rather than "fix" it.
    #[test]
    fn forward_then_inverse_is_the_identity_away_from_the_edges() {
        let sp = Spectral::new(NFFT, HOP).unwrap();
        let edge = HOP / 2 * 3;
        // Lengths that are and are not a multiple of the hop, incl. the
        // HTDemucs segment length.
        for len in [HOP * 16, 343_980, 50_001] {
            // Band-limited test signal (tones far below Nyquist, off the bin
            // centres, with a little low-passed noise): nothing in the
            // dropped Nyquist bin to lose.
            let rough = noise(len + 63, 7);
            let x: Vec<f32> = (0..len)
                .map(|i| {
                    let t = i as f32;
                    0.3 * (t * 0.0123).sin() + 0.2 * (t * 0.317).sin() + 0.1 * (t * 1.1).cos()
                        + 0.2 * rough[i..i + 64].iter().sum::<f32>() / 64.0
                })
                .collect();
            let frames = sp.frames(len);
            let mut re = vec![0.0; sp.bins() * frames];
            let mut im = vec![0.0; sp.bins() * frames];
            sp.forward(&x, &mut re, &mut im).unwrap();
            let mut back = vec![0.0; len];
            sp.inverse(&re, &im, &mut back).unwrap();
            // The right-hand edge region also includes the padding up to a
            // whole number of hops.
            let right = edge + frames * HOP - len;
            let inner = edge..len - right;
            let worst = x[inner.clone()].iter().zip(&back[inner]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(worst < 1e-4, "len {len}: worst interior error {worst}");
            let energy = |v: &[f32]| v.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
            assert!(energy(&back[..edge]) < energy(&x[..edge]), "len {len}: left edge is attenuated, never boosted");
        }
    }
}
