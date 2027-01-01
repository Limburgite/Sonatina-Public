//! Streaming sample-rate conversion (band-limited sinc, via rubato).
//!
//! Wraps the block-based resampler so callers can push arbitrary chunk sizes
//! and get output exactly `round(input_frames * ratio)` frames long.
//!
//! Timing: rubato 0.16's `SincFixedIn` does not delay its output by
//! `output_delay()` frames as its documentation suggests. Measured with a
//! sine fit, the output lags the input by a constant
//! `ratio * (1 - 1/OVERSAMPLING) - 1` output frames. We drop the whole-frame part of that lag; what remains is
//! below one output frame and is reported by [`StreamResampler::residual_lag`].
//! The tests pin this model, so a rubato upgrade that changes it fails loudly.

use ams_core::{Error, Result};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};

const CHUNK: usize = 1024;
const OVERSAMPLING: usize = 256;

pub struct StreamResampler {
    inner: SincFixedIn<f32>,
    channels: usize,
    ratio: f64,
    pending: Vec<Vec<f32>>,
    delay_left: usize,
    frames_in: u64,
    frames_out: u64,
}

impl StreamResampler {
    pub fn new(from_rate: u32, to_rate: u32, channels: usize) -> Result<Self> {
        if from_rate == 0 || to_rate == 0 || channels == 0 {
            return Err(Error::Invalid("resampler needs non-zero rates and channels".into()));
        }
        let ratio = to_rate as f64 / from_rate as f64;
        let params = SincInterpolationParameters {
            sinc_len: 256,
            f_cutoff: 0.95,
            interpolation: SincInterpolationType::Cubic,
            oversampling_factor: OVERSAMPLING,
            window: WindowFunction::BlackmanHarris2,
        };
        let inner = SincFixedIn::<f32>::new(ratio, 1.0, params, CHUNK, channels)
            .map_err(|e| Error::Invalid(format!("resampler: {e}")))?;
        let delay_left = (ratio - 1.0).round().max(0.0) as usize;
        Ok(StreamResampler {
            inner,
            channels,
            ratio,
            pending: vec![Vec::with_capacity(CHUNK * 2); channels],
            delay_left,
            frames_in: 0,
            frames_out: 0,
        })
    }

    /// Remaining lag of the output relative to the input, in output frames
    /// (between -1 and +0.5).
    pub fn residual_lag(from_rate: u32, to_rate: u32) -> f64 {
        let ratio = to_rate as f64 / from_rate as f64;
        let lag = ratio * (1.0 - 1.0 / OVERSAMPLING as f64) - 1.0;
        lag - (ratio - 1.0).round().max(0.0)
    }

    /// Feed interleaved input; converted interleaved output is appended to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<()> {
        if input.len() % self.channels != 0 {
            return Err(Error::Invalid("chunk is not frame aligned".into()));
        }
        for frame in input.chunks_exact(self.channels) {
            for (c, &s) in frame.iter().enumerate() {
                self.pending[c].push(s);
            }
        }
        self.frames_in += (input.len() / self.channels) as u64;
        // Blocks are taken from the front and dropped all at once at the
        // end: dropping each block on its own moved the whole rest every
        // time, which made a long input take minutes.
        let mut used = 0;
        let mut result = Ok(());
        while self.pending[0].len() - used >= CHUNK {
            let block: Vec<&[f32]> = self.pending.iter().map(|p| &p[used..used + CHUNK]).collect();
            match self.inner.process(&block, None) {
                Ok(produced) => {
                    used += CHUNK;
                    self.emit(&produced, u64::MAX, out);
                }
                Err(e) => {
                    result = Err(Error::Invalid(format!("resampler: {e}")));
                    break;
                }
            }
        }
        for p in &mut self.pending {
            p.drain(..used);
        }
        result
    }

    /// Flush the tail. Must be called once after the last `push`.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        let target = (self.frames_in as f64 * self.ratio).round() as u64;
        let err = |e: rubato::ResampleError| Error::Invalid(format!("resampler: {e}"));
        if !self.pending[0].is_empty() {
            let block: Vec<Vec<f32>> = self.pending.iter_mut().map(std::mem::take).collect();
            let produced = self.inner.process_partial(Some(&block), None).map_err(err)?;
            self.emit(&produced, target, out);
        }
        // Push silence through until the frames the filter is still holding
        // back have been flushed out.
        let mut guard = 0;
        while self.frames_out < target {
            let produced = self
                .inner
                .process_partial(None::<&[Vec<f32>]>, None)
                .map_err(err)?;
            self.emit(&produced, target, out);
            guard += 1;
            if guard > 64 {
                return Err(Error::Invalid("resampler failed to flush".into()));
            }
        }
        Ok(())
    }

    fn emit(&mut self, produced: &[Vec<f32>], limit: u64, out: &mut Vec<f32>) {
        let frames = produced[0].len();
        let skip = self.delay_left.min(frames);
        self.delay_left -= skip;
        let room = limit.saturating_sub(self.frames_out) as usize;
        let take = (frames - skip).min(room);
        out.reserve(take * self.channels);
        for i in skip..skip + take {
            for ch in produced {
                out.push(ch[i]);
            }
        }
        self.frames_out += take as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, frames: usize, freq: f64) -> Vec<f32> {
        shifted_sine(rate, frames, freq, 0.0)
    }

    /// Sine delayed by `lag` frames (may be fractional).
    fn shifted_sine(rate: u32, frames: usize, freq: f64, lag: f64) -> Vec<f32> {
        (0..frames)
            .map(|i| (0.5 * (2.0 * std::f64::consts::PI * freq * (i as f64 - lag) / rate as f64).sin()) as f32)
            .collect()
    }

    fn convert(from: u32, to: u32, channels: usize, input: &[f32], chunk: usize) -> Vec<f32> {
        let mut rs = StreamResampler::new(from, to, channels).unwrap();
        let mut out = Vec::new();
        for c in input.chunks(chunk * channels) {
            rs.push(c, &mut out).unwrap();
        }
        rs.finish(&mut out).unwrap();
        out
    }

    /// The converted tone must line up sample-for-sample with an ideal tone
    /// generated directly at the target rate (offset only by the documented
    /// sub-frame residual lag): this checks length, timing, pitch and gain
    /// in one go.
    #[test]
    fn output_is_time_aligned_with_an_ideal_tone() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (22_050, 48_000), (96_000, 44_100), (8_000, 48_000)] {
            let frames_in = from as usize * 2;
            let out = convert(from, to, 1, &sine(from, frames_in, 1000.0), 777);
            let expect_len = (frames_in as f64 * to as f64 / from as f64).round() as usize;
            assert_eq!(out.len(), expect_len, "{from}->{to} length");
            // Least-squares fit of a 1 kHz sine to the middle of the output
            // (the edges see the start/end of the signal). The fit separates
            // three things: gain, timing and whatever is left (distortion).
            let edge = to as usize / 10;
            let w = 2.0 * std::f64::consts::PI * 1000.0 / to as f64;
            let n = (expect_len - 2 * edge) as f64;
            let (mut a, mut b) = (0.0f64, 0.0f64);
            for i in edge..expect_len - edge {
                a += out[i] as f64 * (w * i as f64).sin();
                b += out[i] as f64 * (w * i as f64).cos();
            }
            let (a, b) = (2.0 * a / n, 2.0 * b / n);
            let gain_db = 20.0 * ((a * a + b * b).sqrt() / 0.5).log10();
            let lag = (-b).atan2(a) / w;
            let (mut err, mut sig) = (0.0f64, 0.0f64);
            for i in edge..expect_len - edge {
                let fit = a * (w * i as f64).sin() + b * (w * i as f64).cos();
                err += (out[i] as f64 - fit).powi(2);
                sig += fit * fit;
            }
            let snr = 10.0 * (sig / err).log10();
            let model = StreamResampler::residual_lag(from, to);
            println!("{from}->{to}: gain {gain_db:+.4} dB, lag {lag:+.4} frames (model {model:+.4}), residual SNR {snr:.1} dB");
            assert!(gain_db.abs() < 0.01, "{from}->{to} gain {gain_db} dB");
            assert!((lag - model).abs() < 0.002, "{from}->{to} lag {lag} vs model {model}");
            assert!(model > -1.0 && model <= 0.5);
            assert!(snr > 80.0, "{from}->{to} residual SNR {snr:.1} dB");
        }
    }

    #[test]
    fn channels_stay_separate_and_chunking_does_not_matter() {
        let frames = 30_000;
        let l = sine(44_100, frames, 440.0);
        let r = sine(44_100, frames, 3000.0);
        let stereo: Vec<f32> = l.iter().zip(&r).flat_map(|(a, b)| [*a, *b]).collect();
        let a = convert(44_100, 48_000, 2, &stereo, 100);
        let b = convert(44_100, 48_000, 2, &stereo, 4096);
        assert_eq!(a, b);
        let left_only = convert(44_100, 48_000, 1, &l, 512);
        let a_left: Vec<f32> = a.iter().step_by(2).copied().collect();
        assert_eq!(a_left, left_only);
    }

    #[test]
    fn short_and_empty_inputs() {
        assert!(convert(44_100, 48_000, 2, &[], 64).is_empty());
        let out = convert(44_100, 48_000, 1, &sine(44_100, 10, 1000.0), 64);
        assert_eq!(out.len(), 11);
    }
}
