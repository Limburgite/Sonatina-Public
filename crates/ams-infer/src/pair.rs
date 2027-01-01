//! Vocals and accompaniment on a phone, by two small networks.
//!
//! * Fast: the first network alone. It knows the song up to 11 kHz only;
//!   above that the voice is taken to have the share it has just below.
//! * Precise: then the second one, about five times the work, and both
//!   combined with local spectral weights and a coherence gate,
//!   nothing where only one does.
//!
//! The accompaniment is what is left of the song when the voice has been
//! taken out thoroughly ([`rest`]); where nobody sings it is the song.
//!
//! Made for little memory: the song and the voices lie on the disk
//! ([`pcm`]), and one block at a time is worked on. For a song of four
//! minutes that is, beside the runtime and the loaded network,
//!
//! * first network: 4.2 MB sound in and 4.2 MB out, 8.4 MB spectra, 8.4 MB
//!   sizes and masks, and 8.4 MB the network's answers: 34 MB;
//! * second network: 2.1 MB sound in and 2.1 MB out, 8.4 MB spectra and
//!   8.4 MB answer: 21 MB;
//! * levels for the rule: 0.2 MB (0.5 MB for ten minutes, the only thing
//!   that grows with the song).
//!
//! The networks themselves need more while they compute. Measured on Windows
//! for the whole process, runtime included: 173 MB with the first one,
//! 284 MB with the second, however long the song is. On the disk the song
//! and each voice take 10.6 MB a minute: 127 MB for four minutes in the
//! precise mode.

mod blend;
mod first;
mod fourier;
mod gate;
mod pcm;
mod rest;
mod second;
#[cfg(test)]
mod tests;

use crate::model::sha256_file;
use crate::runtime::{open_session_with, Device};
use ams_core::{Error, Result};
use gate::Levels;
use ort::session::Session;
pub use pcm::{Pcm, PcmWriter, RATE};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Fast,
    Precise,
}

impl Mode {
    /// What is written into the song; changes when the result does.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Fast => "spleeter-2stems, rule 3",
            Mode::Precise => "spleeter-2stems + urktv-fast-v2, rule 3",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The first network.
    Listening,
    /// The second one.
    ListeningAgain,
    /// Putting the parts together and handing them over.
    Joining,
}

/// The networks' files, beside each other in one folder, and their SHA-256.
const FIRST: [(&str, &str); 2] = [
    ("spleeter-vocals.onnx", "24cef84aedcd1fe87c0b743ef3370ad34dc1fabf6c9014d6128a75a538c7b668"),
    ("spleeter-accompaniment.onnx", "d14cea55793cc531a5875f5f4da08207d1c5ab9292e8e0099a104eecb014fcc0"),
];
const SECOND: (&str, &str) = ("urktv.onnx", "4bd8a2a9aa6555f1e71258415b0e888baa36ac6a8fd33ac87db7354e4d33e6dc");

/// What the steps cost beside each other: processor time per minute of song.
const COSTS: [f32; 3] = [1.0, 5.0, 0.4];

/// Below this, relative to the song's loudest sample, a voice is none: -60 dB
/// as a mean square.
const QUIET: f32 = 1e-6;
/// Sound below this (-80 dB of full scale) is silence.
const SILENT: f32 = 1e-4;

/// Are the files `mode` needs there and right? A wrong byte in them makes
/// wrong parts without any error. Each file is read once per process, and
/// again when it has changed.
pub fn check(models: &Path, mode: Mode) -> Result<()> {
    static RIGHT: Mutex<Vec<(PathBuf, u64, SystemTime)>> = Mutex::new(Vec::new());
    for (name, sha256) in FIRST.iter().chain((mode == Mode::Precise).then_some(&SECOND)) {
        let file = models.join(name);
        let about = std::fs::metadata(&file).map_err(|e| Error::Invalid(format!("{name}: {e}")))?;
        let seen = (file, about.len(), about.modified()?);
        let mut right = RIGHT.lock().unwrap_or_else(|p| p.into_inner());
        if right.contains(&seen) {
            continue;
        }
        if sha256_file(&seen.0)? != *sha256 {
            return Err(Error::Invalid(format!("{name} is damaged")));
        }
        right.push(seen);
    }
    Ok(())
}

/// Threads for the networks. A phone has at most four fast cores, and the
/// work waits for the slowest.
fn threads(asked: usize) -> usize {
    match asked {
        0 => std::thread::available_parallelism().map_or(4, |n| n.get()).min(4),
        n => n,
    }
}

/// Without the runtime's arena: with it the process takes 356 instead of
/// 284 MB and is no faster (four minutes of song, 4 threads, Windows).
fn open(models: &Path, name: &str, threads: usize) -> Result<Session> {
    open_session_with(&models.join(name), Device::Cpu, threads, false)
}

/// The share of the whole work that is done. It never goes back, and what is
/// left out only makes it faster.
struct Meter<'a> {
    tell: &'a mut dyn FnMut(Step, f32) -> bool,
    step: Step,
    from: f32,
    to: f32,
}

impl Meter<'_> {
    /// The next step takes `cost`, all after it `after`.
    fn begin(&mut self, step: Step, cost: f32, after: f32) {
        self.from = self.to;
        self.to = if after > 0.0 { self.from + (1.0 - self.from) * cost / (cost + after) } else { 1.0 };
        self.step = step;
    }

    /// `done` of this step, 0 to 1. An error when the work is to stop.
    fn at(&mut self, done: f32) -> Result<()> {
        if (self.tell)(self.step, self.from + (self.to - self.from) * done) {
            Ok(())
        } else {
            Err(Error::Invalid("cancelled".into()))
        }
    }
}

/// Gets the voice and the accompaniment piece by piece, equally long,
/// interleaved stereo at [`RATE`].
pub type Take<'a> = &'a mut dyn FnMut(&[i16], &[i16]) -> Result<()>;

/// What to separate and where.
pub struct Job<'a> {
    /// Folder of the networks, checked with [`check`].
    pub models: &'a Path,
    pub mode: Mode,
    /// 0 chooses.
    pub threads: usize,
    /// Written with [`PcmWriter`].
    pub song: &'a Path,
    /// Folder for the voices meanwhile. The caller removes it.
    pub scratch: &'a Path,
}

/// Separate a song. `tell` hears the share of the work that is done, between
/// any two blocks (at most 12 s of song), and returns `false` to stop.
pub fn separate(job: &Job, tell: &mut dyn FnMut(Step, f32) -> bool, take: Take) -> Result<()> {
    let threads = threads(job.threads);
    let mut song = Pcm::open(job.song)?;
    let mut meter = Meter { tell, step: Step::Listening, from: 0.0, to: 0.0 };
    let [once, again, joining] = COSTS;
    let precise = job.mode == Mode::Precise;

    meter.begin(Step::Listening, once, joining + if precise { again } else { 0.0 });
    let mut net = first::Net::open(job.models, threads)?;
    let voice = job.scratch.join("voice-1.pcm");
    let mut heard = Heard::create(&voice)?;
    let loudest = net.voice(&mut song, &mut |x| heard.push(x), &mut |done| meter.at(done))?;
    let levels = heard.finish()?;
    let mut voice = Pcm::open(&voice)?;
    // Never both in memory.
    drop(net);
    if !precise {
        meter.begin(Step::Joining, joining, 0.0);
        return join(&mut song, &mut voice, None, take, &mut meter);
    }

    // Where the first one hears nothing the rule gives everything back to
    // the instruments whatever the second one says: it is not asked. In a
    // song with long breaks that changed the voice by -114 dB of full scale.
    let quiet = QUIET * loudest * loudest;
    let wanted: Vec<bool> = (0..second::blocks(song.frames()))
        .map(|i| levels[gate::reach(second::span(i, song.frames()), levels.len())].iter().any(|l| *l > quiet))
        .collect();
    let share = wanted.iter().filter(|w| **w).count() as f32 / wanted.len().max(1) as f32;
    meter.begin(Step::ListeningAgain, again * share, joining);
    let other = job.scratch.join("voice-2.pcm");
    let mut heard = Heard::create(&other)?;
    let mut overlap = gate::Cross::default();
    if wanted.contains(&true) {
        let mut net = second::Net::open(job.models, threads, second::highs_twice())?;
        let mut original = Pcm::open(job.song)?;
        net.voice(&mut song, &wanted, &mut |x| { overlap.push(&mut voice, &mut original, x)?; heard.push(x) }, &mut |done| meter.at(done))?;
    } else {
        for at in (0..song.frames()).step_by(RATE as usize) {
            heard.push(&vec![0.0; 2 * (song.frames() - at).min(RATE as usize)])?;
        }
    }
    let other_levels = heard.finish()?;
    let mut other = Pcm::open(&other)?;
    meter.begin(Step::Joining, joining, 0.0);
    let open = overlap.apply(&levels, &other_levels, gate::agreement(&levels, &other_levels));
    join(&mut song, &mut voice, Some((&mut other, &open)), take, &mut meter)
}

/// A voice on its way to the disk, and how loud it is.
struct Heard {
    file: PcmWriter,
    levels: Levels,
}

impl Heard {
    fn create(path: &Path) -> Result<Self> {
        Ok(Heard { file: PcmWriter::create(path)?, levels: Levels::default() })
    }

    fn push(&mut self, stereo: &[f32]) -> Result<()> {
        self.levels.push(stereo);
        self.file.push(stereo)
    }

    fn finish(self) -> Result<Vec<f32>> {
        self.file.finish()?;
        Ok(self.levels.finish())
    }
}

/// The voice is `first`, or a spectral blend with the other as far as the
/// gate is open; the accompaniment is what [`rest`] leaves of the song.
fn join(song: &mut Pcm, first: &mut Pcm, mut second: Option<(&mut Pcm, &gate::Window)>, take: Take, meter: &mut Meter) -> Result<()> {
    use rest::{Rest, AROUND, PIECE};
    let frames = song.frames();
    let mut blend = second.as_ref().map(|_| blend::Blend::new());
    let mut rest = Rest::new(second.is_some());
    // The voice around the piece at hand: what comes after it is needed too.
    let mut voice = vec![0i16; 2 * (PIECE + 2 * AROUND)];
    let mut ahead = vec![0i16; 2 * PIECE];
    let [mut whole, mut left] = [(); 2].map(|_| vec![0i16; 2 * PIECE]);
    let mut next = |at: usize, ahead: &mut [i16]| -> Result<()> {
        ahead.fill(0);
        let len = 2 * PIECE.min(frames.saturating_sub(at));
        match (&mut second, &mut blend) {
            _ if len == 0 => Ok(()),
            (Some((second, open)), Some(blend)) => blend.read(first, second, at, &mut ahead[..len], open),
            _ => first.read(at as i64, &mut ahead[..len]),
        }
    };
    next(0, &mut ahead)?;
    for at in (0..frames).step_by(PIECE) {
        meter.at(at as f32 / frames as f32)?;
        // The last piece and what followed it move to the front.
        voice.copy_within(2 * PIECE.., 0);
        voice[2 * AROUND..2 * (AROUND + PIECE)].copy_from_slice(&ahead);
        next(at + PIECE, &mut ahead)?;
        voice[2 * (AROUND + PIECE)..].copy_from_slice(&ahead[..2 * AROUND]);
        let len = 2 * PIECE.min(frames - at);
        rest.read(song, &voice, at, &mut whole[..len], &mut left[..len])?;
        take(&whole[..len], &left[..len])?;
    }
    meter.at(1.0)
}
