//! Types shared by every Sonatina crate.
//!
//! This crate has no audio, device or model dependencies so that every other
//! layer (media, DSP, project, engine, inference, UI bridge) can depend on it.

use serde::{Deserialize, Serialize};

pub mod channel;
pub mod integrity;
pub mod package;
pub mod zip;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported media: {0}")]
    Unsupported(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("encode error: {0}")]
    Encode(String),
    #[error("project error: {0}")]
    Project(String),
    #[error("audio device error: {0}")]
    Device(String),
    #[error("invalid argument: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Interleaved 32-bit float PCM held in memory.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

impl AudioBuffer {
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels
        }
    }

    pub fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / self.sample_rate as f64
        }
    }
}

/// What the container/codec told us about a media file's audio stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    /// Codec short name as reported by the decoder backend (e.g. `mp3`, `flac`).
    pub codec: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Only present for codecs with a meaningful bit depth (PCM, FLAC, ALAC).
    pub bits_per_sample: Option<u32>,
    /// Frame count declared by the container. Analysis reports the decoded
    /// count, which is authoritative.
    pub declared_frames: Option<u64>,
    pub lossless: bool,
}

/// How a stored value was obtained. Every analysis result carries one so the
/// UI can tell a measurement from a model guess from a user correction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provenance {
    /// Deterministic measurement of the signal (loudness, peaks, duration).
    Measured,
    /// Heuristic/DSP estimate that can be wrong (tempo, key).
    Estimated,
    /// Output of a neural model.
    Model,
    /// Entered or corrected by the user; never overwritten by re-analysis.
    User,
}

/// Envelope stored around every cached analysis result.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Analysis<T> {
    pub analyzer: String,
    pub analyzer_version: u32,
    pub provenance: Provenance,
    /// 0..=1 where the analyzer can quantify it; `None` for measurements.
    pub confidence: Option<f32>,
    pub data: T,
}

pub fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Returns `None` for digital silence instead of negative infinity so the
/// value survives JSON.
pub fn lin_to_db(lin: f64) -> Option<f64> {
    if lin > 0.0 {
        Some(20.0 * lin.log10())
    } else {
        None
    }
}
