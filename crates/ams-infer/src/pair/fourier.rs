//! Short stretches of sound to spectra and back, as both networks want them:
//! a Hann window, every [`HOP`] samples.

use ams_core::{Error, Result};
use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub(super) const HOP: usize = 1024;

pub(super) struct Fourier {
    window: Vec<f32>,
    /// The same, so scaled that all windows over a sample undo the first.
    back: Vec<f32>,
    forward: Arc<dyn RealToComplex<f32>>,
    inverse: Arc<dyn ComplexToReal<f32>>,
    time: Vec<f32>,
    bins: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Fourier {
    /// `n`: samples of a stretch, a multiple of [`HOP`] and at least three.
    pub fn new(n: usize) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let (forward, inverse) = (planner.plan_fft_forward(n), planner.plan_fft_inverse(n));
        let window: Vec<f32> = (0..n).map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()) as f32).collect();
        // The squares of the windows add up to 3/8 of their number, and the
        // inverse transform is not divided by its length.
        let scale = 1.0 / (0.375 * (n / HOP) as f32 * n as f32);
        Fourier {
            back: window.iter().map(|w| w * scale).collect(),
            window,
            time: forward.make_input_vec(),
            bins: forward.make_output_vec(),
            scratch: vec![Complex32::default(); forward.get_scratch_len().max(inverse.get_scratch_len())],
            forward,
            inverse,
        }
    }

    pub fn spectrum(&mut self, x: &[f32]) -> Result<&[Complex32]> {
        for ((t, x), w) in self.time.iter_mut().zip(x).zip(&self.window) {
            *t = x * w;
        }
        let len = self.forward.get_scratch_len();
        self.forward.process_with_scratch(&mut self.time, &mut self.bins, &mut self.scratch[..len]).map_err(failed)?;
        Ok(&self.bins)
    }

    /// Add to `sum` the sound of the spectrum that `fill` writes over zeros.
    pub fn add_sound(&mut self, fill: impl FnOnce(&mut [Complex32]), sum: &mut [f32]) -> Result<()> {
        self.bins.fill(Complex32::default());
        fill(&mut self.bins);
        // Of a real sound it is real, and the transform insists.
        self.bins[0].im = 0.0;
        let len = self.inverse.get_scratch_len();
        self.inverse.process_with_scratch(&mut self.bins, &mut self.time, &mut self.scratch[..len]).map_err(failed)?;
        for ((s, t), w) in sum.iter_mut().zip(&self.time).zip(&self.back) {
            *s += t * w;
        }
        Ok(())
    }
}

fn failed(e: realfft::FftError) -> Error {
    Error::Invalid(format!("fft: {e}"))
}
