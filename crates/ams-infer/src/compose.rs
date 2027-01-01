//! Song writing with ACE Music v1 Flash: a description and (optionally)
//! lyrics in, a finished stereo song at 48 kHz out, published piece by piece
//! while it is written.
//!
//! The model runs in PyTorch, in a Python process of its own. The program it
//! runs is Sonatina's own implementation of the model
//! (`workers/acemusic/sonatina_acemusic.py`, built into this crate and
//! written out next to its log when it starts), not code published with the
//! model. Three models run in turn: a looped language model writes a plan,
//! optionally an ABC score, then the music as tokens; a DiT turns them into
//! audio latents window by window; a spectral decoder makes the sound.
//!
//! Nothing here downloads anything, and nothing starts the worker but a song
//! (or [`Composer::start`] called on purpose): whether songs can be written
//! is found out from files alone ([`Setup::detect`]). The worker loads each
//! part when the song needs it and ends by itself after a few idle minutes.
//!
//! The model is used under the ACE Music v1 Flash Community License
//! Agreement ([`NOTICE`]); every product that uses it shows "ACE Music"
//! linked to [`ATTRIBUTION_URL`].

use crate::worker::{Incoming, Worker};
use ams_core::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The worker program, as built into this crate.
pub const WORKER_SCRIPT: &str = if ams_core::channel::is_stable() { "" }
    else { include_str!("../../../workers/acemusic/sonatina_acemusic.py") };
/// The name it is written out under.
pub const WORKER_FILE: &str = "sonatina_acemusic.py";
/// Protocol version the worker must speak.
pub const PROTOCOL: u64 = 1;
/// The model's name, as the licence writes it.
pub const MODEL_NAME: &str = "ACE Music v1 Flash";
/// Folder name of the model inside the model store.
pub const MODEL_FOLDER: &str = "ace-music-v1-flash";
/// Revision of `ACE-Music/ACE-Music-V1-Flash` the sizes and checksums below
/// are from.
pub const MODEL_REVISION: &str = "24af681c6be59f85cca8213a898de2e0b854ea04";
/// Where the licence's attribution link points (§3: the text "ACE Music"
/// linked here, on the screen where music is made and on the about page).
pub const ATTRIBUTION_URL: &str = "https://acemusic.ai";
/// The NOTICE text the licence requires with every copy (§3.3).
pub const NOTICE: &str = "ACE Music v1 Flash is licensed under the ACE Music v1 Flash Community License Agreement, Copyright © 2026 TimeDomain, Inc. All Rights Reserved.";
/// Revision date of the model's Acceptable Use Policy (LICENSE, Exhibit A).
/// Users accept the terms of §5 and that policy before their first song
/// (§5.2); a new revision asks again.
pub const TERMS_REVISION: &str = "2026-12-26";
/// How long the worker may wait for the next song before it ends by itself
/// and gives back all its memory. Default is five minutes.
/// `AMS_FLASH_IDLE_SECS` overrides it.
pub const IDLE_EXIT: Duration = Duration::from_secs(5 * 60);

/// The idle time to use: [`IDLE_EXIT`], or `AMS_FLASH_IDLE_SECS` (for tests
/// and for whoever wants the worker gone sooner or kept longer).
pub fn idle_exit() -> Duration {
    ams_core::channel::dev_override("AMS_FLASH_IDLE_SECS").and_then(|v| v.into_string().ok()).and_then(|v| v.trim().parse::<f64>().ok()).filter(|s| s.is_finite() && *s >= 1.0).map(Duration::from_secs_f64).unwrap_or(IDLE_EXIT)
}

/// Precision of the language model: one folder of the model each. Only one
/// is ever loaded; the hardware tier decides which.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Precision {
    Int4,
    Fp8,
    Bf16,
}

impl Precision {
    pub const ALL: [Precision; 3] = [Precision::Int4, Precision::Fp8, Precision::Bf16];

    /// As the worker names it.
    pub fn name(self) -> &'static str {
        match self {
            Precision::Int4 => "int4",
            Precision::Fp8 => "fp8",
            Precision::Bf16 => "bf16",
        }
    }

    pub fn folder(self) -> &'static str {
        match self {
            Precision::Int4 => "lm-int4",
            Precision::Fp8 => "lm-fp8",
            Precision::Bf16 => "lm",
        }
    }

    /// From a name such as `int4`, `bf16` or a tier's longer description
    /// (`int4-kernel`, `BF16 eager`).
    pub fn parse(text: &str) -> Option<Precision> {
        let text = text.to_ascii_lowercase();
        Precision::ALL.into_iter().find(|p| text.contains(p.name()))
    }
}

/// What a model file belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Dit,
    Decoder,
    Lm(Precision),
}

const INT4: Part = Part::Lm(Precision::Int4);
const FP8: Part = Part::Lm(Precision::Fp8);
const BF16: Part = Part::Lm(Precision::Bf16);

/// Every file the worker reads: the part it belongs to, its path in the
/// model folder, its size in bytes and the SHA-256 the publisher lists for
/// the large ones. Files of
/// the download the worker never opens (chat templates, processor configs,
/// the DiT tokenizer's vocab and merges) are not required.
pub const MODEL_FILES: &[(Part, &str, u64, Option<&str>)] = &[
    (Part::Dit, "dit/config.json", 2580, None),
    (Part::Dit, "dit/weights.safetensors", 5_875_962_576, Some("338b34787ac0dd4b35310de62f6025bd0a1fd4a33e89daf0aa602cc2f1252db9")),
    (Part::Dit, "dit/tokenizer/tokenizer.json", 12_807_982, Some("5f9e4d4901a92b997e463c1f46055088b6cca5ca61a6522d1b9f64c4bb81cb42")),
    (Part::Decoder, "decoder/config.json", 144, None),
    (Part::Decoder, "decoder/weights.safetensors", 724_341_928, Some("e36eb8810b8eb80ab82de01996c911a3633eeb4b7ddb0c54c7ca469219790d77")),
    (INT4, "lm-int4/config.json", 3745, None),
    (INT4, "lm-int4/model.safetensors", 1_945_159_008, Some("042be39c216bf4915600b479dbe13a8541974a2c7d1b20ca90a88280400a145b")),
    (INT4, "lm-int4/loop/config.json", 105, None),
    (INT4, "lm-int4/loop/weights.safetensors", 8_397_032, Some("c89242cc2f040dc5c845f7c200cc2eb699a5158362968727b1d09ee0beb42c75")),
    (INT4, "lm-int4/tokenizer.json", 26_084_173, Some("180dc437638af067d84fa6fc44cc14a0073785b6451684dd2a0c25115b4814e9")),
    (INT4, "lm-int4/tokenizer_config.json", 1167, None),
    (FP8, "lm-fp8/config.json", 3696, None),
    (FP8, "lm-fp8/model.safetensors", 2_526_509_664, Some("5b579816eb6d389533a14d0a2531f2aeb51946d75b544b4d386a96e862d2810c")),
    (FP8, "lm-fp8/loop/config.json", 105, None),
    (FP8, "lm-fp8/loop/weights.safetensors", 8_397_032, Some("c89242cc2f040dc5c845f7c200cc2eb699a5158362968727b1d09ee0beb42c75")),
    (FP8, "lm-fp8/tokenizer.json", 26_084_173, Some("180dc437638af067d84fa6fc44cc14a0073785b6451684dd2a0c25115b4814e9")),
    (FP8, "lm-fp8/tokenizer_config.json", 1167, None),
    (BF16, "lm/config.json", 2671, None),
    (BF16, "lm/model.safetensors", 3_896_914_424, Some("f0349b60748138c2fb4cfade8c14ef9bfb6cb42336664b50470fef64fd213f88")),
    (BF16, "lm/loop/config.json", 105, None),
    (BF16, "lm/loop/weights.safetensors", 8_397_032, Some("c89242cc2f040dc5c845f7c200cc2eb699a5158362968727b1d09ee0beb42c75")),
    (BF16, "lm/tokenizer.json", 26_084_173, Some("180dc437638af067d84fa6fc44cc14a0073785b6451684dd2a0c25115b4814e9")),
    (BF16, "lm/tokenizer_config.json", 1167, None),
];

/// Languages the DiT was trained with (its language line): the app's lyric
/// language is only a fallback for when the plan names none.
pub const LYRIC_LANGUAGES: &[&str] = &[
    "en", "es", "pt", "ja", "fr", "ru", "ko", "de", "it", "tr", "id", "pl", "th", "hi", "sv", "vi", "ar", "he", "nl", "zh", "nb", "uk", "el", "tl", "fi", "hu", "cs", "hr", "da", "ca", "ro", "ms", "fa", "sr",
    "pa", "bn", "af", "ta", "az", "sk", "sw", "zu", "lv", "te", "bg", "lt", "kk", "is", "ur", "la",
];

/// The language code to send for a lyric language chosen in the app: one of
/// [`LYRIC_LANGUAGES`], or `unknown` (the worker then falls back on English
/// unless the plan names a language). Cantonese is written in Chinese
/// characters and has no line of its own; Norwegian is Bokmål there.
pub fn model_language(code: &str) -> &'static str {
    let code = match code {
        "yue" => "zh",
        "no" => "nb",
        other => other,
    };
    LYRIC_LANGUAGES.iter().copied().find(|c| *c == code).unwrap_or("unknown")
}

/// Time signatures the model writes in its plan: beats per bar (2 = 2/4,
/// 3 = 3/4, 4 = 4/4, 6 = 6/8).
pub const TIME_SIGNATURES: &[&str] = &["2", "3", "4", "6"];

/// Lengths that can be asked for, in seconds; 0 lets the model choose (at
/// least [`AUTO_MIN_SECS`]).
pub const DURATION_RANGE: (f64, f64) = (1.0, 600.0);
pub const AUTO_MIN_SECS: f64 = 30.0;

/// What is missing before songs can be written.
#[derive(Clone, Debug, PartialEq)]
pub enum Missing {
    /// No Python with the runtime was found; these places were looked in.
    Runtime { looked: Vec<PathBuf> },
    /// The model folder is missing, or files in it are missing or the wrong
    /// size (an unfinished download).
    Model { dir: PathBuf, files: Vec<String> },
    /// No NVIDIA graphics driver with CUDA on this computer.
    Gpu,
}

/// The model folder, and which language-model precisions in it are whole.
#[derive(Clone, Debug, PartialEq)]
pub struct Models {
    pub dir: PathBuf,
    /// Precisions whose folder has every file at its published size.
    pub complete: Vec<Precision>,
    /// Precisions whose weights file is there at all (what the worker sees).
    pub present: Vec<Precision>,
}

/// Where the parts were found. Looked up from files alone: nothing is
/// started or loaded to find out.
#[derive(Clone, Debug)]
pub struct Setup {
    pub python: std::result::Result<PathBuf, Missing>,
    pub models: std::result::Result<Models, Missing>,
    /// The NVIDIA driver's CUDA library is installed.
    pub cuda: bool,
}

impl Setup {
    /// Look for the runtime, the model and the graphics driver.
    ///
    /// Python: `AMS_FLASH_PYTHON`; else a runtime folder `acestep-runtime`
    /// next to the program; else one in the per-user data folder (the
    /// folder kept its first name so that existing installs keep working).
    /// Model: `AMS_FLASH_MODELS`; else `ace-music-v1-flash` in the model
    /// store. Driver: `nvcuda.dll` in the Windows system folder.
    pub fn detect() -> Setup {
        if ams_core::channel::is_stable() {
            return Setup { python:Err(Missing::Runtime{looked:vec![]}),
                models:Err(Missing::Model{dir:PathBuf::new(),files:vec![]}),cuda:false };
        }
        Setup { python: find_python(), models: find_models(), cuda: cuda_driver_present() }
    }

    /// Only editions with the staged CPU worker may start without CUDA.
    pub fn can_compute(&self) -> bool {
        self.cuda || ams_core::channel::offline_trial() || ams_core::channel::is_dev()
    }

    pub fn ready(&self) -> bool {
        self.python.is_ok() && self.models.is_ok() && self.can_compute()
    }

    pub fn missing(&self) -> Vec<Missing> {
        let mut out: Vec<Missing> = [self.python.as_ref().err(), self.models.as_ref().err()].into_iter().flatten().cloned().collect();
        if !self.can_compute() {
            out.push(Missing::Gpu);
        }
        out
    }

    /// The model folder, when it is usable.
    pub fn model_dir(&self) -> Option<&Path> {
        self.models.as_ref().ok().map(|m| m.dir.as_path())
    }
}

fn data_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    }
}

/// The Python interpreter inside a runtime folder: a virtual environment
/// or an embedded Python.
fn python_in(dir: &Path) -> [PathBuf; 2] {
    if cfg!(windows) {
        [dir.join("Scripts").join("python.exe"), dir.join("python.exe")]
    } else {
        [dir.join("bin").join("python3"), dir.join("python3")]
    }
}

/// Name of the runtime folder. It was made for the first song-writing model
/// and kept its name, so that installed runtimes keep working.
pub const RUNTIME_FOLDER: &str = "acestep-runtime";

fn find_python() -> std::result::Result<PathBuf, Missing> {
    let mut looked = Vec::new();
    if ams_core::channel::offline_trial() {
        if let Some(dir) = ams_core::integrity::program_dir() {
            let python = dir.join(RUNTIME_FOLDER).join("python.exe");
            if python.is_file() { return Ok(python); }
            looked.push(python);
        }
        return Err(Missing::Runtime { looked });
    }
    if let Some(path) = ams_core::channel::dev_override("AMS_FLASH_PYTHON").map(PathBuf::from) {
        if path.is_file() {
            return Ok(path);
        }
        looked.push(path);
    }
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(RUNTIME_FOLDER))) {
        dirs.push(dir);
    }
    if let Some(base) = data_dir() {
        dirs.push(base.join("Sonatina").join(RUNTIME_FOLDER));
    }
    for dir in dirs {
        for candidate in python_in(&dir) {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        looked.push(dir);
    }
    Err(Missing::Runtime { looked })
}

/// The model folder: `AMS_FLASH_MODELS`, else in the model store.
pub fn model_folder() -> PathBuf {
    match ams_core::channel::dev_override("AMS_FLASH_MODELS") {
        Some(dir) => PathBuf::from(dir),
        None => crate::ModelStore::default_location().map(|store| store.root.join(MODEL_FOLDER)).unwrap_or_else(|_| PathBuf::from(MODEL_FOLDER)),
    }
}

fn find_models() -> std::result::Result<Models, Missing> {
    check_models(&model_folder())
}

/// Look at the files of the model in `dir` (sizes only, nothing is read):
/// usable when the DiT, the decoder and at least one language-model
/// precision are whole. Which precision this computer's tier prefers is
/// only known once the worker has looked at the GPU; a missing folder of
/// another precision is not a problem ([`choose_precision`]).
pub fn check_models(dir: &Path) -> std::result::Result<Models, Missing> {
    check_manifest(dir, MODEL_FILES)
}

fn check_manifest(dir: &Path, manifest: &[(Part, &str, u64, Option<&str>)]) -> std::result::Result<Models, Missing> {
    let bad = |part: Part| -> Vec<String> {
        manifest.iter().filter(|f| f.0 == part).filter(|(_, name, size, _)| std::fs::metadata(dir.join(name)).map_or(true, |m| m.len() != *size)).map(|f| f.1.to_string()).collect()
    };
    let mut missing: Vec<String> = [Part::Dit, Part::Decoder].into_iter().flat_map(bad).collect();
    let lm: Vec<(Precision, Vec<String>)> = Precision::ALL.into_iter().map(|p| (p, bad(Part::Lm(p)))).collect();
    let complete: Vec<Precision> = lm.iter().filter(|(_, files)| files.is_empty()).map(|(p, _)| *p).collect();
    let present: Vec<Precision> = Precision::ALL.into_iter().filter(|p| dir.join(p.folder()).join("model.safetensors").is_file()).collect();
    if complete.is_empty() {
        // Count what the closest precision lacks (INT4 first on a tie: the
        // smallest download and the one most cards use).
        if let Some((_, files)) = lm.into_iter().min_by_key(|(p, files)| (files.len(), *p != Precision::Int4)) {
            missing.extend(files);
        }
    }
    if missing.is_empty() {
        Ok(Models { dir: dir.to_path_buf(), complete, present })
    } else {
        Err(Missing::Model { dir: dir.to_path_buf(), files: missing })
    }
}

/// Whether the NVIDIA driver's CUDA library is installed (a file check; no
/// driver is loaded). Not Windows: assumed, the worker finds out.
pub fn cuda_driver_present() -> bool {
    if let Some(forced) = ams_core::channel::dev_override("AMS_FLASH_CUDA") {
        return forced != "0";
    }
    if !cfg!(windows) {
        return true;
    }
    let system = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    system.join("System32").join("nvcuda.dll").is_file()
}

/// Check the model files of `precisions` (and the DiT and decoder) against
/// the publisher's SHA-256 checksums (reads several GB). `progress` gets
/// bytes read so far and in all. Returns the files that do not match.
pub fn verify_model_files(dir: &Path, precisions: &[Precision], mut progress: impl FnMut(u64, u64)) -> Result<Vec<String>> {
    let wanted = |part: &Part| match part {
        Part::Lm(p) => precisions.contains(p),
        _ => true,
    };
    let files: Vec<_> = MODEL_FILES.iter().filter(|f| wanted(&f.0) && f.3.is_some()).collect();
    let total: u64 = files.iter().map(|f| f.2).sum();
    let mut done = 0u64;
    let mut bad = Vec::new();
    let mut buffer = vec![0u8; 4 << 20];
    for (_, name, size, sha) in files {
        let Some(sha) = sha else { continue };
        let mut file = match std::fs::File::open(dir.join(name)) {
            Ok(f) => f,
            Err(_) => {
                bad.push(name.to_string());
                done += size;
                continue;
            }
        };
        let mut hasher = Sha256::new();
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            done += n as u64;
            progress(done, total);
        }
        let digest: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if digest != *sha {
            bad.push(name.to_string());
        }
    }
    Ok(bad)
}

/// One song to write.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SongRequest {
    /// Style, instruments, mood, voice: what the song should sound like.
    pub caption: String,
    /// Lyrics, with section tags such as `[verse]` and `[chorus]` if wanted.
    /// Empty gives a song without vocals.
    pub lyrics: String,
    pub instrumental: bool,
    /// A lyric language code, `unknown` when not known: used only when the
    /// model's plan names no language ([`model_language`]).
    pub language: String,
    /// Length in seconds within [`DURATION_RANGE`]; 0 lets the model choose.
    pub duration: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bpm: Option<u32>,
    /// For example `C major` or `F# minor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// One of [`TIME_SIGNATURES`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_signature: Option<String>,
    /// The same request with the same seed gives the same song.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    /// Write an ABC score before the music: slower, and the first sound
    /// comes later; the score is kept with the song.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub abc: bool,
    /// Optional local transcription. Supplied instead of sampling a score.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_abc: Option<String>,
    /// `int4`, `fp8` or `bf16`; unset, the worker chooses for this GPU.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<String>,
    /// How many times the language model's core layers run, 1-3 (2 as
    /// released).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_depth: Option<u8>,
    /// `staged`, `live` or `whole`; unset, the worker chooses for this GPU.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render: Option<String>,
    /// Publish the sound while it is written (`<out>.pcm` and `pcm` events).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stream: bool,
    /// Keep what a later retake of the song needs beside it ([`take_file`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
}

/// The hardware tier the worker chose for this computer (from its hello;
/// absent from workers that do not tell).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tier {
    /// `12gb`, `8gb`, `6gb`, `cpu`, ...
    pub name: String,
    /// The language model's precision or engine.
    pub lm: String,
    /// The DiT's precision.
    pub dit: String,
    /// The default render mode.
    pub render: String,
    /// Total GPU memory seen.
    pub vram_gb: Option<f64>,
    /// One line on why.
    pub reason: String,
    /// Whether songs can be written on this tier (false on the processor
    /// and on cards too small for any tier); absent: not said.
    pub can_write: Option<bool>,
}

/// What the worker says about itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerInfo {
    pub name: String,
    pub version: String,
    pub torch: String,
    /// `cuda` or `cpu`.
    pub device: String,
    pub gpu: Option<String>,
    pub vram_gb: Option<f64>,
    /// Language-model precisions it found weights for.
    pub precisions: Vec<String>,
    pub capabilities: Vec<String>,
    pub tier: Option<Tier>,
}

impl WorkerInfo {
    /// Songs can only be written on an NVIDIA GPU (CUDA).
    pub fn has_gpu(&self) -> bool {
        matches!(self.device.as_str(), "cuda" | "vulkan")
    }

    /// Whether this worker can write songs here: as its tier says when it
    /// says; else on an NVIDIA GPU, or wherever a worker that tells its tier
    /// runs (it refuses the song itself where it cannot).
    pub fn can_write(&self) -> bool {
        match self.tier.as_ref().and_then(|t| t.can_write) {
            Some(can) => can,
            None => self.has_gpu() || self.tier.is_some(),
        }
    }

    /// It found an NVIDIA GPU, but one too small for any tier (not the
    /// processor tier chosen on purpose with `AMS_FLASH_TIER=cpu`).
    pub fn gpu_too_small(&self) -> bool {
        self.has_gpu() && !self.can_write() && self.tier.as_ref().map_or(true, |t| t.name != "cpu")
    }

    /// Read leniently: fields of an unexpected type are left out rather
    /// than refusing the worker (a newer worker may say more).
    fn from_value(v: &Value) -> WorkerInfo {
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let strings = |key: &str| v.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
        let tier = v.get("tier").filter(|t| t.is_object()).map(|t| Tier {
            name: text(t, "name"),
            lm: text(t, "lm"),
            dit: text(t, "dit"),
            render: text(t, "render"),
            vram_gb: number(t, "vram_gb"),
            reason: text(t, "reason"),
            can_write: t.get("can_write").and_then(Value::as_bool),
        });
        WorkerInfo {
            name: text(v, "name"),
            version: text(v, "version"),
            torch: text(v, "torch"),
            device: text(v, "device"),
            gpu: v.get("gpu").and_then(Value::as_str).map(str::to_string),
            vram_gb: number(v, "vram_gb"),
            precisions: strings("precisions"),
            capabilities: strings("capabilities"),
            tier,
        }
    }
}

/// The language-model precision to ask for, if the worker's own choice
/// would need a folder that is not whole. The worker chooses by the tier
/// reported in `tier.lm`. Without a tier, prefer INT4 on cards up to 10.5 GiB when its weights are there, else
/// BF16, INT4, FP8, the first whose weights are there. `None` means: let the
/// worker choose (also when no whole folder could do better).
pub fn choose_precision(info: &WorkerInfo, models: &Models) -> Option<Precision> {
    let vram = info.tier.as_ref().and_then(|t| t.vram_gb).or(info.vram_gb).unwrap_or(0.0);
    let small = vram <= 10.5;
    let predicted = info.tier.as_ref().and_then(|t| Precision::parse(&t.lm)).or_else(|| {
        if small && models.present.contains(&Precision::Int4) {
            Some(Precision::Int4)
        } else {
            [Precision::Bf16, Precision::Int4, Precision::Fp8].into_iter().find(|p| models.present.contains(p))
        }
    });
    if predicted.map_or(false, |p| models.complete.contains(&p)) {
        return None;
    }
    let order: [Precision; 3] = if small { [Precision::Int4, Precision::Bf16, Precision::Fp8] } else { [Precision::Bf16, Precision::Int4, Precision::Fp8] };
    order.into_iter().find(|p| models.complete.contains(p))
}

/// The plan the language model wrote before the music. Every field is the
/// model's own unless it was given in the request.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// As the model writes it, e.g. `A minor`, `E♭ major`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Beats per bar, e.g. `4`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
}

impl Plan {
    fn from_value(v: &Value) -> Plan {
        let text = |key: &str| match v.get(key) {
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        Plan { bpm: number(v, "bpm"), key: text("keyscale"), time_signature: text("timesignature"), duration: number(v, "duration"), language: text("language"), caption: text("caption") }
    }
}

/// A number that may have been written as text.
fn number(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

/// Seconds spent in each part of writing a song.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timing {
    pub load: f64,
    pub plan: f64,
    pub score: f64,
    pub music: f64,
    pub text: f64,
    pub diffusion: f64,
    pub decode: f64,
    pub total: f64,
    /// From the request to the first sound published.
    pub first_audio: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SongResult {
    /// A 32-bit float WAV at 48 kHz, stereo.
    pub file: PathBuf,
    pub seed: i64,
    pub secs: f64,
    pub timing: Timing,
    pub peak_vram_gb: f64,
    /// Peak GPU memory per stage: (allocated, reserved) GiB.
    pub peaks_gib: BTreeMap<String, (f64, f64)>,
    /// The lyric language the DiT was told.
    pub language: String,
    pub plan: Plan,
    /// The ABC score, when one was written.
    pub score: Option<String>,
    /// `stop` (the model ended the song), `limit` (the length asked for) or
    /// `context` (the model ran out of room).
    pub ended: String,
    pub precision: String,
    pub render: String,
    pub windows: u32,
    pub loop_depth: u32,
    pub lm_tokens_per_second: f64,
    /// The file was scaled by this much so as not to clip (0 or less).
    pub gain_db: f64,
    /// What a later retake needs, when the request asked to keep it and it
    /// could be saved ([`take_file`]).
    pub take: Option<PathBuf>,
    /// A retake: the point it starts at, in seconds (rounded down to 80 ms).
    pub retake_at: Option<f64>,
}

impl SongResult {
    fn from_value(v: &Value) -> std::result::Result<SongResult, String> {
        let file = v.get("file").and_then(Value::as_str).ok_or("no file")?;
        let seed = v.get("seed").and_then(Value::as_i64).ok_or("no seed")?;
        let secs = number(v, "secs").ok_or("no length")?;
        let text = |key: &str| v.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
        let timing = v.get("timing").cloned().and_then(|t| serde_json::from_value::<Timing>(t).ok()).unwrap_or_default();
        let peaks_gib = v
            .get("peaks_gib")
            .and_then(Value::as_object)
            .map(|o| {
                o.iter()
                    .filter_map(|(k, p)| {
                        let a = p.as_array()?;
                        Some((k.clone(), (a.first()?.as_f64()?, a.get(1).and_then(Value::as_f64).unwrap_or(0.0))))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(SongResult {
            file: PathBuf::from(file),
            seed,
            secs,
            timing,
            peak_vram_gb: number(v, "peak_vram_gb").unwrap_or(0.0),
            peaks_gib,
            language: text("language"),
            plan: v.get("plan").map(Plan::from_value).unwrap_or_default(),
            score: v.get("score").and_then(Value::as_str).map(str::to_string),
            ended: text("ended"),
            precision: text("precision"),
            render: text("render"),
            windows: number(v, "windows").unwrap_or(0.0) as u32,
            loop_depth: number(v, "loop_depth").unwrap_or(0.0) as u32,
            lm_tokens_per_second: number(v, "lm_tokens_per_second").unwrap_or(0.0),
            gain_db: number(v, "gain_db").unwrap_or(0.0),
            take: v.get("take").and_then(Value::as_str).map(PathBuf::from),
            retake_at: v.get("retake").and_then(|r| number(r, "at")),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// Python or PyTorch is missing or broken, or there is no CUDA GPU.
    Runtime,
    /// A model file is missing, damaged or unreadable.
    Model,
    /// The GPU ran out of memory (or would have: the worker checks first).
    OutOfMemory,
    /// The disk the song is written to is full.
    DiskFull,
    Other,
}

impl FailKind {
    fn parse(kind: Option<&str>, message: &str) -> FailKind {
        let lower = message.to_ascii_lowercase();
        // ENOSPC, or Windows' ERROR_DISK_FULL / ERROR_HANDLE_DISK_FULL.
        if lower.contains("no space left") || lower.contains("errno 28") || lower.contains("not enough space on the disk") || lower.contains("winerror 112") || lower.contains("disk full") {
            return FailKind::DiskFull;
        }
        match kind {
            Some("runtime" | "hardware" | "gpu") => FailKind::Runtime,
            Some("disk") => FailKind::DiskFull,
            Some("model") => FailKind::Model,
            Some("oom") => FailKind::OutOfMemory,
            _ if lower.contains("no cuda gpu") => FailKind::Runtime,
            _ => FailKind::Other,
        }
    }
}

/// What the language model or the audio side is loading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Load {
    /// The language model (the first part of every song).
    Lm,
    /// The DiT.
    Dit,
    /// The audio decoder.
    Decoder,
    /// Everything this song needs is in memory.
    Done,
}

/// Where a song being written has got to. `step` of `of` is real progress.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    Loading(Load),
    /// The language model writes the plan (tempo, key, metre, length,
    /// language, description); a rejected plan is written again.
    Plan { attempt: u32, tokens: u32 },
    /// The optional ABC score, `tokens` of at most `of`.
    Score { tokens: u32, of: u32 },
    /// The music as tokens: `step` of `of` (the length asked for, or the
    /// longest allowed), `seconds` of music so far.
    Music { step: u32, of: u32, seconds: f64 },
    /// The text encoders read the plan and the lyrics.
    Text { step: u32, of: u32 },
    /// The DiT renders the music, window by window.
    Diffusion { step: u32, of: u32, window: u32, windows: u32 },
    /// The decoder turns a window into sound, piece by piece.
    Decode { step: u32, of: u32, window: u32, windows: u32 },
}

/// Sound published while the song is written: the stream file now holds
/// `samples` stereo frames at 48 kHz, raw 32-bit float, interleaved.
#[derive(Clone, Debug, PartialEq)]
pub struct Pcm {
    pub file: PathBuf,
    pub samples: u64,
    /// A gain the worker asks to apply to what it published (newer workers
    /// may send one so that the stream does not clip).
    pub gain_db: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The worker started and answered.
    Ready(WorkerInfo),
    Stage(Stage),
    /// The plan is written.
    Plan(Plan),
    /// The ABC score is written.
    Score(String),
    /// More of the song can be heard.
    Pcm(Pcm),
    /// The language model is in memory (after [`Composer::load`]).
    Loaded,
    /// Every model was given back (after [`Composer::unload`]).
    Unloaded,
    Done(SongResult),
    Cancelled,
    Failed { kind: FailKind, message: String },
    /// The worker ended by itself after its idle time: a normal end.
    Idle,
    /// The worker process ended unexpectedly (a crash, or it was killed);
    /// `log` is the end of what it wrote.
    Exited { log: String },
}

/// A running worker.
pub struct Composer {
    worker: Worker,
    info: Option<WorkerInfo>,
    next_id: u64,
    busy: Option<u64>,
    exited: bool,
    /// It said it is ending by itself.
    leaving: bool,
}

impl Composer {
    /// Start the worker found by `setup`. Its program and log go in
    /// `work_dir`. It ends by itself after `idle` without a request (`None`:
    /// never). `AMS_FLASH_WORKER` runs that script instead of the built-in
    /// one (for development and tests).
    pub fn start(setup: &Setup, work_dir: &Path, idle: Option<Duration>, notify: impl Fn() + Send + 'static) -> Result<Composer> {
        if ams_core::channel::is_stable() { return Err(Error::Invalid("Flash is unavailable in this edition".into())); }
        let python = setup.python.as_ref().map_err(|_| Error::Invalid("no Python runtime for song writing was found".into()))?;
        let models = setup.models.as_ref().map_err(|_| Error::Invalid("the song-writing model is not installed".into()))?;
        let script = match ams_core::channel::dev_override("AMS_FLASH_WORKER") {
            Some(path) => PathBuf::from(path),
            None => write_script(work_dir)?,
        };
        Self::start_with(python, &script, &models.dir, &work_dir.join("flash.log"), idle, notify)
    }

    /// Start `script` with `python`, isolated from the user's Python setup.
    /// In dev builds the environment passes through unchanged (`AMS_FLASH_TIER`,
    /// `AMS_FLASH_VRAM_GB` and the like reach the worker).
    pub fn start_with(python: &Path, script: &Path, models: &Path, log: &Path, idle: Option<Duration>, notify: impl Fn() + Send + 'static) -> Result<Composer> {
        if ams_core::channel::is_stable() { return Err(Error::Invalid("Flash is unavailable in this edition".into())); }
        let mut args = vec![script.as_os_str(), "--models".as_ref(), models.as_os_str()];
        // Select plugins relative to the executable, never the working directory.
        let mut pins = Vec::new();
        let vk_root = ams_core::integrity::program_dir().and_then(|dir| {
            if ams_core::channel::offline_trial() {
                for part in ["workers/vulkan_linear.py", "tools/qwen3-asr/runtime/ggml-base.dll",
                             "tools/qwen3-asr/runtime/ggml-vulkan.dll"] {
                    pins.push(ams_core::integrity::verify_component(&dir.join(part)).ok().flatten()?);
                }
                Some(dir)
            } else if ams_core::channel::is_dev() {
                dir.ancestors().take(4).find(|p| p.join("Cargo.toml").is_file()
                    && p.join("workers/acemusic/vulkan_linear.py").is_file()).map(Path::to_owned)
            } else { None }
        });
        if let Some(root) = &vk_root {
            args.extend(["--vulkan-root".as_ref(), root.as_os_str()]);
            if ams_core::channel::is_dev() { args.push("--dev-vulkan".as_ref()); }
        }
        let _runtime = if ams_core::channel::offline_trial() {
            Some(ams_core::integrity::verify_component(python).ok().flatten()
                .ok_or_else(|| Error::Invalid("missing or damaged bundled runtime".into()))?)
        } else { None };
        let mut worker = Worker::spawn(python, ["-I".as_ref(), "-B".as_ref()].into_iter().chain(args), log, notify)?;
        let mut hello = json!({ "op": "hello", "protocol": PROTOCOL });
        if let Some(idle) = idle {
            hello["idle_exit"] = json!(idle.as_secs_f64());
        }
        worker.send(&hello)?;
        Ok(Composer { worker, info: None, next_id: 1, busy: None, exited: false, leaving: false })
    }

    /// What the worker said about itself, once it has.
    pub fn info(&self) -> Option<&WorkerInfo> {
        self.info.as_ref()
    }

    pub fn busy(&self) -> bool {
        self.busy.is_some()
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    pub fn log_path(&self) -> &Path {
        self.worker.log_path()
    }

    /// The worker's process id (for checks that it has gone).
    pub fn pid(&self) -> u32 {
        self.worker.pid()
    }

    /// Load the language model now rather than with the first song.
    pub fn load(&mut self) -> Result<()> {
        let id = self.begin()?;
        self.worker.send(&json!({ "op": "load", "id": id }))
    }

    /// Give back every model the worker holds (the process stays).
    pub fn unload(&mut self) -> Result<()> {
        let id = self.begin()?;
        self.worker.send(&json!({ "op": "unload", "id": id }))
    }

    /// Start writing a song into `out` (a WAV file). Progress, sound and the
    /// result arrive through [`Composer::poll`].
    pub fn generate(&mut self, request: &SongRequest, out: &Path) -> Result<()> {
        if request.caption.trim().is_empty() {
            return Err(Error::Invalid("the description is empty".into()));
        }
        if request.duration < 0.0 || request.duration > DURATION_RANGE.1 || !request.duration.is_finite() {
            return Err(Error::Invalid(format!("the length must be 0 (automatic) or {}-{} seconds", DURATION_RANGE.0, DURATION_RANGE.1)));
        }
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let id = self.begin()?;
        let sent = self.worker.send(&json!({ "op": "generate", "id": id, "spec": request, "out": out }));
        if sent.is_err() {
            self.busy = None;
        }
        sent
    }

    /// Write the song at `from` again from `at` seconds on: what comes
    /// before is kept, the rest is written anew with `request`'s seed (none:
    /// a random one). `request` is the song's own; its plan, score, lyrics
    /// and length are those of the song. The song must
    /// have been written with [`SongRequest::keep`]. Arrives like a song.
    pub fn retake(&mut self, request: &SongRequest, from: &Path, at: f64, out: &Path) -> Result<()> {
        if request.caption.trim().is_empty() {
            return Err(Error::Invalid("the description is empty".into()));
        }
        if !at.is_finite() || at <= 0.0 {
            return Err(Error::Invalid("the retake point must be inside the song".into()));
        }
        if !take_file(from).is_file() {
            return Err(Error::Invalid("this song cannot be retaken (it was written without its retake data)".into()));
        }
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let id = self.begin()?;
        let take = json!({ "from": from, "state": take_file(from), "at": at });
        let sent = self.worker.send(&json!({ "op": "retake", "id": id, "spec": request, "out": out, "take": take }));
        if sent.is_err() {
            self.busy = None;
        }
        sent
    }

    fn begin(&mut self) -> Result<u64> {
        if self.exited || self.leaving {
            return Err(Error::Invalid("the song-writing worker has stopped".into()));
        }
        if self.info.is_none() {
            return Err(Error::Invalid("the song-writing worker is still starting".into()));
        }
        if self.busy.is_some() {
            return Err(Error::Invalid("the song-writing worker is busy".into()));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.busy = Some(id);
        Ok(id)
    }

    /// Ask the song being written to stop. It stops at the next step.
    pub fn cancel(&mut self) {
        if let Some(id) = self.busy {
            let _ = self.worker.send(&json!({ "op": "cancel", "id": id }));
        }
    }

    /// End the process now, whatever it is doing (a cancel that was not
    /// answered). Its memory, GPU memory included, goes back at once.
    pub fn kill(&mut self) {
        self.worker.stop(Duration::from_millis(300));
        self.busy = None;
        self.exited = true;
    }

    /// Everything that has arrived since the last call.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(incoming) = self.worker.try_recv() {
            if let Some(event) = self.handle(incoming) {
                events.push(event);
            }
        }
        events
    }

    /// Wait up to `timeout` for the next event.
    pub fn wait(&mut self, timeout: Duration) -> Option<Event> {
        let until = std::time::Instant::now() + timeout;
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            let incoming = self.worker.recv_timeout(left)?;
            if let Some(event) = self.handle(incoming) {
                return Some(event);
            }
            if left.is_zero() {
                return None;
            }
        }
    }

    fn handle(&mut self, incoming: Incoming) -> Option<Event> {
        let message = match incoming {
            Incoming::Closed => {
                self.exited = true;
                self.busy = None;
                // Give the log a moment to be complete.
                let _ = self.worker.exit_status();
                if self.leaving {
                    return Some(Event::Idle);
                }
                return Some(Event::Exited { log: self.worker.log_tail(12) });
            }
            Incoming::Message(message) => message,
        };
        if message.get("bye").is_some() {
            self.leaving = true;
            return None; // Idle comes when the output closes.
        }
        parse_message(&message, &mut self.info, &mut self.busy)
    }
}

impl Drop for Composer {
    fn drop(&mut self) {
        if self.busy.is_some() {
            self.cancel();
        }
    }
}

fn count(v: &Value, key: &str) -> u32 {
    number(v, key).unwrap_or(0.0).max(0.0) as u32
}

fn failure(message: &Value) -> Event {
    let text = message.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string();
    Event::Failed { kind: FailKind::parse(message.get("kind").and_then(Value::as_str), &text), message: text }
}

/// Turn one message from the worker into an event.
fn parse_message(message: &Value, info: &mut Option<WorkerInfo>, busy: &mut Option<u64>) -> Option<Event> {
    // The answer to hello carries no id.
    if let Some(ok) = message.get("ok").and_then(Value::as_bool) {
        if !ok {
            return Some(failure(message));
        }
        if message.get("protocol").and_then(Value::as_u64) != Some(PROTOCOL) {
            return Some(Event::Failed { kind: FailKind::Runtime, message: format!("the worker speaks protocol {:?}, not {PROTOCOL}", message.get("protocol")) });
        }
        let parsed = WorkerInfo::from_value(message);
        *info = Some(parsed.clone());
        return Some(Event::Ready(parsed));
    }
    let id = message.get("id").and_then(Value::as_u64);
    if id.is_some() && id != *busy {
        return None; // about a request that is already over
    }
    let flag = |key: &str| message.get(key).and_then(Value::as_bool) == Some(true);
    // The result first: it also carries `plan` and `score`.
    if flag("done") {
        *busy = None;
        return Some(match SongResult::from_value(message) {
            Ok(result) => Event::Done(result),
            Err(e) => Event::Failed { kind: FailKind::Other, message: format!("unexpected answer from the worker: {e}") },
        });
    }
    if flag("cancelled") {
        *busy = None;
        return Some(Event::Cancelled);
    }
    if message.get("error").is_some() {
        if id.is_some() {
            *busy = None;
        }
        return Some(failure(message));
    }
    if flag("loaded") {
        *busy = None;
        return Some(Event::Loaded);
    }
    if flag("unloaded") {
        *busy = None;
        return Some(Event::Unloaded);
    }
    if let Some(stage) = message.get("stage").and_then(Value::as_str) {
        let (step, of) = (count(message, "step"), count(message, "of"));
        let (window, windows) = (count(message, "window"), count(message, "windows"));
        return match stage {
            "load" => Some(Event::Stage(Stage::Loading(match message.get("what").and_then(Value::as_str) {
                Some("dit") => Load::Dit,
                Some("decoder") => Load::Decoder,
                Some("done") => Load::Done,
                _ => Load::Lm,
            }))),
            "plan" => Some(Event::Stage(Stage::Plan { attempt: count(message, "attempt"), tokens: count(message, "tokens") })),
            "score" => Some(Event::Stage(Stage::Score { tokens: count(message, "tokens"), of })),
            "music" => Some(Event::Stage(Stage::Music { step, of, seconds: number(message, "seconds").unwrap_or(0.0) })),
            "text" => Some(Event::Stage(Stage::Text { step, of })),
            "diffusion" => Some(Event::Stage(Stage::Diffusion { step, of, window, windows })),
            "decode" => Some(Event::Stage(Stage::Decode { step, of, window, windows })),
            _ => None,
        };
    }
    if let Some(plan) = message.get("plan").filter(|p| p.is_object()) {
        return Some(Event::Plan(Plan::from_value(plan)));
    }
    if let Some(score) = message.get("score").and_then(Value::as_str) {
        return Some(Event::Score(score.to_string()));
    }
    if let Some(pcm) = message.get("pcm") {
        let file = pcm.get("file").and_then(Value::as_str)?;
        let samples = pcm.get("samples").and_then(Value::as_u64)?;
        return Some(Event::Pcm(Pcm { file: PathBuf::from(file), samples, gain_db: number(pcm, "gain_db") }));
    }
    None // a line of text from a library, or something newer than this
}

/// Write the built-in worker program into `dir` (unless it is already
/// there, unchanged) and return its path.
pub fn write_script(dir: &Path) -> Result<PathBuf> {
        if ams_core::channel::is_stable() { return Err(Error::Invalid("Flash is unavailable in this edition".into())); }
    std::fs::create_dir_all(dir)?;
    let path = dir.join(WORKER_FILE);
    if std::fs::read(&path).map_or(false, |b| b == WORKER_SCRIPT.as_bytes()) {
        return Ok(path);
    }
    let part = dir.join(format!("{WORKER_FILE}.{}.part", std::process::id()));
    std::fs::write(&part, WORKER_SCRIPT)?;
    if std::fs::rename(&part, &path).is_err() {
        // Another copy of the app may have written it at the same moment.
        let _ = std::fs::remove_file(&part);
        if !std::fs::read(&path).map_or(false, |b| b == WORKER_SCRIPT.as_bytes()) {
            return Err(Error::Invalid(format!("cannot write {}", path.display())));
        }
    }
    Ok(path)
}

/// Files a song being written to `out` may leave if its worker died: the
/// unfinished WAV and the stream. (A worker that stops normally removes
/// them itself.)
pub fn leftovers(out: &Path) -> [PathBuf; 2] {
    let with = |suffix: &str| {
        let mut name = out.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    [with(".part"), with(".pcm")]
}

/// Where what a retake of the song at `song` needs is kept: beside it, with
/// the extension `.take` (written through `.take.part`).
pub fn take_file(song: &Path) -> PathBuf {
    song.with_extension("take")
}

/// The stream file of a song written to `out`.
pub fn stream_file(out: &Path) -> PathBuf {
    leftovers(out)[1].clone()
}

/// Bytes of disk a song of `secs` needs while it is written: the 32-bit
/// float WAV, its `.part` while it is written, and the stream file. An
/// automatic length counts as the longest one. The margin also covers the
/// song's take (12.8 kB a second, 7.7 MB for the longest song).
pub fn disk_needed(secs: f64, stream: bool) -> u64 {
    let secs = if secs > 0.0 { secs } else { DURATION_RANGE.1 };
    let wav = (secs * 48_000.0 * 8.0) as u64;
    wav * if stream { 2 } else { 1 } + (16 << 20)
}

/// Free bytes on the disk that holds `dir` (or its nearest existing parent),
/// where the system says.
pub fn free_space(dir: &Path) -> Option<u64> {
    let mut at = Some(dir);
    while let Some(d) = at {
        if d.exists() {
            return free_bytes(d);
        }
        at = d.parent();
    }
    None
}

#[cfg(windows)]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(dir: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated path and three valid out-pointers.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    (ok != 0).then_some(available)
}

#[cfg(not(windows))]
fn free_bytes(_dir: &Path) -> Option<u64> {
    None
}

/// A guess at the lyric language from the writing system: Hangul is
/// Korean, kana Japanese, other Han characters Chinese. Latin script could
/// be many languages, so it gives `None`.
pub fn guess_language(lyrics: &str) -> Option<&'static str> {
    let (mut hangul, mut kana, mut han, mut letters) = (0usize, 0usize, 0usize, 0usize);
    let mut in_tag = false;
    for c in lyrics.chars() {
        // Section tags such as [verse] are not lyrics.
        match c {
            '[' => in_tag = true,
            ']' => in_tag = false,
            _ => {}
        }
        if in_tag {
            continue;
        }
        match c as u32 {
            0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F => hangul += 1,
            0x3040..=0x30FF => kana += 1,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF => han += 1,
            _ if c.is_alphabetic() => letters += 1,
            _ => {}
        }
    }
    let cjk = hangul + kana + han;
    if cjk == 0 || cjk * 2 < letters {
        return None;
    }
    Some(if hangul * 2 >= cjk {
        "ko"
    } else if kana * 5 >= cjk {
        "ja"
    } else {
        "zh"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_become_events() {
        let mut info = None;
        let mut busy = None;
        let hello = json!({"ok": true, "name": "ace-music-flash", "version": "1-flash", "protocol": 1, "torch": "2.15.0", "device": "cuda", "gpu": "RTX", "vram_gb": 8.0, "precisions": ["bf16", "int4"]});
        assert!(matches!(parse_message(&hello, &mut info, &mut busy), Some(Event::Ready(i)) if i.has_gpu() && i.vram_gb == Some(8.0) && i.tier.is_none() && i.precisions.len() == 2));
        let refused = json!({"ok": false, "error": "PyTorch: No module named 'torch'", "kind": "runtime"});
        assert!(matches!(parse_message(&refused, &mut info, &mut busy), Some(Event::Failed { kind: FailKind::Runtime, .. })));

        busy = Some(3);
        let step = json!({"id": 3, "stage": "diffusion", "step": 2, "of": 32, "window": 1, "windows": 2});
        assert_eq!(parse_message(&step, &mut info, &mut busy), Some(Event::Stage(Stage::Diffusion { step: 2, of: 32, window: 1, windows: 2 })));
        assert_eq!(parse_message(&json!({"id": 3, "stage": "load", "what": "dit", "step": 1, "of": 3}), &mut info, &mut busy), Some(Event::Stage(Stage::Loading(Load::Dit))));
        assert_eq!(parse_message(&json!({"id": 3, "stage": "plan", "attempt": 1, "tokens": 40}), &mut info, &mut busy), Some(Event::Stage(Stage::Plan { attempt: 1, tokens: 40 })));
        assert_eq!(parse_message(&json!({"id": 3, "stage": "music", "step": 250, "of": 1500, "seconds": 10.0}), &mut info, &mut busy), Some(Event::Stage(Stage::Music { step: 250, of: 1500, seconds: 10.0 })));
        // About an older request: ignored.
        assert_eq!(parse_message(&json!({"id": 2, "stage": "text"}), &mut info, &mut busy), None);
        let plan = json!({"id": 3, "plan": {"bpm": 92, "keyscale": "A minor", "timesignature": "4", "duration": 45, "language": "zh", "caption": "pop"}, "attempts": 1});
        assert_eq!(
            parse_message(&plan, &mut info, &mut busy),
            Some(Event::Plan(Plan { bpm: Some(92.0), key: Some("A minor".into()), time_signature: Some("4".into()), duration: Some(45.0), language: Some("zh".into()), caption: Some("pop".into()) }))
        );
        assert_eq!(parse_message(&json!({"id": 3, "score": "X:1\nK:Am\n"}), &mut info, &mut busy), Some(Event::Score("X:1\nK:Am\n".into())));
        let pcm = json!({"id": 3, "pcm": {"file": "a.wav.pcm", "samples": 215040}});
        assert_eq!(parse_message(&pcm, &mut info, &mut busy), Some(Event::Pcm(Pcm { file: "a.wav.pcm".into(), samples: 215040, gain_db: None })));
        let done = json!({"id": 3, "done": true, "file": "a.wav", "seed": 42, "secs": 30.0, "timing": {"load": 1.0, "text": 0.5, "diffusion": 3.0, "decode": 2.0, "plan": 2.7, "music": 20.0, "total": 31.0, "first_audio": 28.5},
            "peak_vram_gb": 4.4, "peaks_gib": {"decode": [4.4, 5.6], "plan": [2.25, 2.31]}, "language": "en", "plan": {"bpm": 120, "keyscale": "D minor"}, "score": null,
            "ended": "limit", "precision": "int4", "render": "staged", "windows": 2, "gain_db": -0.53, "some_new_field": [1, 2]});
        match parse_message(&done, &mut info, &mut busy) {
            Some(Event::Done(r)) => {
                assert_eq!((r.seed, r.timing.diffusion, r.timing.first_audio, r.peaks_gib["decode"]), (42, 3.0, Some(28.5), (4.4, 5.6)));
                assert_eq!((r.plan.bpm, r.plan.key.as_deref(), r.score, r.precision.as_str(), r.windows, r.gain_db), (Some(120.0), Some("D minor"), None, "int4", 2, -0.53));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(busy, None);

        busy = Some(4);
        let oom = json!({"id": 4, "error": "OutOfMemoryError: the DiT needs about 3.3 GB of free GPU memory", "kind": "oom"});
        assert!(matches!(parse_message(&oom, &mut info, &mut busy), Some(Event::Failed { kind: FailKind::OutOfMemory, .. })));
        assert_eq!(busy, None);
        busy = Some(5);
        let full = json!({"id": 5, "error": "OSError: [Errno 28] No space left on device", "kind": "other"});
        assert!(matches!(parse_message(&full, &mut info, &mut busy), Some(Event::Failed { kind: FailKind::DiskFull, .. })));
        assert_eq!(parse_message(&json!({"text": "a warning"}), &mut info, &mut busy), None);
        busy = Some(6);
        assert_eq!(parse_message(&json!({"id": 6, "unloaded": true}), &mut info, &mut busy), Some(Event::Unloaded));
        assert_eq!(busy, None);
    }

    #[test]
    fn the_tier_is_read_when_there_and_odd_fields_do_not_matter() {
        let hello = json!({"ok": true, "protocol": 1, "device": "cuda", "vram_gb": "8.0", "precisions": "int4",
            "tier": {"name": "8gb", "lm": "int4", "dit": "bf16", "render": "staged", "vram_gb": 7.96, "reason": "8 GB card", "extra": {"x": 1}}});
        let Some(Event::Ready(info)) = parse_message(&hello, &mut None, &mut None) else { panic!() };
        let tier = info.tier.unwrap();
        assert_eq!((tier.name.as_str(), tier.lm.as_str(), tier.render.as_str(), tier.vram_gb), ("8gb", "int4", "staged", Some(7.96)));
        assert_eq!(info.vram_gb, Some(8.0));
        assert!(info.precisions.is_empty());
        // A tier that is not an object is as good as none.
        let Some(Event::Ready(info)) = parse_message(&json!({"ok": true, "protocol": 1, "device": "cpu", "tier": "cpu"}), &mut None, &mut None) else { panic!() };
        assert!(info.tier.is_none() && !info.has_gpu() && !info.can_write());
        // The worker tier says whether songs can be written; null fields are
        // as good as empty.
        let small = json!({"ok": true, "protocol": 1, "device": "cuda", "tier": {"name": "small", "lm": null, "dit": null, "render": null, "vram_gb": 3.0, "can_write": false, "cc": "7.5"}});
        let Some(Event::Ready(info)) = parse_message(&small, &mut None, &mut None) else { panic!() };
        assert!(!info.can_write() && info.gpu_too_small() && info.tier.as_ref().unwrap().lm.is_empty());
        let cpu = json!({"ok": true, "protocol": 1, "device": "cpu", "tier": {"name": "cpu", "can_write": false}});
        let Some(Event::Ready(info)) = parse_message(&cpu, &mut None, &mut None) else { panic!() };
        assert!(!info.can_write() && !info.gpu_too_small());
        let forced = json!({"ok": true, "protocol": 1, "device": "cuda", "tier": {"name": "cpu", "can_write": false}});
        let Some(Event::Ready(info)) = parse_message(&forced, &mut None, &mut None) else { panic!() };
        assert!(!info.can_write() && !info.gpu_too_small());
        let fp16 = json!({"ok": true, "protocol": 1, "device": "cuda", "tier": {"name": "8gb-fp16", "lm": "int4-fp16", "can_write": true}});
        let Some(Event::Ready(info)) = parse_message(&fp16, &mut None, &mut None) else { panic!() };
        assert!(info.can_write() && Precision::parse(&info.tier.unwrap().lm) == Some(Precision::Int4));
    }

    #[test]
    fn wrong_protocol_is_refused() {
        let hello = json!({"ok": true, "version": "x", "protocol": 2, "torch": "t", "device": "cuda"});
        assert!(matches!(parse_message(&hello, &mut None, &mut None), Some(Event::Failed { kind: FailKind::Runtime, .. })));
    }

    #[test]
    fn requests_leave_out_what_is_not_set() {
        let request = SongRequest { caption: "pop".into(), language: "en".into(), duration: 30.0, ..Default::default() };
        let v = serde_json::to_value(&request).unwrap();
        assert!(v.get("bpm").is_none() && v.get("seed").is_none() && v.get("abc").is_none() && v.get("stream").is_none() && v.get("precision").is_none());
        let request = SongRequest { bpm: Some(90), key: Some("A minor".into()), time_signature: Some("3".into()), seed: Some(7), abc: true, stream: true, precision: Some("int4".into()), render: Some("live".into()), loop_depth: Some(1), ..request };
        let v = serde_json::to_value(&request).unwrap();
        assert_eq!((v["bpm"].as_u64(), v["key"].as_str(), v["time_signature"].as_str(), v["seed"].as_i64()), (Some(90), Some("A minor"), Some("3"), Some(7)));
        assert_eq!((v["abc"].as_bool(), v["stream"].as_bool(), v["precision"].as_str(), v["render"].as_str(), v["loop_depth"].as_u64()), (Some(true), Some(true), Some("int4"), Some("live"), Some(1)));
        // A request saved with an older version reads back.
        let old: SongRequest = serde_json::from_str(r#"{"caption":"pop","lyrics":"","instrumental":true,"language":"unknown","duration":60.0,"seed":5}"#).unwrap();
        assert_eq!((old.duration, old.seed, old.abc, old.stream), (60.0, Some(5), false, false));
        assert!(!old.keep && serde_json::to_value(SongRequest { keep: true, ..old }).unwrap()["keep"].as_bool() == Some(true));
    }

    #[test]
    fn a_retake_answer_says_where_it_starts_and_where_its_take_is() {
        let done = json!({"id": 3, "done": true, "file": "b.wav", "seed": 9, "secs": 10.0, "take": "b.take", "retake": {"from": "a.wav", "at": 4.96, "frame": 124}});
        let (mut info, mut busy) = (None, Some(3));
        let Some(Event::Done(result)) = parse_message(&done, &mut info, &mut busy) else { panic!("not a song") };
        assert_eq!((result.take.as_deref(), result.retake_at), (Some(Path::new("b.take")), Some(4.96)));
        let plain = json!({"id": 4, "done": true, "file": "c.wav", "seed": 1, "secs": 2.0});
        let mut busy = Some(4);
        let Some(Event::Done(result)) = parse_message(&plain, &mut info, &mut busy) else { panic!("not a song") };
        assert_eq!((result.take, result.retake_at), (None, None));
        assert_eq!(take_file(Path::new("songs/夜航.wav")), Path::new("songs/夜航.take"));
    }

    #[test]
    fn languages_from_the_writing_system() {
        assert_eq!(guess_language("江上的灯\n慢慢漂远"), Some("zh"));
        assert_eq!(guess_language("夜の川に灯りがゆれる"), Some("ja"));
        assert_eq!(guess_language("강물 위에 등불이"), Some("ko"));
        assert_eq!(guess_language("Lanterns on the river"), None);
        assert_eq!(guess_language("[verse]\n江上灯火 lantern"), Some("zh"));
        assert_eq!(guess_language("[chorus]\n灯 lantern light"), None);
        assert_eq!(guess_language(""), None);
        assert_eq!((model_language("yue"), model_language("no"), model_language("de"), model_language("xx")), ("zh", "nb", "de", "unknown"));
    }

    #[test]
    fn the_worker_and_this_crate_agree() {
        let worker_languages = WORKER_SCRIPT.split("DIT_LANGUAGES = (").nth(1).unwrap().split(')').next().unwrap();
        let listed: Vec<&str> = worker_languages.split(',').map(|s| s.trim().trim_matches('"')).filter(|s| !s.is_empty()).collect();
        assert_eq!(listed, LYRIC_LANGUAGES, "the worker and this crate must agree on the languages");
        assert!(WORKER_SCRIPT.contains("PROTOCOL = 1"));
        for p in Precision::ALL {
            assert!(WORKER_SCRIPT.contains(&format!("(\"{}\", \"{}\")", p.name(), p.folder())), "{p:?}");
        }
        // Every file the worker opens is checked.
        for name in ["config.json", "tokenizer_config.json", "tokenizer.json", "model.safetensors", "weights.safetensors"] {
            assert!(WORKER_SCRIPT.contains(&format!("\"{name}\"")), "{name}");
        }
    }

    fn fill(dir: &Path, manifest: &[(Part, &str, u64, Option<&str>)], parts: &[Part], short: Option<&str>) {
        for (part, name, size, _) in manifest {
            if !parts.contains(part) {
                continue;
            }
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let file = std::fs::File::create(&path).unwrap();
            file.set_len(if short == Some(*name) { size - 1 } else { *size }).unwrap();
        }
    }

    #[test]
    fn only_what_this_computer_needs_is_required() {
        let dir = tempfile::tempdir().unwrap();
        let Err(Missing::Model { files, .. }) = check_models(dir.path()) else { panic!() };
        // DiT 3 + decoder 2 + the closest precision (INT4 on a tie) 6.
        assert_eq!(files.len(), 11);
        assert!(files.iter().any(|f| f.starts_with("lm-int4/")) && !files.iter().any(|f| f.starts_with("lm/") || f.starts_with("lm-fp8/")));

        // File::set_len can allocate the entire file on NTFS. Exercise the
        // real paths, size check and selection logic with a tiny manifest.
        let small: Vec<_> = MODEL_FILES.iter().enumerate()
            .map(|(i, &(part, path, _, _))| (part, path, 128 + i as u64, None)).collect();
        fill(dir.path(), &small, &[Part::Dit, Part::Decoder, INT4], None);
        assert!(check_models(dir.path()).is_err(), "real weights still require their full length");
        let models = check_manifest(dir.path(), &small).unwrap();
        assert_eq!((models.complete.clone(), models.present.clone()), (vec![Precision::Int4], vec![Precision::Int4]));
        // No FP8 or BF16 folder: not a problem.

        // An unfinished BF16 download next to a whole INT4 folder.
        fill(dir.path(), &small, &[BF16], Some("lm/model.safetensors"));
        let models = check_manifest(dir.path(), &small).unwrap();
        assert_eq!((models.complete.clone(), models.present.clone()), (vec![Precision::Int4], vec![Precision::Int4, Precision::Bf16]));
        let card = |vram: f64, tier: Option<&str>| WorkerInfo {
            device: "cuda".into(),
            vram_gb: Some(vram),
            tier: tier.map(|lm| Tier { lm: lm.into(), ..Default::default() }),
            ..Default::default()
        };
        // 8 GB: the worker takes INT4, which is whole.
        assert_eq!(choose_precision(&card(8.0, None), &models), None);
        // 16 GB: it would take the unfinished BF16; INT4 is asked for.
        assert_eq!(choose_precision(&card(16.0, None), &models), Some(Precision::Int4));
        assert_eq!(choose_precision(&card(16.0, Some("bf16")), &models), Some(Precision::Int4));
        assert_eq!(choose_precision(&card(16.0, Some("int4-kernel")), &models), None);

        // A damaged DiT is always a problem.
        fill(dir.path(), &small, &[Part::Dit], Some("dit/weights.safetensors"));
        assert!(matches!(check_manifest(dir.path(), &small), Err(Missing::Model { files, .. }) if files == ["dit/weights.safetensors"]));
    }

    #[test]
    fn leftovers_and_disk_needs() {
        let out = Path::new("songs").join("夜航.wav");
        assert_eq!(leftovers(&out), [Path::new("songs").join("夜航.wav.part"), Path::new("songs").join("夜航.wav.pcm")]);
        assert_eq!(stream_file(&out), Path::new("songs").join("夜航.wav.pcm"));
        assert_eq!(disk_needed(60.0, false), 60 * 48_000 * 8 + (16 << 20));
        assert_eq!(disk_needed(0.0, true), 600 * 48_000 * 8 * 2 + (16 << 20));
        let here = std::env::current_dir().unwrap();
        if cfg!(windows) {
            assert!(free_space(&here.join("no such folder").join("deeper")).map_or(false, |b| b > 0));
        }
    }
}
