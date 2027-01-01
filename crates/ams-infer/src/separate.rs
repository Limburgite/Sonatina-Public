//! Source separation with an HTDemucs-family model.
//!
//! Follows the reference implementation's inference procedure so results can
//! be checked against it sample for sample: whole-track normalisation, fixed
//! length segments with 25 % overlap, each segment padded with real context
//! from its neighbours, triangular cross-fade weights.
//!
//! The "random shift" averaging of the reference tool is not used: it makes
//! output non-deterministic and costs a full extra pass per shift.

use crate::model::ModelPackage;
use crate::runtime::{not_enough_memory, open_session, open_session_with, rt, Device, NOT_ENOUGH_MEMORY};
use crate::stft::Spectral;
use ams_core::{AudioBuffer, Error, Result};
use ams_dsp::{to_stereo, StreamResampler};
use ort::session::Session;
use ort::value::TensorRef;
use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Instant;

pub struct Stem {
    pub name: String,
    /// Interleaved stereo at the model's sample rate.
    pub samples: Vec<f32>,
}

pub struct Separation {
    pub sample_rate: u32,
    pub stems: Vec<Stem>,
    pub report: SeparationReport,
}

#[derive(Clone, Debug)]
pub struct SeparationReport {
    pub model: String,
    pub device: String,
    pub segments: usize,
    pub audio_secs: f64,
    /// Wall-clock time spent in the model, STFT and overlap-add.
    pub compute_secs: f64,
    /// The input was resampled to the model's rate first.
    pub resampled_from: Option<u32>,
}

/// Progress of a running separation: segments finished out of the total.
/// Return `false` from the callback to cancel.
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

pub struct Separator {
    /// `None` only while it is opened again, or when that failed.
    session: Option<Session>,
    file: PathBuf,
    threads: usize,
    /// Opened again in the way that needs the least memory.
    frugal: bool,
    spectral: Spectral,
    model_id: String,
    device: Device,
    sources: Vec<String>,
    sample_rate: u32,
    segment: usize,
    overlap: f32,
}

/// Largest difference from the CPU result, relative to its peak, that still
/// counts as the same computation. Float rounding on a GPU lands around
/// 1e-5..1e-4; a wrong result is off by orders of magnitude more.
const DEVICE_TOLERANCE: f32 = 1e-2;

/// Room for `len` samples. Where there is none that is an error, not the
/// end of the program, and of the recording it may be holding.
fn silence(len: usize) -> Result<Vec<f32>> {
    let mut samples = Vec::new();
    samples.try_reserve_exact(len).map_err(|_| Error::Invalid(NOT_ENOUGH_MEMORY.into()))?;
    samples.resize(len, 0.0);
    Ok(samples)
}

impl Separator {
    /// Load a model for use on `device`. For anything but the CPU the device
    /// must first pass [`Separator::check_device`] for this exact model and
    /// runtime; the verdict is remembered next to the model so the check
    /// runs once, not on every use.
    pub fn load(package: &ModelPackage, device: Device, threads: usize) -> Result<Self> {
        if device != Device::Cpu {
            let runtime = crate::runtime::ensure_loaded()?;
            let stamp = std::fs::metadata(&runtime).map(|m| m.len()).unwrap_or(0);
            let sha = package.manifest.files.first().map(|f| f.sha256.as_str()).unwrap_or("");
            let key = format!("{}|{}|{}|{}", sha, device.name(), runtime.display(), stamp);
            let record = package.dir.join("device-checks.json");
            let mut known: std::collections::BTreeMap<String, f32> = std::fs::read(&record)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            let error = match known.get(&key) {
                Some(e) => *e,
                None => {
                    let e = Self::check_device(package, device)?;
                    // JSON has no infinity; store a large finite marker.
                    known.insert(key, if e.is_finite() { e } else { 1e30 });
                    if let Ok(json) = serde_json::to_vec_pretty(&known) {
                        let _ = std::fs::write(&record, json);
                    }
                    e
                }
            };
            if !(error < DEVICE_TOLERANCE) {
                return Err(Error::Invalid(format!(
                    "{} does not compute model {} correctly with this ONNX Runtime \
                     (output differs from the CPU result by {:.1e} of full scale; limit {:.0e}). \
                     Refusing to use it; run on the CPU instead.",
                    device.name(),
                    package.manifest.id,
                    error,
                    DEVICE_TOLERANCE
                )));
            }
        }
        Self::load_unchecked(package, device, threads)
    }

    fn load_unchecked(package: &ModelPackage, device: Device, threads: usize) -> Result<Self> {
        let m = &package.manifest;
        if m.task != "separation" || m.architecture != "htdemucs-core" {
            return Err(Error::Invalid(format!(
                "model {} ({}/{}) is not an HTDemucs separation model",
                m.id, m.task, m.architecture
            )));
        }
        if m.channels != 2 || m.sources.is_empty() || m.segment_samples == 0 || !(0.0..0.9).contains(&m.overlap) {
            return Err(Error::Invalid(format!("model {}: unsupported manifest parameters", m.id)));
        }
        let file = m.files.first().ok_or_else(|| Error::Invalid(format!("model {} lists no files", m.id)))?;
        let file = package.file(&file.name);
        Ok(Separator {
            session: Some(open_session(&file, device, threads)?),
            file,
            threads,
            frugal: false,
            spectral: Spectral::new(m.nfft, m.hop)?,
            model_id: m.id.clone(),
            device,
            sources: m.sources.clone(),
            sample_rate: m.sample_rate,
            segment: m.segment_samples,
            overlap: m.overlap,
        })
    }

    /// Check that `device` computes this model correctly, by running one
    /// deterministic segment on it and on the CPU and comparing.
    ///
    /// GPU back ends can run a graph fast and wrong (unsupported operator
    /// variants, driver bugs, precision problems) without reporting any
    /// error, so an accelerator is only trusted after it has reproduced the
    /// CPU result. Returns the largest absolute difference, relative to the
    /// CPU output's peak.
    pub fn check_device(package: &ModelPackage, device: Device) -> Result<f32> {
        let mut reference = Separator::load_unchecked(package, Device::Cpu, 0)?;
        let len = reference.segment;
        // A mix of tones, a noise burst pattern and a DC offset, different
        // per channel; nothing random so the check is repeatable.
        let mut probe = vec![0.0f32; 2 * len];
        let mut state = 0x2545_F491u32;
        for i in 0..len {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let noise = state as f32 / u32::MAX as f32 - 0.5;
            let t = i as f32 / reference.sample_rate as f32;
            let burst = noise * (-((t * 2.0) % 1.0) * 12.0).exp();
            probe[i] = 0.3 * (t * 1382.3).sin() + 0.2 * (t * 2764.6).sin() + 0.5 * burst + 0.01;
            probe[len + i] = 0.3 * (t * 691.2).sin() + 0.15 * (t * 4146.9).sin() + 0.4 * burst;
        }
        let expect = reference.run_segment(&probe)?;
        drop(reference);
        let got = Separator::load_unchecked(package, device, 0)?.run_segment(&probe)?;
        let peak = expect.iter().fold(0.0f32, |m, v| m.max(v.abs())).max(1e-9);
        let mut worst = 0.0f32;
        for (e, g) in expect.iter().zip(&got) {
            if !g.is_finite() {
                return Ok(f32::INFINITY);
            }
            worst = worst.max((e - g).abs());
        }
        Ok(worst / peak)
    }

    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn segment_samples(&self) -> usize {
        self.segment
    }

    /// Run the network on one segment. `mix` is planar stereo, exactly
    /// `segment_samples()` long per channel; the result is planar
    /// `[source][channel][sample]` flattened.
    pub fn run_segment(&mut self, mix: &[f32]) -> Result<Vec<f32>> {
        match self.infer(mix) {
            // Another program took the memory that was there at the start.
            // Everything the runtime keeps is given back, and this segment
            // and those after it are computed in the frugal way: slower,
            // with the same result.
            Err(e) if not_enough_memory(&e) && self.device == Device::Cpu && !self.frugal => {
                self.frugal = true;
                self.session = None;
                self.session = Some(open_session_with(&self.file, self.device, self.threads, false)?);
                self.infer(mix)
            }
            done => done,
        }
    }

    fn infer(&mut self, mix: &[f32]) -> Result<Vec<f32>> {
        let len = self.segment;
        if mix.len() != 2 * len {
            return Err(Error::Invalid("segment has the wrong length".into()));
        }
        let (bins, frames) = (self.spectral.bins(), self.spectral.frames(len));
        let plane = bins * frames;
        // [channel 0 re, channel 0 im, channel 1 re, channel 1 im]
        let mut mag = silence(4 * plane)?;
        for ch in 0..2 {
            let (re, im) = mag[ch * 2 * plane..(ch * 2 + 2) * plane].split_at_mut(plane);
            self.spectral.forward(&mix[ch * len..(ch + 1) * len], re, im)?;
        }
        let sources = self.sources.len();
        let mut out = silence(sources * 2 * len)?;
        {
            let mix_t = TensorRef::from_array_view(([1usize, 2, len], mix)).map_err(rt)?;
            let mag_t = TensorRef::from_array_view(([1usize, 4, bins, frames], &mag[..])).map_err(rt)?;
            let session = self.session.as_mut().ok_or_else(|| Error::Invalid("the model is not loaded".into()))?;
            let outputs = session.run(ort::inputs!["mix" => mix_t, "mag" => mag_t]).map_err(rt)?;
            let (spec_shape, spec) = outputs["spec"].try_extract_tensor::<f32>().map_err(rt)?;
            let (time_shape, time) = outputs["time"].try_extract_tensor::<f32>().map_err(rt)?;
            if spec.len() != sources * 4 * plane || time.len() != sources * 2 * len {
                return Err(Error::Invalid(format!(
                    "model outputs have unexpected shapes {spec_shape:?} / {time_shape:?}"
                )));
            }
            // Output = time branch + inverse STFT of the spectral branch.
            for s in 0..sources {
                for ch in 0..2 {
                    let base = (s * 4 + ch * 2) * plane;
                    let dst = &mut out[(s * 2 + ch) * len..(s * 2 + ch + 1) * len];
                    self.spectral.inverse(&spec[base..base + plane], &spec[base + plane..base + 2 * plane], dst)?;
                    for (d, t) in dst.iter_mut().zip(&time[(s * 2 + ch) * len..(s * 2 + ch + 1) * len]) {
                        *d += t;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Separate a whole recording. Any sample rate and channel count is
    /// accepted; stems come back as stereo at the model's rate.
    ///
    pub fn separate(&mut self, input: &AudioBuffer, progress: impl FnMut(Progress) -> bool) -> Result<Separation> {
        self.run_track(input, false, progress)
    }

    /// Keep only two whole-track buffers. The network still separates every
    /// instrument, but its non-vocal outputs are summed within each segment.
    pub fn separate_pair(&mut self, input: &AudioBuffer, progress: impl FnMut(Progress) -> bool) -> Result<Separation> {
        self.run_track(input, true, progress)
    }

    fn run_track(&mut self, input: &AudioBuffer, pair: bool, progress: impl FnMut(Progress) -> bool) -> Result<Separation> {
        let routes = Routes::new(&self.sources, pair)?;
        let stereo = stereo_input(input, self.sample_rate)?;
        let source = format!("{} on {}", self.model_id, self.device.name());
        let started = Instant::now();
        let (stems, segments) = overlap_add(&stereo, self.segment, self.overlap, &routes, &source, progress, |x| self.run_segment(x))?;
        Ok(Separation {
            sample_rate: self.sample_rate,
            stems: routes.names.into_iter().zip(stems).map(|(name, samples)| Stem { name, samples }).collect(),
            report: SeparationReport {
                model: self.model_id.clone(),
                device: self.device.name(),
                segments,
                audio_secs: (stereo.len() / 2) as f64 / self.sample_rate as f64,
                compute_secs: started.elapsed().as_secs_f64(),
                resampled_from: (input.sample_rate != self.sample_rate).then_some(input.sample_rate),
            },
        })
    }
}

struct Routes {
    names: Vec<String>,
    slots: Vec<usize>,
    counts: Vec<usize>,
}

impl Routes {
    fn new(sources: &[String], pair: bool) -> Result<Self> {
        if !pair {
            return Ok(Self {
                names: sources.to_vec(),
                slots: (0..sources.len()).collect(),
                counts: vec![1; sources.len()],
            });
        }
        let slots: Vec<_> = sources.iter().map(|name| usize::from(name != "vocals")).collect();
        if sources.len() < 2 || slots.iter().filter(|&&slot| slot == 0).count() != 1 {
            return Err(Error::Invalid("expected a vocal source and at least one instrument".into()));
        }
        Ok(Self {
            names: vec!["vocals".into(), "accompaniment".into()],
            slots,
            counts: vec![1, sources.len() - 1],
        })
    }
}

fn stereo_input(input: &AudioBuffer, rate: u32) -> Result<Cow<'_, [f32]>> {
    if input.channels == 0 || input.sample_rate == 0 || input.samples.len() % input.channels != 0 {
        return Err(Error::Invalid("expected complete audio frames at a positive sample rate".into()));
    }
    let stereo = if input.channels == 2 {
        Cow::Borrowed(input.samples.as_slice())
    } else {
        let mut converted = Vec::with_capacity(input.frames() * 2);
        to_stereo(&input.samples, input.channels, &mut converted);
        Cow::Owned(converted)
    };
    if input.sample_rate == rate {
        return Ok(stereo);
    }
    let mut rs = StreamResampler::new(input.sample_rate, rate, 2)?;
    let mut converted = Vec::new();
    rs.push(&stereo, &mut converted)?;
    rs.finish(&mut converted)?;
    Ok(Cow::Owned(converted))
}

// Two streaming passes, no full-length mono or planar copies. Match the
// reference mid-channel statistics on ordinary material. On strongly
// anti-correlated stereo the mid can cancel despite audible instruments:
// bound the gain by half the side-channel RMS (at most 2x unit side RMS).
fn statistics(stereo: &[f32]) -> Result<(f32, f32, f32)> {
    let n = stereo.len() / 2;
    let mid = |f: &[f32]| (f[0] as f64 + f[1] as f64) * 0.5;
    let mean = stereo.chunks_exact(2).map(mid).sum::<f64>() / n.max(1) as f64;
    let (mut center, mut side, mut peak) = (0.0, 0.0, 0.0f32);
    for f in stereo.chunks_exact(2) {
        center += (mid(f) - mean).powi(2);
        side += ((f[0] as f64 - f[1] as f64) * 0.5).powi(2);
        peak = peak.max(f[0].abs()).max(f[1].abs());
    }
    if !center.is_finite() || !side.is_finite() {
        return Err(Error::Invalid("non-finite separation input".into()));
    }
    let variance = center.max(side * 0.25) / (n.max(2) - 1) as f64;
    let scale = if n < 2 || variance == 0.0 { 0.0 } else { (variance.sqrt() + 1e-8) as f32 };
    Ok((mean as f32, scale, peak))
}

fn overlap_add(
    stereo: &[f32], seg: usize, overlap: f32, routes: &Routes, source: &str,
    mut progress: impl FnMut(Progress) -> bool,
    mut infer: impl FnMut(&[f32]) -> Result<Vec<f32>>,
) -> Result<(Vec<Vec<f32>>, usize)> {
    let length = stereo.len() / 2;
    let (mean, std, input_peak) = statistics(stereo)?;
    let mut stems = routes.names.iter().map(|_| silence(stereo.len())).collect::<Result<Vec<_>>>()?;
    if std == 0.0 {
        return Ok((stems, 0));
    }
    let stride = (((1.0 - overlap as f64) * seg as f64) as usize).max(1);
    let weight: Vec<f32> = (0..seg)
        .map(|i| if i < seg / 2 { (i + 1) as f32 } else { (seg - i) as f32 } / (seg / 2).max(seg - seg / 2) as f32)
        .collect();
    let mut weight_sum = vec![0.0f32; length];
    let offsets = (0..length).step_by(stride);
    let total = offsets.len();
    let mut chunk_in = vec![0.0f32; 2 * seg];
    for (index, offset) in offsets.enumerate() {
        let chunk_len = seg.min(length - offset);
        // A short (final) chunk is centred in the segment and padded
        // with the real audio around it, then zeros past the ends.
        let delta = seg - chunk_len;
        let src = offset.saturating_sub(delta / 2);
        let pad = (delta / 2).saturating_sub(offset);
        let count = (seg - pad).min(length - src);
        let (left, right) = chunk_in.split_at_mut(seg);
        if count < seg {
            left.fill(0.0);
            right.fill(0.0);
        }
        for (i, f) in stereo[2 * src..2 * (src + count)].chunks_exact(2).enumerate() {
            left[pad + i] = (f[0] - mean) / std;
            right[pad + i] = (f[1] - mean) / std;
        }
        let out = infer(&chunk_in)?;
        for (s, &slot) in routes.slots.iter().enumerate() {
            let stem = &mut stems[slot];
            for ch in 0..2 {
                let src = &out[(s * 2 + ch) * seg + delta / 2..][..chunk_len];
                for i in 0..chunk_len {
                    stem[(offset + i) * 2 + ch] += src[i] * weight[i];
                }
            }
        }
        for i in 0..chunk_len {
            weight_sum[offset + i] += weight[i];
        }
        if !progress(Progress { done: index + 1, total }) {
            return Err(Error::Invalid("separation cancelled".into()));
        }
    }
    for ((stem, name), &count) in stems.iter_mut().zip(&routes.names).zip(&routes.counts) {
        // Restore the same mean for *each* source as the ungrouped path.
        let bias = mean * count as f32;
        let ceiling = 8.0 * input_peak + 1e-3;
        for (frame, &weight) in stem.chunks_exact_mut(2).zip(&weight_sum) {
            for sample in frame {
                *sample = *sample / weight * std + bias;
                // f32::max silently ignores a single NaN, so validate samples.
                if !sample.is_finite() || sample.abs() > ceiling {
                    return Err(Error::Invalid(format!("implausible stem {name} from {source} (sample {sample:.3e}, input peak {input_peak:.3e})")));
                }
            }
        }
    }
    Ok((stems, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes(pair: bool) -> Routes {
        Routes::new(&["drums".into(), "vocals".into(), "bass".into(), "other".into()], pair).unwrap()
    }

    #[test]
    fn anti_phase_survives_normalisation_and_overlap() {
        let routes = Routes::new(&["mix".into()], false).unwrap();
        for n in [2, 15, 64, 65, 95, 96, 97, 44101] {
            for balance in [-1.0, -0.99999, 0.9] {
                let input = AudioBuffer {
                    sample_rate: 44100, channels: 2,
                    samples: (0..n).flat_map(|i| {
                        let x = 0.6 * (0.18 * i as f32).sin();
                        [x, x * balance]
                    }).collect(),
                };
                let stereo = stereo_input(&input, 44100).unwrap();
                assert!(matches!(stereo, Cow::Borrowed(_)));
                let (out, calls) = overlap_add(&stereo, 64, 0.25, &routes, "identity", |_| true, |x| {
                    assert!(x.iter().all(|v| v.is_finite() && v.abs() < 4.0));
                    Ok(x.to_vec())
                }).unwrap();
                assert!(calls > 0);
                assert!(out[0].iter().zip(&input.samples).all(|(a,b)| (a-b).abs() < 2e-6));
            }
        }
        let silent = [0.; 1024];
        let (out, calls) = overlap_add(&silent, 64, 0.25, &routes, "silence", |_| panic!(), |_| panic!()).unwrap();
        assert_eq!(calls, 0);
        assert!(out[0].iter().all(|&x| x == 0.0));
    }

    #[test]
    fn pair_matches_full_stems_across_overlaps() {
        let stereo: Vec<_> = (0..44_101).flat_map(|i| {
            let x = (0.003 * i as f32).sin();
            [0.02 + 0.4*x, 0.015 + 0.2*x]
        }).collect();
        let infer = |x: &[f32]| Ok([0.3, 0.4, 0.2, 0.1].iter()
            .flat_map(|factor| x.iter().map(move |v| v * factor)).collect());
        let (all, n) = overlap_add(&stereo, 512, 0.25, &routes(false), "four", |_| true, infer).unwrap();
        let (pair, m) = overlap_add(&stereo, 512, 0.25, &routes(true), "pair", |_| true, infer).unwrap();
        assert_eq!((all.len(), pair.len(), n), (4, 2, m));
        assert_eq!(all[1], pair[0]);
        let error = (0..stereo.len()).map(|i| (pair[1][i]-all[0][i]-all[2][i]-all[3][i]).abs()).fold(0.,f32::max);
        println!("{m} segments, grouped backing max difference {error:.3e}");
        assert!(error < 2e-6);
    }

    #[test]
    fn reject_a_single_bad_sample_or_cancelled_job() {
        let input = [0.5,-0.5,0.3,-0.3];
        let routes = Routes::new(&["mix".into()], false).unwrap();
        assert!(statistics(&[0., 0., f32::NAN, 1.]).is_err());
        assert!(overlap_add(&input, 2, 0.25, &routes, "bad", |_| true, |x| {
            let mut out = x.to_vec();
            out[0] = f32::NAN;
            Ok(out)
        }).is_err());
        let mut calls = 0;
        assert!(overlap_add(&input, 2, 0.25, &routes, "cancel", |_| false, |x| {
            calls += 1;
            Ok(x.to_vec())
        }).is_err());
        assert_eq!(calls, 1);
    }
}
