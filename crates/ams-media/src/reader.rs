//! Streaming decoder built on Symphonia (pure Rust, MPL-2.0).
//!
//! Memory use is one decoded packet regardless of file length. Codecs
//! Symphonia cannot decode (notably Opus) are reported as `Unsupported`
//! rather than guessed at; an optional FFmpeg backend is planned for those.

use ams_core::{Error, MediaInfo, Result};
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL, CODEC_TYPE_OPUS};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

pub struct SymphoniaReader {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    buf: Option<SampleBuffer<f32>>,
    /// A decoded packet is waiting in `buf` (set by `open` and never by seek).
    primed: bool,
    /// Samples to drop from the front of the next chunk (after a seek).
    skip: usize,
    eof: bool,
    rate: u32,
    channels: usize,
    info: MediaInfo,
    decode_errors: u64,
}

impl SymphoniaReader {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let format_opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &format_opts, &MetadataOptions::default())
            .map_err(|e| Error::Unsupported(format!("unrecognised container: {e}")))?;
        let format = probed.format;

        let codecs = symphonia::default::get_codecs();
        let mut chosen = None;
        let mut saw_opus = false;
        let mut audio_tracks = 0usize;
        for track in format.tracks() {
            let params = &track.codec_params;
            if params.codec == CODEC_TYPE_NULL {
                continue;
            }
            audio_tracks += 1;
            saw_opus |= params.codec == CODEC_TYPE_OPUS;
            if let Ok(decoder) = codecs.make(params, &DecoderOptions::default()) {
                chosen = Some((track.id, params.clone(), decoder));
                break;
            }
        }
        let Some((track_id, params, decoder)) = chosen else {
            return Err(Error::Unsupported(if saw_opus {
                "audio track is Opus, which the built-in decoder does not support yet \
                 (needs the optional FFmpeg backend)"
                    .into()
            } else if audio_tracks == 0 {
                "no audio track found".into()
            } else {
                format!("{audio_tracks} audio track(s) found but no decoder is available")
            }));
        };

        let codec = codecs
            .get_codec(params.codec)
            .map(|d| d.short_name.to_string())
            .unwrap_or_else(|| "unknown".into());
        let lossless = codec.starts_with("pcm") || matches!(codec.as_str(), "flac" | "alac");

        let mut reader = SymphoniaReader {
            format,
            decoder,
            track_id,
            time_base: params.time_base,
            buf: None,
            primed: false,
            skip: 0,
            eof: false,
            rate: params.sample_rate.unwrap_or(0),
            channels: params.channels.map(|c| c.count()).unwrap_or(0),
            info: MediaInfo {
                codec,
                sample_rate: 0,
                channels: 0,
                bits_per_sample: if lossless { params.bits_per_sample } else { None },
                declared_frames: params.n_frames,
                lossless,
            },
            decode_errors: 0,
        };
        // Decode one packet up front: some streams only reveal their real
        // rate/channel layout once decoding starts.
        reader.primed = reader.decode_next()?;
        if reader.rate == 0 || reader.channels == 0 {
            return Err(Error::Decode("stream has no decodable audio".into()));
        }
        reader.info.sample_rate = reader.rate;
        reader.info.channels = reader.channels as u16;
        Ok(reader)
    }

    pub fn info(&self) -> &MediaInfo {
        &self.info
    }

    /// Packets the decoder rejected and skipped. Non-zero means the file is
    /// damaged; callers should surface it rather than hide it.
    pub fn decode_errors(&self) -> u64 {
        self.decode_errors
    }

    /// Next block of interleaved samples, or `None` at end of stream.
    pub fn next_chunk(&mut self) -> Result<Option<&[f32]>> {
        loop {
            let have = if self.primed {
                self.primed = false;
                true
            } else {
                self.decode_next()?
            };
            if !have {
                return Ok(None);
            }
            let len = self.buf.as_ref().map_or(0, |b| b.len());
            if self.skip >= len {
                self.skip -= len;
                continue;
            }
            break;
        }
        let skip = std::mem::take(&mut self.skip);
        Ok(Some(&self.buf.as_ref().unwrap().samples()[skip..]))
    }

    /// Sample-accurate seek to an absolute frame of this stream.
    pub fn seek_frame(&mut self, frame: u64) -> Result<()> {
        let secs = frame as f64 / self.rate as f64;
        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: Time::from(secs),
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| Error::Decode(format!("seek failed: {e}")))?;
        self.decoder.reset();
        self.primed = false;
        self.eof = false;
        // The demuxer lands on a packet boundary at or before the target;
        // drop the difference so the next chunk starts exactly on `frame`.
        let landed_frame = match self.time_base {
            Some(tb) => {
                let t = tb.calc_time(seeked.actual_ts);
                ((t.seconds as f64 + t.frac) * self.rate as f64).round() as u64
            }
            None => seeked.actual_ts,
        };
        self.skip = frame.saturating_sub(landed_frame) as usize * self.channels;
        Ok(())
    }

    fn decode_next(&mut self) -> Result<bool> {
        if self.eof {
            return Ok(false);
        }
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(SymError::ResetRequired) => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(e) => return Err(Error::Decode(e.to_string())),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    if decoded.frames() == 0 {
                        continue;
                    }
                    let spec = *decoded.spec();
                    let channels = spec.channels.count();
                    let need = decoded.capacity() * channels;
                    if self.buf.as_ref().map_or(true, |b| b.capacity() < need) {
                        self.buf = Some(SampleBuffer::new(decoded.capacity() as u64, spec));
                    }
                    self.rate = spec.rate;
                    self.channels = channels;
                    self.buf.as_mut().unwrap().copy_interleaved_ref(decoded);
                    return Ok(true);
                }
                Err(SymError::DecodeError(_)) => {
                    self.decode_errors += 1;
                    continue;
                }
                Err(SymError::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(e) => return Err(Error::Decode(e.to_string())),
            }
        }
    }
}
