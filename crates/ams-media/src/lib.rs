//! Media I/O: streaming decode of audio (and the audio track of video
//! containers) plus WAV/FLAC encoding.
//!
//! Two decode backends:
//!
//! * Symphonia, compiled in, no installation needed.
//! * An external FFmpeg, if one is available.
//!
//! Symphonia goes first, with FFmpeg as the fallback for what it cannot open
//! (Opus, WMA, AC-3, RF64, W64, AU, ...). The exception is MP4/MOV and
//! Matroska/WebM files: measured against FFmpeg, Symphonia does not apply
//! their edit lists / encoder-delay information, so AAC, MP3 and Vorbis in
//! those containers come out about one codec frame late (1024 samples for
//! AAC) with extra samples at the end. FFmpeg goes first there. Without
//! FFmpeg such files still open, but [`MediaReader::timing_exact`] says so.
//!
//! Only when both backends refuse a file is it reported as unsupported.

pub mod clip;
pub mod encode;
pub mod ffmpeg;
mod reader;
pub mod tags;

pub use clip::{apply_fades, extract_clip};
pub use encode::{write_flac, write_flac_tagged, write_wav, BitDepth, ExportReport};
pub use tags::Tags;

use ams_core::{AudioBuffer, Error, MediaInfo, Result};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Symphonia,
    Ffmpeg,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Backend::Symphonia => "symphonia",
            Backend::Ffmpeg => "ffmpeg",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Mp4,
    Matroska,
    /// Raw AAC frames: carries no encoder-delay information at all.
    Adts,
    Other,
}

fn sniff(path: &Path) -> std::io::Result<Container> {
    use std::io::Read;
    let mut head = [0u8; 12];
    let n = std::fs::File::open(path)?.read(&mut head)?;
    Ok(if n >= 8 && matches!(&head[4..8], b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip") {
        Container::Mp4
    } else if n >= 4 && head[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        Container::Matroska
    } else if n >= 2 && head[0] == 0xFF && head[1] & 0xF6 == 0xF0 {
        Container::Adts
    } else {
        Container::Other
    })
}

enum Inner {
    Symphonia(Box<reader::SymphoniaReader>),
    Ffmpeg(Box<ffmpeg::FfmpegReader>),
}

/// Streaming decoder for any supported media file.
pub struct MediaReader {
    inner: Inner,
    timing_exact: bool,
}

impl MediaReader {
    pub fn open(path: &Path) -> Result<Self> {
        let container = sniff(path)?;
        let packetised = matches!(container, Container::Mp4 | Container::Matroska);
        let detail = |e: &Error| match e {
            Error::Unsupported(m) | Error::Decode(m) => m.clone(),
            other => other.to_string(),
        };
        let via_ffmpeg = |tools| {
            ffmpeg::FfmpegReader::open(tools, path).map(|r| MediaReader {
                inner: Inner::Ffmpeg(Box::new(r)),
                // Raw ADTS has no delay metadata for any decoder to apply.
                timing_exact: container != Container::Adts,
            })
        };

        let mut ffmpeg_error = None;
        if packetised {
            if let Some(tools) = ffmpeg::tools() {
                match via_ffmpeg(tools) {
                    Ok(r) => return Ok(r),
                    Err(e) => ffmpeg_error = Some(e),
                }
            }
        }
        let first = match reader::SymphoniaReader::open(path) {
            Ok(r) => {
                let timing_exact = match container {
                    Container::Other => true,
                    Container::Adts => false,
                    // Lossless codecs have no encoder delay to get wrong
                    // (verified sample-identical to FFmpeg for PCM, ALAC, FLAC).
                    Container::Mp4 | Container::Matroska => r.info().lossless,
                };
                return Ok(MediaReader { inner: Inner::Symphonia(Box::new(r)), timing_exact });
            }
            // A missing or unreadable file is not a format problem.
            Err(e @ Error::Io(_)) => return Err(e),
            Err(e) => e,
        };
        let second = match (ffmpeg_error, ffmpeg::tools()) {
            (Some(e), _) => e,
            (None, Some(tools)) => match via_ffmpeg(tools) {
                Ok(r) => return Ok(r),
                Err(e) => e,
            },
            (None, None) => {
                return Err(Error::Unsupported(format!(
                    "{} (FFmpeg not found; installing it enables more formats)",
                    detail(&first)
                )))
            }
        };
        Err(Error::Unsupported(format!(
            "built-in decoder: {}; FFmpeg: {}",
            detail(&first),
            detail(&second)
        )))
    }

    /// False when the decoded audio may be offset from the true timeline by
    /// up to a few thousand samples, with extra samples at the end, because
    /// encoder-delay information was unavailable or not applied. Anything
    /// that must stay in sync with this audio (lyrics, pitch curves, other
    /// tracks) should warn or re-import with FFmpeg available.
    pub fn timing_exact(&self) -> bool {
        self.timing_exact
    }

    /// Which decoder is handling this file.
    pub fn backend(&self) -> Backend {
        match self.inner {
            Inner::Symphonia(_) => Backend::Symphonia,
            Inner::Ffmpeg(_) => Backend::Ffmpeg,
        }
    }

    pub fn info(&self) -> &MediaInfo {
        match &self.inner {
            Inner::Symphonia(r) => r.info(),
            Inner::Ffmpeg(r) => r.info(),
        }
    }

    /// Problems the decoder worked around (skipped packets, concealed
    /// errors). Non-zero means the file is damaged; callers should surface it.
    pub fn decode_errors(&self) -> u64 {
        match &self.inner {
            Inner::Symphonia(r) => r.decode_errors(),
            Inner::Ffmpeg(r) => r.decode_errors(),
        }
    }

    /// Next block of interleaved samples, or `None` at end of stream.
    pub fn next_chunk(&mut self) -> Result<Option<&[f32]>> {
        match &mut self.inner {
            Inner::Symphonia(r) => r.next_chunk(),
            Inner::Ffmpeg(r) => r.next_chunk(),
        }
    }

    /// Sample-accurate seek to an absolute frame of the decoded stream.
    ///
    /// Cheap with the built-in decoder. With FFmpeg it re-decodes from the
    /// start of the file, so projects keep a decoded copy of such assets and
    /// seek in that instead.
    pub fn seek_frame(&mut self, frame: u64) -> Result<()> {
        match &mut self.inner {
            Inner::Symphonia(r) => r.seek_frame(frame),
            Inner::Ffmpeg(r) => r.seek_frame(frame),
        }
    }
}

/// Decode a whole file into memory. Convenience for tests and short clips;
/// long material should be pulled through [`MediaReader::next_chunk`].
pub fn decode_all(path: &Path) -> Result<AudioBuffer> {
    let mut reader = MediaReader::open(path)?;
    let info = reader.info().clone();
    let mut samples = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        samples.extend_from_slice(chunk);
    }
    Ok(AudioBuffer {
        sample_rate: info.sample_rate,
        channels: info.channels as usize,
        samples,
    })
}
