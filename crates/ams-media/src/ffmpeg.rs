//! Optional second decode backend: an external FFmpeg executable.
//!
//! FFmpeg is run as a separate process and talked to over a pipe, never
//! linked, so its licence (LGPL for the builds we target) does not reach into
//! this code and a missing FFmpeg only narrows format support.
//!
//! It is located, in order, via the `AMS_FFMPEG` environment variable (the
//! executable or the directory holding it), next to the running executable,
//! and finally on `PATH`. The environment variable and PATH count only in
//! developer builds (`ams_core::channel`): a package uses the FFmpeg it
//! brought, checked against its components list before it first runs and
//! then held so that it cannot be swapped while the program runs.

use ams_core::{Error, MediaInfo, Result};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FfmpegLicense {
    Lgpl,
    /// Built with `--enable-gpl`: fine to call, not fine to bundle with a
    /// closed-source app.
    Gpl,
    /// Built with `--enable-nonfree`: may not be redistributed at all.
    Nonfree,
}

#[derive(Clone, Debug)]
pub struct FfmpegTools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub version: String,
    pub license: FfmpegLicense,
}

const EXE: &str = if cfg!(windows) { ".exe" } else { "" };

fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flash from a GUI app
    }
    cmd
}

fn check(dir: Option<&Path>) -> Option<FfmpegTools> {
    let locate = |name: &str| match dir {
        Some(d) => d.join(format!("{name}{EXE}")),
        None => PathBuf::from(name),
    };
    let (ffmpeg, ffprobe) = (locate("ffmpeg"), locate("ffprobe"));
    let out = command(&ffmpeg).args(["-hide_banner", "-version"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    command(&ffprobe).args(["-hide_banner", "-version"]).output().ok().filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("ffmpeg version "))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or("unknown")
        .to_string();
    let license = if text.contains("--enable-nonfree") {
        FfmpegLicense::Nonfree
    } else if text.contains("--enable-gpl") {
        FfmpegLicense::Gpl
    } else {
        FfmpegLicense::Lgpl
    };
    Some(FfmpegTools { ffmpeg, ffprobe, version, license })
}

/// The folders FFmpeg may come from, in order, and whether PATH may be
/// searched after them.
fn places() -> (Vec<PathBuf>, bool) {
    // The Android app brings none, and there is no other to find.
    if cfg!(target_os = "android") {
        return (Vec::new(), false);
    }
    if let Some(configured) = ams_core::channel::dev_override("AMS_FFMPEG").map(PathBuf::from) {
        let dir = if configured.is_dir() { Some(configured) } else { configured.parent().map(Path::to_path_buf) };
        // An explicit setting that does not work is not silently replaced
        // by whatever happens to be on PATH.
        return (dir.into_iter().collect(), false);
    }
    let dirs = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .map(|exe_dir| vec![exe_dir.clone(), exe_dir.join("ffmpeg")])
        .unwrap_or_default();
    (dirs, ams_core::channel::is_dev())
}

/// Where FFmpeg and ffprobe are, without running them: for showing at
/// start whether FFmpeg is there. `None` when it is not in one of the
/// program's own places (a developer build may still find it on PATH when
/// it is first used).
pub fn find() -> Option<PathBuf> {
    places().0.into_iter().find(|dir| dir.join(format!("ffmpeg{EXE}")).is_file() && dir.join(format!("ffprobe{EXE}")).is_file())
}

/// Why the FFmpeg the package brought was not used: one of its programs
/// did not match the components list when it was first needed (see
/// [`tools`]). Only reports: never looks FFmpeg up itself.
pub fn damage() -> Option<&'static str> {
    DAMAGE.get().map(String::as_str)
}

/// The FFmpeg installation, if it has already been looked up (by its first
/// use): for showing its version without running it.
pub fn known() -> Option<&'static FfmpegTools> {
    TOOLS.get().and_then(Option::as_ref)
}

static TOOLS: OnceLock<Option<FfmpegTools>> = OnceLock::new();

static DAMAGE: OnceLock<String> = OnceLock::new();
/// The checked programs, held for as long as this process runs.
static HELD: std::sync::Mutex<Vec<ams_core::integrity::Pinned>> = std::sync::Mutex::new(Vec::new());

/// Before the package's ffmpeg and ffprobe first run: both checked in full
/// against the components list and held. False (and [`damage`] says why)
/// when one does not match.
fn checked(dir: &Path) -> bool {
    for name in ["ffmpeg", "ffprobe"] {
        match ams_core::integrity::verify_component(&dir.join(format!("{name}{EXE}"))) {
            Ok(Some(pinned)) => HELD.lock().unwrap_or_else(|p| p.into_inner()).push(pinned),
            Ok(None) => {}
            Err(e) => {
                let _ = DAMAGE.set(e.to_string());
                return false;
            }
        }
    }
    true
}

/// The FFmpeg installation this process will use, if any. Looked up once,
/// when it is first needed.
pub fn tools() -> Option<&'static FfmpegTools> {
    TOOLS
        .get_or_init(|| {
            let (dirs, path_too) = places();
            for dir in dirs {
                if dir.join(format!("ffmpeg{EXE}")).is_file() {
                    if !checked(&dir) {
                        return None;
                    }
                    if let Some(found) = check(Some(&dir)) {
                        return Some(found);
                    }
                }
            }
            if path_too {
                check(None)
            } else {
                None
            }
        })
        .as_ref()
}

/// `file:<path>` so that a file name can never be read as an option or as
/// another protocol.
fn input_arg(path: &Path) -> OsString {
    let mut arg = OsString::from("file:");
    arg.push(path);
    arg
}

fn last_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no error message")
        .trim()
        .to_string()
}

fn probe(tools: &FfmpegTools, path: &Path) -> Result<MediaInfo> {
    let out = command(&tools.ffprobe)
        .args(["-v", "error", "-protocol_whitelist", "file,pipe", "-select_streams", "a:0"])
        .args(["-show_entries", "stream=codec_name,sample_rate,channels,bits_per_raw_sample,duration_ts,time_base"])
        .args(["-of", "json", "-i"])
        .arg(input_arg(path))
        .output()?;
    if !out.status.success() {
        return Err(Error::Unsupported(last_line(&out.stderr)));
    }
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let stream = json["streams"].get(0).ok_or_else(|| Error::Unsupported("no audio track found".into()))?;
    let number = |key: &str| -> Option<u64> {
        match &stream[key] {
            serde_json::Value::Number(n) => n.as_u64(),
            serde_json::Value::String(s) => s.parse().ok(),
            _ => None,
        }
    };
    let codec = stream["codec_name"].as_str().unwrap_or("unknown").to_string();
    let sample_rate = number("sample_rate").unwrap_or(0) as u32;
    let channels = number("channels").unwrap_or(0) as u16;
    if sample_rate == 0 || channels == 0 {
        return Err(Error::Unsupported(format!("audio stream ({codec}) reports no sample rate or channels")));
    }
    let lossless = codec.starts_with("pcm_")
        || matches!(codec.as_str(), "flac" | "alac" | "ape" | "wavpack" | "tta" | "mlp" | "truehd" | "wmalossless" | "tak");
    // Only trust the declared length when it is counted in samples.
    let declared_frames = match stream["time_base"].as_str() {
        Some(tb) if tb == format!("1/{sample_rate}") => number("duration_ts"),
        _ => None,
    };
    Ok(MediaInfo {
        codec,
        sample_rate,
        channels,
        bits_per_sample: if lossless { number("bits_per_raw_sample").filter(|&b| b > 0).map(|b| b as u32) } else { None },
        declared_frames,
        lossless,
    })
}

/// Lossy formats FFmpeg can write for us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderFormat {
    /// MP3 via libmp3lame.
    Mp3 { kbps: u32 },
    /// AAC in an M4A container, FFmpeg's built-in encoder.
    M4a { kbps: u32 },
    /// Apple Lossless. The input must be integer PCM.
    Alac { bits: u16 },
    Flac,
}
/// Backward compatibility for existing callers.
pub type LossyFormat = EncoderFormat;

/// Encode an audio file (normally a WAV we just rendered) to a lossy format.
/// The input is only read; an existing output is replaced.
pub fn encode(tools: &FfmpegTools, input: &Path, output: &Path, format: LossyFormat) -> Result<()> {
    encode_tagged(tools, input, output, format, &crate::tags::Tags::default())
}

/// [`encode`], writing `tags` where players read them: an ID3v2.3 tag of our
/// own in front of an MP3 (FFmpeg cannot write USLT lyrics), FFmpeg's own
/// ©nam / ©ART / ©lyr / ©cmt atoms in an M4A.
pub fn encode_tagged(
    tools: &FfmpegTools,
    input: &Path,
    output: &Path,
    format: LossyFormat,
    tags: &crate::tags::Tags,
) -> Result<()> {
    let mut cmd = command(&tools.ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-y", "-i"]).arg(input_arg(input));
    let meta = match format {
        EncoderFormat::M4a { .. } | EncoderFormat::Alac { .. } | EncoderFormat::Flac if !tags.is_empty() => {
            let name = output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let meta = output.with_file_name(format!(".{name}.ffmeta"));
            std::fs::write(&meta, crate::tags::ffmetadata(tags))?;
            cmd.args(["-f", "ffmetadata", "-i"]).arg(input_arg(&meta)).args(["-map_metadata", "1"]);
            Some(meta)
        }
        _ => {
            cmd.args(["-map_metadata", "-1"]);
            None
        }
    };
    cmd.args(["-map", "0:a:0", "-vn"]);
    match format {
        LossyFormat::Mp3 { kbps } => {
            cmd.args(["-c:a", "libmp3lame", "-b:a"]).arg(format!("{kbps}k")).args(["-id3v2_version", "0", "-f", "mp3"])
        }
        EncoderFormat::Flac => cmd.args(["-c:a", "flac", "-f", "flac"]),
        EncoderFormat::Alac { bits } => {
            let mode = if bits == 16 { "s16p" } else { "s32p" };
            cmd.args(["-c:a", "alac", "-sample_fmt", mode, "-bits_per_raw_sample"])
                .arg(bits.to_string()).args(["-movflags", "+faststart", "-f", "ipod"])
        }
        LossyFormat::M4a { kbps } => cmd.args(["-c:a", "aac", "-b:a"]).arg(format!("{kbps}k")).args(["-movflags", "+faststart", "-f", "ipod"]),
    };
    let out = cmd.arg(input_arg(output)).output();
    if let Some(meta) = meta {
        let _ = std::fs::remove_file(meta);
    }
    let out = out?;
    if !out.status.success() {
        let _ = std::fs::remove_file(output);
        return Err(Error::Encode(last_line(&out.stderr)));
    }
    if matches!(format, LossyFormat::Mp3 { .. }) {
        if let Err(e) = crate::tags::add_to_mp3(output, tags) {
            let _ = std::fs::remove_file(output);
            return Err(e);
        }
    }
    Ok(())
}

const READ_BYTES: usize = 1 << 16;

pub(crate) struct FfmpegReader {
    tools: &'static FfmpegTools,
    path: PathBuf,
    info: MediaInfo,
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_thread: Option<JoinHandle<()>>,
    bytes: Vec<u8>,
    carried: usize,
    samples: Vec<f32>,
    primed: bool,
    eof: bool,
    frames_out: u64,
    errors: u64,
}

impl FfmpegReader {
    pub fn open(tools: &'static FfmpegTools, path: &Path) -> Result<Self> {
        let info = probe(tools, path)?;
        let mut reader = FfmpegReader {
            tools,
            path: path.to_path_buf(),
            info,
            child: None,
            stdout: None,
            stderr: Arc::new(Mutex::new(Vec::new())),
            stderr_thread: None,
            // Room for what is carried over: up to one frame less a byte,
            // which with many channels is more than the 64 this once had.
            bytes: vec![0; READ_BYTES + 64],
            carried: 0,
            samples: Vec::new(),
            primed: false,
            eof: false,
            frames_out: 0,
            errors: 0,
        };
        let frame = 4 * reader.info.channels as usize;
        reader.bytes.resize(READ_BYTES + frame.max(64), 0);
        reader.spawn(0)?;
        // Decode the first block now so an undecodable stream fails at open.
        reader.primed = reader.fill()?;
        if !reader.primed {
            return Err(Error::Decode("stream has no decodable audio".into()));
        }
        Ok(reader)
    }

    pub fn info(&self) -> &MediaInfo {
        &self.info
    }

    pub fn decode_errors(&self) -> u64 {
        self.errors
    }

    fn spawn(&mut self, start_frame: u64) -> Result<()> {
        self.stop();
        let mut cmd = command(&self.tools.ffmpeg);
        cmd.args(["-v", "error", "-nostdin", "-protocol_whitelist", "file,pipe", "-i"])
            .arg(input_arg(&self.path))
            .args(["-map", "0:a:0", "-vn", "-sn", "-dn"]);
        if start_frame > 0 {
            // Re-stamp frames by sample count first, so the trim point is
            // relative to the decoded output whatever the stream's own
            // start time is. Decodes from the beginning: exact, not fast.
            cmd.arg("-af").arg(format!("asetpts=N/SR/TB,atrim=start_sample={start_frame}"));
        }
        cmd.args(["-f", "f32le", "-c:a", "pcm_f32le", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        self.stdout = child.stdout.take();
        let mut err_pipe = child.stderr.take().expect("stderr was piped");
        self.stderr = Arc::new(Mutex::new(Vec::new()));
        let sink = self.stderr.clone();
        self.stderr_thread = Some(std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err_pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut held = sink.lock().unwrap();
                if held.len() < (1 << 16) {
                    held.extend_from_slice(&buf[..n]);
                }
            }
        }));
        self.child = Some(child);
        self.carried = 0;
        self.eof = false;
        self.primed = false;
        Ok(())
    }

    fn stop(&mut self) {
        self.stdout = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
    }

    /// Read the next block into `self.samples`. Returns false at end of stream.
    fn fill(&mut self) -> Result<bool> {
        if self.eof {
            return Ok(false);
        }
        let frame_bytes = 4 * self.info.channels as usize;
        loop {
            let stdout = self.stdout.as_mut().expect("decoder process is running");
            let n = stdout.read(&mut self.bytes[self.carried..self.carried + READ_BYTES])?;
            if n == 0 {
                return self.finish();
            }
            let have = self.carried + n;
            let whole = have - have % frame_bytes;
            if whole == 0 {
                self.carried = have;
                continue;
            }
            self.samples.clear();
            self.samples.extend(
                self.bytes[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            );
            self.bytes.copy_within(whole..have, 0);
            self.carried = have - whole;
            self.frames_out += (whole / frame_bytes) as u64;
            return Ok(true);
        }
    }

    fn finish(&mut self) -> Result<bool> {
        self.eof = true;
        self.stdout = None;
        let status = match self.child.take() {
            Some(mut child) => Some(child.wait()?),
            None => None,
        };
        if let Some(t) = self.stderr_thread.take() {
            let _ = t.join();
        }
        let stderr = std::mem::take(&mut *self.stderr.lock().unwrap());
        let complaints = String::from_utf8_lossy(&stderr).lines().filter(|l| !l.trim().is_empty()).count() as u64;
        let failed = status.map_or(false, |s| !s.success());
        if failed && self.frames_out == 0 {
            return Err(Error::Decode(last_line(&stderr)));
        }
        // With `-v error` every line is a decode problem FFmpeg worked around.
        self.errors += complaints.max(failed as u64);
        Ok(false)
    }

    pub fn next_chunk(&mut self) -> Result<Option<&[f32]>> {
        let have = if self.primed {
            self.primed = false;
            true
        } else {
            self.fill()?
        };
        Ok(if have { Some(&self.samples) } else { None })
    }

    pub fn seek_frame(&mut self, frame: u64) -> Result<()> {
        self.frames_out = 0;
        self.spawn(frame)
    }
}

impl Drop for FfmpegReader {
    fn drop(&mut self) {
        self.stop();
    }
}
