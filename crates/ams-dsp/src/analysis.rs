//! Streaming signal measurement. One pass, constant memory apart from the
//! waveform overview, so it works on hour-long files on a phone.
//!
//! Everything here is a deterministic measurement (`Provenance::Measured`).
//! Musical properties that can be wrong (tempo, key, structure) live in other
//! analyzers and are stored with a confidence value.

use ams_core::{lin_to_db, Error, Result};
use ebur128::{EbuR128, Mode};
use serde::{Deserialize, Serialize};

pub const STATS_ANALYZER: &str = "ams-dsp.stats";
pub const STATS_VERSION: u32 = 1;

/// Frames summarised by one waveform-overview entry.
pub const PEAK_BLOCK: usize = 256;

/// A sample at or above this magnitude counts as "at the ceiling".
/// 16-bit full scale is 32767/32768 = 0.99997.
const CLIP_LEVEL: f32 = 0.9999;
/// Consecutive ceiling samples needed before a run counts as clipping.
const CLIP_RUN: u32 = 3;
/// Below this magnitude a frame counts as silence (-60 dBFS).
const SILENCE: f32 = 0.001;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioStats {
    pub sample_rate: u32,
    pub channels: u16,
    /// Frames actually decoded (authoritative, unlike container metadata).
    pub frames: u64,
    pub duration_secs: f64,
    /// ITU-R BS.1770 / EBU R128 integrated loudness. `None` when the
    /// programme is silent or too short to measure.
    pub integrated_lufs: Option<f64>,
    pub loudness_range_lu: Option<f64>,
    /// Inter-sample peak estimated with 4x oversampling.
    pub true_peak_dbtp: Option<f64>,
    pub sample_peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    /// Sample peak minus RMS; a rough indicator of dynamics.
    pub crest_factor_db: Option<f64>,
    pub dc_offset: Vec<f64>,
    /// Samples inside runs of 3+ consecutive full-scale samples.
    pub clipped_samples: u64,
    pub clip_events: u64,
    pub leading_silence_secs: f64,
    pub trailing_silence_secs: f64,
}

/// Min/max overview of the waveform, one entry per [`PEAK_BLOCK`] frames per
/// channel, stored as `[min, max]` pairs in channel order.
#[derive(Clone, Debug, PartialEq)]
pub struct Peaks {
    pub sample_rate: u32,
    pub channels: u16,
    pub block: u32,
    pub data: Vec<f32>,
}

const PEAK_MAGIC: &[u8; 8] = b"AMSPEAK1";

impl Peaks {
    pub fn blocks(&self) -> usize {
        self.data.len() / (2 * self.channels.max(1) as usize)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(18 + self.data.len() * 4);
        out.extend_from_slice(PEAK_MAGIC);
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&self.channels.to_le_bytes());
        out.extend_from_slice(&self.block.to_le_bytes());
        for v in &self.data {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 18 || &bytes[..8] != PEAK_MAGIC || (bytes.len() - 18) % 4 != 0 {
            return Err(Error::Decode("not a peak cache file".into()));
        }
        let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        Ok(Peaks {
            sample_rate: u32_at(8),
            channels: u16::from_le_bytes(bytes[12..14].try_into().unwrap()),
            block: u32_at(14),
            data: bytes[18..]
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
                .collect(),
        })
    }
}

pub struct Analyzer {
    rate: u32,
    ch: usize,
    ebu: EbuR128,
    frames: u64,
    sum_sq: f64,
    sum: Vec<f64>,
    peak: f32,
    run: Vec<u32>,
    clipped: u64,
    clip_events: u64,
    first_loud: Option<u64>,
    last_loud: Option<u64>,
    blk_min: Vec<f32>,
    blk_max: Vec<f32>,
    blk_fill: usize,
    peaks: Vec<f32>,
}

impl Analyzer {
    pub fn new(sample_rate: u32, channels: usize) -> Result<Self> {
        if channels == 0 || sample_rate == 0 {
            return Err(Error::Invalid("analyzer needs a rate and at least one channel".into()));
        }
        let mode = Mode::I | Mode::LRA | Mode::TRUE_PEAK | Mode::SAMPLE_PEAK;
        let ebu = EbuR128::new(channels as u32, sample_rate, mode)
            .map_err(|e| Error::Invalid(format!("loudness meter: {e}")))?;
        Ok(Analyzer {
            rate: sample_rate,
            ch: channels,
            ebu,
            frames: 0,
            sum_sq: 0.0,
            sum: vec![0.0; channels],
            peak: 0.0,
            run: vec![0; channels],
            clipped: 0,
            clip_events: 0,
            first_loud: None,
            last_loud: None,
            blk_min: vec![f32::INFINITY; channels],
            blk_max: vec![f32::NEG_INFINITY; channels],
            blk_fill: 0,
            peaks: Vec::new(),
        })
    }

    /// Feed interleaved samples; `chunk.len()` must be a multiple of the
    /// channel count.
    pub fn push(&mut self, chunk: &[f32]) -> Result<()> {
        if chunk.len() % self.ch != 0 {
            return Err(Error::Invalid("chunk is not frame aligned".into()));
        }
        self.ebu
            .add_frames_f32(chunk)
            .map_err(|e| Error::Invalid(format!("loudness meter: {e}")))?;
        for frame in chunk.chunks_exact(self.ch) {
            let mut loud = false;
            for (c, &s) in frame.iter().enumerate() {
                let a = s.abs();
                self.sum_sq += (s as f64) * (s as f64);
                self.sum[c] += s as f64;
                if a > self.peak {
                    self.peak = a;
                }
                loud |= a >= SILENCE;
                if a >= CLIP_LEVEL {
                    self.run[c] += 1;
                    if self.run[c] == CLIP_RUN {
                        self.clip_events += 1;
                        self.clipped += CLIP_RUN as u64;
                    } else if self.run[c] > CLIP_RUN {
                        self.clipped += 1;
                    }
                } else {
                    self.run[c] = 0;
                }
                if s < self.blk_min[c] {
                    self.blk_min[c] = s;
                }
                if s > self.blk_max[c] {
                    self.blk_max[c] = s;
                }
            }
            if loud {
                self.first_loud.get_or_insert(self.frames);
                self.last_loud = Some(self.frames);
            }
            self.frames += 1;
            self.blk_fill += 1;
            if self.blk_fill == PEAK_BLOCK {
                self.flush_block();
            }
        }
        Ok(())
    }

    fn flush_block(&mut self) {
        for c in 0..self.ch {
            self.peaks.push(self.blk_min[c]);
            self.peaks.push(self.blk_max[c]);
            self.blk_min[c] = f32::INFINITY;
            self.blk_max[c] = f32::NEG_INFINITY;
        }
        self.blk_fill = 0;
    }

    pub fn finish(mut self) -> (AudioStats, Peaks) {
        if self.blk_fill > 0 {
            self.flush_block();
        }
        let n = self.frames as f64;
        let finite = |v: std::result::Result<f64, ebur128::Error>| v.ok().filter(|x| x.is_finite());
        let mut true_peak = 0.0f64;
        for c in 0..self.ch as u32 {
            true_peak = true_peak.max(self.ebu.true_peak(c).unwrap_or(0.0));
        }
        let rms = if self.frames > 0 {
            (self.sum_sq / (n * self.ch as f64)).sqrt()
        } else {
            0.0
        };
        let sample_peak_db = lin_to_db(self.peak as f64);
        let rms_db = lin_to_db(rms);
        let secs = |frames: u64| frames as f64 / self.rate as f64;
        let stats = AudioStats {
            sample_rate: self.rate,
            channels: self.ch as u16,
            frames: self.frames,
            duration_secs: secs(self.frames),
            integrated_lufs: finite(self.ebu.loudness_global()),
            loudness_range_lu: finite(self.ebu.loudness_range()),
            true_peak_dbtp: lin_to_db(true_peak),
            sample_peak_dbfs: sample_peak_db,
            rms_dbfs: rms_db,
            crest_factor_db: sample_peak_db.zip(rms_db).map(|(p, r)| p - r),
            dc_offset: self.sum.iter().map(|s| if n > 0.0 { s / n } else { 0.0 }).collect(),
            clipped_samples: self.clipped,
            clip_events: self.clip_events,
            leading_silence_secs: secs(self.first_loud.unwrap_or(self.frames)),
            trailing_silence_secs: match self.last_loud {
                Some(last) => secs(self.frames - 1 - last),
                None => secs(self.frames),
            },
        };
        let peaks = Peaks {
            sample_rate: self.rate,
            channels: self.ch as u16,
            block: PEAK_BLOCK as u32,
            data: self.peaks,
        };
        (stats, peaks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, secs: f64, freq: f64, amp: f64, channels: usize) -> Vec<f32> {
        let frames = (rate as f64 * secs) as usize;
        let mut v = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            let s = (amp * (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin()) as f32;
            for _ in 0..channels {
                v.push(s);
            }
        }
        v
    }

    fn analyze(rate: u32, ch: usize, samples: &[f32]) -> (AudioStats, Peaks) {
        let mut a = Analyzer::new(rate, ch).unwrap();
        // Uneven chunking on purpose: results must not depend on it.
        for chunk in samples.chunks(ch * 1000 + ch * 7) {
            a.push(chunk).unwrap();
        }
        a.finish()
    }

    /// EBU Tech 3341 case 1: a stereo 1 kHz sine at -23 dBFS must read
    /// -23.0 LUFS within +/-0.1 LU.
    #[test]
    fn ebu_tech_3341_reference_tone() {
        let amp = 10f64.powf(-23.0 / 20.0);
        for rate in [44_100, 48_000] {
            let (stats, _) = analyze(rate, 2, &sine(rate, 20.0, 1000.0, amp, 2));
            let lufs = stats.integrated_lufs.unwrap();
            assert!((lufs + 23.0).abs() < 0.1, "{rate} Hz: {lufs} LUFS");
            assert!((stats.sample_peak_dbfs.unwrap() + 23.0).abs() < 0.05);
            assert!((stats.true_peak_dbtp.unwrap() + 23.0).abs() < 0.2);
            // A sine's crest factor is 3.01 dB.
            assert!((stats.crest_factor_db.unwrap() - 3.01).abs() < 0.05);
            assert_eq!(stats.clipped_samples, 0);
            assert!((stats.duration_secs - 20.0).abs() < 1e-9);
        }
    }

    #[test]
    fn silence_reports_no_loudness_instead_of_a_number() {
        let (stats, _) = analyze(48_000, 2, &vec![0.0; 48_000 * 2 * 3]);
        assert_eq!(stats.integrated_lufs, None);
        assert_eq!(stats.sample_peak_dbfs, None);
        assert_eq!(stats.rms_dbfs, None);
        assert!((stats.leading_silence_secs - 3.0).abs() < 1e-9);
        assert!((stats.trailing_silence_secs - 3.0).abs() < 1e-9);
    }

    #[test]
    fn clipping_runs_are_detected() {
        let mut s = sine(48_000, 1.0, 100.0, 0.5, 1);
        for v in &mut s[1000..1010] {
            *v = 1.0;
        }
        for v in &mut s[2000..2004] {
            *v = -1.0;
        }
        s[3000] = 1.0; // a single full-scale sample is not clipping
        let (stats, _) = analyze(48_000, 1, &s);
        assert_eq!(stats.clip_events, 2);
        assert_eq!(stats.clipped_samples, 14);
    }

    #[test]
    fn silence_edges_and_dc_offset() {
        let rate = 8_000;
        let mut s = vec![0.0f32; rate as usize * 4];
        for (i, v) in s[8_000..24_000].iter_mut().enumerate() {
            *v = 0.25 + 0.1 * (i as f32 * 0.3).sin();
        }
        let (stats, _) = analyze(rate, 1, &s);
        assert!((stats.leading_silence_secs - 1.0).abs() < 1e-3);
        assert!((stats.trailing_silence_secs - 1.0).abs() < 1e-3);
        assert!((stats.dc_offset[0] - 0.125).abs() < 0.01);
    }

    #[test]
    fn peaks_match_the_signal_and_survive_serialisation() {
        let frames = PEAK_BLOCK * 3 + 10;
        let mut s = Vec::new();
        for i in 0..frames {
            s.push(i as f32 / frames as f32); // left: rising ramp
            s.push(-0.5); // right: constant
        }
        let (_, peaks) = analyze(48_000, 2, &s);
        assert_eq!(peaks.blocks(), 4);
        assert_eq!(peaks.data[0], 0.0);
        assert_eq!(peaks.data[1], (PEAK_BLOCK - 1) as f32 / frames as f32);
        assert_eq!(&peaks.data[2..4], &[-0.5, -0.5]);
        assert_eq!(Peaks::from_bytes(&peaks.to_bytes()).unwrap(), peaks);
        assert!(Peaks::from_bytes(b"garbage").is_err());
    }
}
