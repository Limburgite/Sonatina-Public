//! Sound on the disk while it is worked on: stereo at 44.1 kHz in 16 bit,
//! interleaved, without a header.

use ams_core::Result;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// What both networks were trained with.
pub const RATE: u32 = 44_100;
const FRAME: usize = 4;
/// The scale of the decoders: a song in 16 bit stays what it is.
const SCALE: f32 = 32_768.0;

pub struct PcmWriter {
    file: BufWriter<File>,
    samples: usize,
}

impl PcmWriter {
    pub fn create(path: &Path) -> Result<Self> {
        Ok(PcmWriter { file: BufWriter::with_capacity(1 << 18, File::create(path)?), samples: 0 })
    }

    /// Interleaved stereo at [`RATE`].
    pub fn push(&mut self, stereo: &[f32]) -> Result<()> {
        for x in stereo {
            // `as` keeps to the range.
            self.file.write_all(&((x * SCALE).round() as i16).to_le_bytes())?;
        }
        self.samples += stereo.len();
        Ok(())
    }

    /// Frames written.
    pub fn finish(mut self) -> Result<usize> {
        self.file.flush()?;
        Ok(self.samples / 2)
    }
}

pub struct Pcm {
    file: File,
    frames: usize,
    bytes: Vec<u8>,
}

impl Pcm {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let frames = file.metadata()?.len() as usize / FRAME;
        Ok(Pcm { file, frames, bytes: Vec::new() })
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    /// The bytes from frame `at` on, `len` frames of them as far as there are
    /// any, and how many frames before the start were asked for.
    fn fetch(&mut self, at: i64, len: usize) -> Result<usize> {
        let before = ((-at).max(0) as usize).min(len);
        let from = (at.max(0) as usize).min(self.frames);
        self.bytes.resize((len - before).min(self.frames - from) * FRAME, 0);
        self.file.seek(SeekFrom::Start((from * FRAME) as u64))?;
        self.file.read_exact(&mut self.bytes)?;
        Ok(before)
    }

    fn samples(&self) -> impl Iterator<Item = i16> + '_ {
        self.bytes.as_chunks().0.iter().map(|b| i16::from_le_bytes(*b))
    }

    /// Fill `out` (interleaved) from frame `at` on.
    pub fn read(&mut self, at: i64, out: &mut [i16]) -> Result<()> {
        let before = self.fetch(at, out.len() / 2)?;
        out.fill(0);
        out[2 * before..].iter_mut().zip(self.samples()).for_each(|(o, x)| *o = x);
        Ok(())
    }

    /// Fill `out`, the whole left channel and then the whole right one, from
    /// frame `at` on; silence before the start and after the end. Returns
    /// the loudest sample.
    pub(super) fn read_apart(&mut self, at: i64, out: &mut [f32]) -> Result<f32> {
        let len = out.len() / 2;
        let before = self.fetch(at, len)?;
        out.fill(0.0);
        let (left, right) = out.split_at_mut(len);
        let mut loudest = 0.0f32;
        for (i, x) in self.samples().enumerate() {
            let x = x as f32 / SCALE;
            loudest = loudest.max(x.abs());
            (if i % 2 == 0 { &mut *left } else { &mut *right })[before + i / 2] = x;
        }
        Ok(loudest)
    }
}
