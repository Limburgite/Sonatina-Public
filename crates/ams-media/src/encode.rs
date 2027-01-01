//! Lossless encoders: WAV (hound) and FLAC (flacenc), both pure Rust.

use ams_core::{AudioBuffer, Error, Result};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitDepth {
    I16,
    I24,
    F32,
}

impl BitDepth {
    pub fn bits(self) -> u32 {
        match self {
            BitDepth::I16 => 16,
            BitDepth::I24 => 24,
            BitDepth::F32 => 32,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExportReport {
    pub path: PathBuf,
    pub frames: u64,
    /// Samples that exceeded full scale and had to be clamped. Non-zero means
    /// the exported file is audibly clipped and the caller must say so.
    pub clipped_samples: u64,
}

/// Float -> fixed-point conversion with optional TPDF dither.
pub struct Quantizer {
    scale: f64,
    dither: bool,
    rng: u32,
    pub clipped: u64,
}

impl Quantizer {
    pub fn new(bits: u32, dither: bool) -> Self {
        Quantizer {
            scale: (1u64 << (bits - 1)) as f64,
            dither,
            rng: 0x9E37_79B9,
            clipped: 0,
        }
    }

    fn uniform(&mut self) -> f64 {
        // xorshift32; quality is ample for dither noise.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        self.rng as f64 / u32::MAX as f64 - 0.5
    }

    pub fn quantize(&mut self, x: f32) -> i32 {
        let mut v = x as f64 * self.scale;
        if self.dither {
            v += self.uniform() + self.uniform(); // triangular, +/-1 LSB
        }
        let r = v.round();
        if r > self.scale - 1.0 {
            self.clipped += 1;
            (self.scale - 1.0) as i32
        } else if r < -self.scale {
            self.clipped += 1;
            (-self.scale) as i32
        } else {
            r as i32
        }
    }
}

fn check(buf: &AudioBuffer) -> Result<()> {
    if buf.channels == 0 || buf.sample_rate == 0 {
        return Err(Error::Invalid("buffer has no channels or sample rate".into()));
    }
    if buf.samples.len() % buf.channels != 0 {
        return Err(Error::Invalid("sample count is not a whole number of frames".into()));
    }
    Ok(())
}

/// Writes `path` with `write`. A file that broke off (the disk is full) does
/// not stay: it looks like the whole file, or takes room for ever. One that
/// is there and could not be opened is not ours, and stays.
fn whole<T>(path: &Path, write: impl FnOnce(std::fs::File) -> Result<T>) -> Result<T> {
    let written = write(std::fs::File::create(path)?);
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written
}

pub fn write_wav(path: &Path, buf: &AudioBuffer, depth: BitDepth, dither: bool) -> Result<ExportReport> {
    check(buf)?;
    whole(path, |file| wav(file, path, buf, depth, dither))
}

fn wav(file: std::fs::File, path: &Path, buf: &AudioBuffer, depth: BitDepth, dither: bool) -> Result<ExportReport> {
    let spec = hound::WavSpec {
        channels: buf.channels as u16,
        sample_rate: buf.sample_rate,
        bits_per_sample: depth.bits() as u16,
        sample_format: if depth == BitDepth::F32 {
            hound::SampleFormat::Float
        } else {
            hound::SampleFormat::Int
        },
    };
    let enc = |e: hound::Error| Error::Encode(e.to_string());
    let mut writer = hound::WavWriter::new(std::io::BufWriter::new(file), spec).map_err(enc)?;
    let mut clipped = 0;
    match depth {
        BitDepth::F32 => {
            for &s in &buf.samples {
                writer.write_sample(s).map_err(enc)?;
            }
        }
        BitDepth::I16 => {
            let mut q = Quantizer::new(16, dither);
            for &s in &buf.samples {
                writer.write_sample(q.quantize(s) as i16).map_err(enc)?;
            }
            clipped = q.clipped;
        }
        BitDepth::I24 => {
            let mut q = Quantizer::new(24, dither);
            for &s in &buf.samples {
                writer.write_sample(q.quantize(s)).map_err(enc)?;
            }
            clipped = q.clipped;
        }
    }
    writer.finalize().map_err(enc)?;
    Ok(ExportReport {
        path: path.to_path_buf(),
        frames: buf.frames() as u64,
        clipped_samples: clipped,
    })
}

pub fn write_flac(path: &Path, buf: &AudioBuffer, depth: BitDepth, dither: bool) -> Result<ExportReport> {
    write_flac_tagged(path, buf, depth, dither, &crate::tags::Tags::default())
}

/// [`write_flac`] with a VORBIS_COMMENT block carrying `tags`.
pub fn write_flac_tagged(
    path: &Path,
    buf: &AudioBuffer,
    depth: BitDepth,
    dither: bool,
    tags: &crate::tags::Tags,
) -> Result<ExportReport> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;

    check(buf)?;
    if depth == BitDepth::F32 {
        return Err(Error::Invalid("FLAC stores integer PCM; use 16 or 24 bit".into()));
    }
    if buf.channels > 8 {
        return Err(Error::Invalid("FLAC supports at most 8 channels".into()));
    }
    let mut q = Quantizer::new(depth.bits(), dither);
    let pcm: Vec<i32> = buf.samples.iter().map(|&s| q.quantize(s)).collect();

    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, e)| Error::Encode(format!("flac config: {e:?}")))?;
    let source = flacenc::source::MemSource::from_samples(
        &pcm,
        buf.channels,
        depth.bits() as usize,
        buf.sample_rate as usize,
    );
    let mut stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| Error::Encode(format!("flac encode: {e:?}")))?;
    // flacenc lowers STREAMINFO's minimum block size to the length of the short
    // final frame. The FLAC format excludes the last block from that field, and
    // strict decoders (Symphonia among them) refuse the stream otherwise.
    stream
        .stream_info_mut()
        .set_block_sizes(config.block_size, config.block_size)
        .map_err(|e| Error::Encode(format!("flac stream info: {e:?}")))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| Error::Encode(format!("flac write: {e:?}")))?;
    let mut bytes = sink.as_slice().to_vec();
    crate::tags::add_to_flac_bytes(&mut bytes, tags)?;
    whole(path, |mut file| Ok(std::io::Write::write_all(&mut file, &bytes)?))?;
    Ok(ExportReport {
        path: path.to_path_buf(),
        frames: buf.frames() as u64,
        clipped_samples: q.clipped,
    })
}

/// A write that breaks off (the disk is full) leaves nothing behind. Here
/// the file's bytes are locked by another handle.
#[cfg(windows)]
#[test]
fn a_file_that_could_not_be_written_to_its_end_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let audio = AudioBuffer { sample_rate: 44_100, channels: 1, samples: vec![0.1; 100_000] };
    for (name, write) in [("a.wav", write_wav as fn(&Path, &AudioBuffer, BitDepth, bool) -> Result<ExportReport>), ("a.flac", write_flac)] {
        let path = dir.path().join(name);
        let other = std::fs::File::options().create(true).truncate(false).read(true).write(true).open(&path).unwrap();
        other.lock().unwrap();
        assert!(write(&path, &audio, BitDepth::I24, false).is_err(), "{name}");
        drop(other);
        assert!(!path.exists(), "{name} is left behind");
        write(&path, &audio, BitDepth::I24, false).unwrap();
        assert!(path.exists());
    }
}

/// A file that is there and may not be written to (read-only, or held by a
/// player) is the user's own: nothing of ours is in it, and it stays.
#[cfg(windows)]
#[test]
fn a_file_that_could_not_be_opened_for_writing_stays() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let audio = AudioBuffer { sample_rate: 44_100, channels: 1, samples: vec![0.1; 1000] };
    for (name, write) in [("a.wav", write_wav as fn(&Path, &AudioBuffer, BitDepth, bool) -> Result<ExportReport>), ("a.flac", write_flac)] {
        let path = dir.path().join(name);
        std::fs::write(&path, b"what the user had").unwrap();
        // Others may read, rename and delete it, not write.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1 | 4).open(&path).unwrap();
        let failed = write(&path, &audio, BitDepth::I24, false);
        drop(held);
        assert!(failed.is_err() && path.exists(), "{name} held by another program is deleted");
        let mut only_read = std::fs::metadata(&path).unwrap().permissions();
        only_read.set_readonly(true);
        std::fs::set_permissions(&path, only_read.clone()).unwrap();
        assert!(write(&path, &audio, BitDepth::I24, false).is_err());
        assert!(path.exists(), "{name}, read-only, is deleted");
        assert_eq!(std::fs::read(&path).unwrap(), b"what the user had");
        #[allow(clippy::permissions_set_readonly_false)]
        only_read.set_readonly(false);
        std::fs::set_permissions(&path, only_read).unwrap();
    }
}
