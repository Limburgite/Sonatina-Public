//! `ams` - command-line front end to the Sonatina core.
//!
//! Every command drives the same crates the app UI will use, so this is both
//! the developer tool and the end-to-end test harness.

use ams_core::AudioBuffer;
use ams_dsp::{Analyzer, StreamResampler};
use ams_media::{BitDepth, MediaReader};
use ams_project::{AssetKind, ProjectDir, Recovery};
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Parser)]
#[command(name = "ams", version, author, about = "Sonatina core tools", after_help = "Copyright (c) Limburgite Inc. github.com/Limburgite/Sonatina-Public | ACE Music: https://acemusic.ai")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List audio input/output devices.
    Devices,
    /// Show what this copy of Sonatina has, without changing anything: the
    /// build, the package's components, FFmpeg, the AI runtime, models.
    /// Quick: it does not load the AI runtime unless asked to.
    Doctor {
        /// Also check every component's SHA-256 (a few seconds).
        #[arg(long)]
        full: bool,
        /// Also load the AI runtime (can take half a minute).
        #[arg(long)]
        load: bool,
    },
    /// Put back the program's missing or damaged files from the zip of this
    /// very version (the download). Only files on its components list are
    /// written; songs, settings and anything else are left alone, and files
    /// that are not Sonatina's are reported, never deleted.
    Repair {
        /// The downloaded package (Sonatina-<version>-windows-x64.zip).
        #[arg(long)]
        from: PathBuf,
        /// Only say what would be put back.
        #[arg(long)]
        dry_run: bool,
    },
    /// Decode a media file and print measured properties as JSON.
    Probe { file: PathBuf },
    /// Create an empty project bundle.
    New {
        dir: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value_t = 48_000)]
        rate: u32,
    },
    /// Copy a media file into a project, analyse it and add it as a track.
    Import {
        project: PathBuf,
        file: PathBuf,
        /// Record that you have the right to use this material.
        #[arg(long)]
        ack_rights: bool,
    },
    /// Show a project's assets and tracks.
    Info { project: PathBuf },
    /// Render a project (or convert a single media file) to WAV or FLAC.
    Export {
        /// A .amsproj directory or a media file.
        input: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        #[arg(long, value_enum)]
        format: Option<Format>,
        /// Output sample rate (default: keep).
        #[arg(long)]
        rate: Option<u32>,
        /// 16, 24 or 32 (float, WAV only). Default 24.
        #[arg(long, default_value_t = 24)]
        bits: u32,
        /// Disable TPDF dither when reducing to 16 bit.
        #[arg(long)]
        no_dither: bool,
    },
    /// Split a song in a project into stems with a separation model.
    Separate {
        project: PathBuf,
        /// Asset to separate (id prefix). Default: the only imported asset.
        #[arg(long)]
        asset: Option<String>,
        #[arg(long, default_value = "htdemucs")]
        model: String,
        /// 2 = vocals + accompaniment, 4 = every stem the model produces.
        #[arg(long, default_value_t = 2)]
        stems: u8,
        /// cpu, directml or directml:<adapter index>.
        #[arg(long, default_value = "cpu")]
        device: String,
        /// CPU threads for the model (0 = let the runtime choose).
        #[arg(long, default_value_t = 0)]
        threads: usize,
    },
    /// Manage installed models.
    Models {
        #[command(subcommand)]
        action: ModelCmd,
    },
    /// Cut a time range out of an audio or video file.
    Clip {
        file: PathBuf,
        /// Start, as seconds or mm:ss(.x) or h:mm:ss.
        #[arg(long, default_value = "0")]
        start: String,
        /// End (default: end of file).
        #[arg(long)]
        end: Option<String>,
        #[arg(long, default_value_t = 0.0)]
        fade_in: f64,
        #[arg(long, default_value_t = 0.0)]
        fade_out: f64,
        /// all, music (remove voices: keeps a video's background music) or
        /// vocals. Anything but all runs the separation model.
        #[arg(long, default_value = "all")]
        keep: String,
        /// Title written into the file.
        #[arg(long)]
        title: Option<String>,
        /// Artist written into the file.
        #[arg(long)]
        artist: Option<String>,
        /// A text or .lrc file whose lyrics are written into the file as
        /// they are (ID3 USLT in MP3 and WAV, LYRICS in FLAC, ©lyr in M4A).
        /// LRC times are not moved by --start.
        #[arg(long)]
        lyrics: Option<PathBuf>,
        /// Comment written into the file.
        #[arg(long)]
        comment: Option<String>,
        /// Output file; .wav, .flac, .mp3 or .m4a.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Pitch-correct a vocal recording to the nearest semitones.
    Tune {
        file: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// auto, natural, studio or electronic.
        #[arg(long, default_value = "natural")]
        mode: String,
        /// Override the mode's correction strength, 0..1.
        #[arg(long)]
        strength: Option<f32>,
    },
    /// Play a media file on the default output device.
    Play {
        file: PathBuf,
        #[arg(long, default_value_t = 0.0)]
        start: f64,
    },
    /// Record the default input device into a project as a new take.
    Record {
        project: PathBuf,
        /// Stop after this many seconds (otherwise Ctrl+C).
        #[arg(long)]
        seconds: Option<f64>,
    },
    /// Write a song with ACE Music v1 Flash (ACE Music: https://acemusic.ai).
    /// Needs its Python runtime and the model files. See `ams
    /// doctor` shows what was found.
    #[command(after_help = "Song writing uses ACE Music v1 Flash, under the ACE Music v1 Flash Community License Agreement.\nACE Music: https://acemusic.ai")]
    Compose {
        /// What it should sound like: style, instruments, mood, voice.
        #[arg(long, default_value = "")]
        caption: String,
        /// A UTF-8 text file with the lyrics. Without it: instrumental.
        #[arg(long)]
        lyrics: Option<PathBuf>,
        /// No vocals, even if lyrics are given.
        #[arg(long)]
        instrumental: bool,
        /// Lyric language code (en, zh, ja, ko, es, fr, de, pt, ...), used
        /// when the model's plan names none. Default: guessed from the
        /// writing system, else unknown.
        #[arg(long)]
        language: Option<String>,
        /// Length in seconds (1 to 600); 0 lets the model choose (at least 30).
        #[arg(long, default_value_t = 60.0)]
        duration: f64,
        /// Tempo, 1 to 300. Default: the model's choice.
        #[arg(long)]
        bpm: Option<u32>,
        /// For example "C major" or "F# minor". Default: the model's choice.
        #[arg(long)]
        key: Option<String>,
        /// Beats per bar: 2, 3, 4 or 6 (6/8). Default: the model's choice.
        #[arg(long)]
        time_signature: Option<String>,
        /// The same request with the same seed gives the same song.
        #[arg(long)]
        seed: Option<i64>,
        /// Write an ABC score before the music (slower; the first sound comes
        /// later). The score is printed and saved beside the song as .abc.
        #[arg(long)]
        score: bool,
        /// Language-model precision. Default: chosen for this GPU.
        #[arg(long, value_parser = ["int4", "fp8", "bf16"])]
        precision: Option<String>,
        /// How many times the language model's core layers run (2 as
        /// released; 1 is faster, 3 slower).
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=3))]
        loop_depth: Option<u8>,
        /// staged: the language model writes the whole song first, then it is
        /// rendered (small GPUs); live: rendered while it is written, sound
        /// starts early (6 GB and more when memory permits); whole: one window. Default: chosen
        /// for this GPU.
        #[arg(long, value_parser = ["staged", "live", "whole"])]
        render: Option<String>,
        /// Also write the sound as it is made, raw 32-bit float stereo at
        /// 48 kHz, to this file (it grows while the song is written).
        #[arg(long)]
        stream: Option<PathBuf>,
        /// Output: .wav keeps the model's 32-bit float; .flac, .mp3 and .m4a
        /// are converted.
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Instead of writing a song, check the installed model files
        /// against the published SHA-256 checksums.
        #[arg(long)]
        verify: bool,
        /// Agree to the ACE Music v1 Flash license, including section 5 and Exhibit A.
        #[arg(long)]
        accept_ace_terms: bool,
    },
}

#[derive(Subcommand)]
enum ModelCmd {
    /// List installed models with their licence statements.
    List,
    /// Install a model package from a directory (checksums are verified).
    Install { dir: PathBuf },
    /// Re-check an installed model's files against its manifest.
    Verify { id: String },
    /// Delete an installed model.
    Remove { id: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Wav,
    Flac,
}

fn main() -> Result<()> {
    let cmd = Cli::parse().cmd;
    match cmd {
        Cmd::Devices => devices(),
        Cmd::Doctor { full, load } => doctor(full, load),
        Cmd::Repair { from, dry_run } => repair(&from, dry_run),
        Cmd::Probe { file } => probe(&file),
        Cmd::New { dir, name, rate } => {
            let name = name.unwrap_or_else(|| {
                dir.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Untitled".into())
            });
            let project = ProjectDir::create(&dir, &name, rate)?;
            println!("created project \"{}\" ({} Hz) at {}", name, rate, project.root.display());
            Ok(())
        }
        Cmd::Import { project, file, ack_rights } => import(&project, &file, ack_rights),
        Cmd::Info { project } => info(&project),
        Cmd::Export { input, out, format, rate, bits, no_dither } => export(&input, &out, format, rate, bits, !no_dither),
        Cmd::Separate { project, asset, model, stems, device, threads } => separate(&project, asset.as_deref(), &model, stems, &device, threads),
        Cmd::Models { action } => models(action),
        Cmd::Clip { file, start, end, fade_in, fade_out, keep, title, artist, lyrics, comment, out } => {
            let lyrics = match lyrics {
                Some(path) => {
                    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
                    Some(text.trim_start_matches('\u{feff}').replace("\r\n", "\n"))
                }
                None => None,
            };
            let tags = ams_media::Tags { title, artist, lyrics, comment };
            clip(&file, &start, end.as_deref(), fade_in, fade_out, &keep, &tags, &out)
        }
        Cmd::Tune { file, out, mode, strength } => tune(&file, &out, &mode, strength),
        Cmd::Play { file, start } => play(&file, start),
        Cmd::Record { project, seconds } => record(&project, seconds),
        Cmd::Compose { caption, lyrics, instrumental, language, duration, bpm, key, time_signature, seed, score, precision, loop_depth, render, stream, out, verify, accept_ace_terms } => {
            if verify {
                return compose_verify();
            }
            if !accept_ace_terms {
                anyhow::bail!("Read https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE including section 5 and Exhibit A. To agree, add --accept-ace-terms.");
            }
            let lyrics = match lyrics {
                Some(path) => std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?,
                None => String::new(),
            };
            let language = language.or_else(|| ams_sing::letters::language_of(&lyrics).map(str::to_string)).unwrap_or_else(|| "unknown".into());
            let request = ams_infer::compose::SongRequest {
                caption,
                instrumental: instrumental || lyrics.trim().is_empty(),
                lyrics,
                language,
                duration,
                bpm,
                key,
                time_signature,
                seed,
                abc: score,
                reference_abc: None,
                precision,
                loop_depth,
                render,
                stream: stream.is_some(),
                keep: false,
            };
            let Some(out) = out else { bail!("say where to write the song with -o") };
            compose(&request, &out, stream.as_deref())
        }
    }
}

fn stop_flag() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let handler = stop.clone();
    let _ = ctrlc::set_handler(move || handler.store(true, Ordering::Relaxed));
    stop
}

fn open_project(path: &Path) -> Result<ProjectDir> {
    let (dir, recovery) = ProjectDir::open(path).with_context(|| format!("opening {}", path.display()))?;
    match recovery {
        Recovery::None => {}
        Recovery::FromBackup => eprintln!("warning: project.json was unreadable; loaded project.json.bak"),
        Recovery::FromAutosave(name) => eprintln!("warning: project.json was unreadable; loaded autosave {name}"),
    }
    Ok(dir)
}

fn devices() -> Result<()> {
    for d in ams_engine::list_devices()? {
        println!(
            "{} {:<6} {:>6} Hz  {} ch  {:<4} {}",
            if d.is_default { "*" } else { " " },
            if d.is_input { "input" } else { "output" },
            d.sample_rate,
            d.channels,
            d.sample_format,
            d.name
        );
    }
    Ok(())
}

fn doctor(full: bool, load: bool) -> Result<()> {
    use ams_media::ffmpeg::{tools, FfmpegLicense};
    components(full);
    println!("built-in decoder: Symphonia (WAV, AIFF, CAF, FLAC, MP3, AAC-LC, ALAC, Vorbis; MP4/MOV, MKV/WebM, Ogg)");
    match tools() {
        Some(t) => {
            println!("FFmpeg:           {} at {}", t.version, t.ffmpeg.display());
            match t.license {
                FfmpegLicense::Lgpl => println!("  licence:        LGPL build"),
                FfmpegLicense::Gpl => println!("  licence:        GPL build - usable here, but must not be bundled with the app"),
                FfmpegLicense::Nonfree => println!("  licence:        nonfree build - must not be redistributed"),
            }
        }
        None => match ams_media::ffmpeg::damage() {
            Some(damage) => println!("FFmpeg:           not used - {damage}\n                  (repair with `ams repair --from <the download>`)"),
            None => println!("FFmpeg:           not found - Opus, WMA, AC-3, RF64, W64, AU and others will be refused\n                  (put ffmpeg/ffprobe in the program's ffmpeg folder; developer builds also read AMS_FFMPEG and PATH)"),
        },
    }
    if load {
        match ams_infer::runtime::ensure_loaded() {
            Ok(path) => println!("ONNX Runtime:     {} (loaded)", path.display()),
            Err(e) => println!("ONNX Runtime:     unavailable - {e}"),
        }
    } else {
        match ams_infer::runtime::find_library() {
            Ok(path) => println!("ONNX Runtime:     {} (found; `ams doctor --load` loads it)", path.display()),
            Err(e) => println!("ONNX Runtime:     not found - {e}"),
        }
    }
    let store = ams_infer::ModelStore::default_location()?;
    println!("models:           {} installed in {}", store.list().len(), store.root.display());
    let setup = ams_infer::compose::Setup::detect();
    match &setup.python {
        Ok(path) => println!("song runtime:     {}", path.display()),
        Err(missing) => println!("song runtime:     not found - {}", describe_missing(missing)),
    }
    match &setup.models {
        Ok(models) => println!(
            "song model:       ACE Music v1 Flash in {} (file sizes match revision {}; language model: {})",
            models.dir.display(),
            &ams_infer::compose::MODEL_REVISION[..7],
            models.complete.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        ),
        Err(missing) => println!("song model:       not usable - {}", describe_missing(missing)),
    }
    if !setup.cuda && setup.can_compute() {
        println!("song backend:     Vulkan + CPU (automatic benchmark) or CPU");
    } else if !setup.cuda {
        println!("song GPU:         {}", describe_missing(&ams_infer::compose::Missing::Gpu));
    }
    println!("                  ACE Music: {}", ams_infer::compose::ATTRIBUTION_URL);
    Ok(())
}

/// The build and the package's components: what `doctor` says first.
fn components(full: bool) {
    use ams_core::integrity::{check_full, check_sizes, program_dir, stray_libraries, Check, Components};
    println!("Sonatina:         {}", ams_core::channel::describe(env!("CARGO_PKG_VERSION")));
    let Some(dir) = program_dir() else { return };
    match Components::load(&dir) {
        None => println!("components:       no components list (a developer build): nothing to compare"),
        Some(Err(e)) => println!("components:       {e} (repair with `ams repair --from <the download>`)"),
        Some(Ok(list)) => {
            let findings = if full { check_full(&dir, &list) } else { check_sizes(&dir, &list) };
            let bad: Vec<_> = findings.iter().filter(|f| f.check != Check::Fine).collect();
            let how = if full { "size and SHA-256" } else { "size; --full also checks SHA-256" };
            println!("components:       {} of {} as listed ({how})", findings.len() - bad.len(), findings.len());
            for f in &bad {
                println!("  {}: {}", f.path, if f.check == Check::Missing { "missing" } else { "damaged" });
            }
            if !bad.is_empty() {
                println!("  repair with `ams repair --from <the download of {}>`", list.version);
            }
            for stray in ams_core::package::strays(&dir, &list) {
                println!("  not Sonatina's (left alone): {stray}");
            }
            println!("  the list shows damage; it proves where files came from only after an update or repair from a signed version file");
        }
    }
    for lib in stray_libraries(&dir) {
        println!("  library at the top of the program folder (Windows prefers it to its own): {}", lib.display());
    }
}

fn repair(zip: &Path, dry_run: bool) -> Result<()> {
    let dir = ams_core::integrity::program_dir().context("where this program is")?;
    let report = ams_core::package::repair(&dir, zip, env!("CARGO_PKG_VERSION"), dry_run).map_err(|e| anyhow::anyhow!("{e}"))?;
    let verb = if dry_run { "would put back" } else { "put back" };
    for file in &report.restored {
        println!("{verb}: {file}");
    }
    println!("{} file(s) {verb}, {} already fine", report.restored.len(), report.fine);
    for stray in &report.strays {
        println!("not Sonatina's (left alone): {stray}");
    }
    Ok(())
}

fn describe_missing(missing: &ams_infer::compose::Missing) -> String {
    use ams_infer::compose::Missing;
    match missing {
        Missing::Runtime { looked } => format!("looked in {} (set AMS_FLASH_PYTHON)", looked.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")),
        Missing::Model { dir, files } => format!("{} file(s) missing or incomplete in {}: {} (set AMS_FLASH_MODELS)", files.len(), dir.display(), files.join(", ")),
        Missing::Gpu => "no NVIDIA graphics driver with CUDA was found".to_string(),
    }
}

fn compose_verify() -> Result<()> {
    let setup = ams_infer::compose::Setup::detect();
    let models = match &setup.models {
        Ok(models) => models.clone(),
        Err(missing) => bail!("{}", describe_missing(missing)),
    };
    let mut shown = 0;
    let bad = ams_infer::compose::verify_model_files(&models.dir, &models.complete, |done, total| {
        let percent = (done * 100 / total.max(1)) as i32;
        if percent >= shown + 5 {
            shown = percent;
            eprint!("\rchecking {percent}%");
        }
    })?;
    eprintln!();
    if bad.is_empty() {
        println!(
            "all model files match the published checksums (revision {}; language model: {})",
            &ams_infer::compose::MODEL_REVISION[..7],
            models.complete.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );
        Ok(())
    } else {
        bail!("these files do not match the published checksums: {}", bad.join(", "))
    }
}

/// One line for where the song has got to.
fn describe_stage(stage: &ams_infer::compose::Stage) -> String {
    use ams_infer::compose::{Load, Stage};
    match *stage {
        Stage::Loading(Load::Lm) => "loading the language model".into(),
        Stage::Loading(Load::Dit) => "loading the DiT".into(),
        Stage::Loading(Load::Decoder) => "loading the decoder".into(),
        Stage::Loading(Load::Done) => "models loaded".into(),
        Stage::Plan { attempt, tokens } => format!("writing the plan ({tokens} tokens{})", if attempt > 1 { format!(", attempt {attempt}") } else { String::new() }),
        Stage::Score { tokens, of } => format!("writing the score {tokens}/{of}"),
        Stage::Music { step, of, seconds } => format!("writing the music {step}/{of} ({seconds:.0} s)"),
        Stage::Text { step, of } => format!("reading the description and lyrics {step}/{of}"),
        Stage::Diffusion { step, of, window, windows } => format!("rendering window {window}/{windows}, step {step}/{of}"),
        Stage::Decode { step, of, window, windows } => format!("turning window {window}/{windows} into sound {step}/{of}"),
    }
}

fn compose(request: &ams_infer::compose::SongRequest, out: &Path, stream: Option<&Path>) -> Result<()> {
    use ams_infer::compose::{choose_precision, Composer, Event, Setup};
    use std::time::{Duration, Instant};
    let setup = Setup::detect();
    for missing in setup.missing() {
        eprintln!("missing: {}", describe_missing(&missing));
    }
    if !setup.ready() {
        bail!("song writing is not set up on this computer");
    }
    eprintln!("ACE Music v1 Flash - ACE Music: {}", ams_infer::compose::ATTRIBUTION_URL);
    let work = std::env::temp_dir().join("Sonatina").join("flash");
    let started = Instant::now();
    // A CLI run writes one song and ends: no idle time to wait out.
    let mut composer = Composer::start(&setup, &work, None, || {})?;
    let info = loop {
        match composer.wait(Duration::from_secs(180)) {
            Some(Event::Ready(info)) => break info,
            Some(Event::Failed { message, .. }) => bail!("the worker refused: {message}"),
            Some(Event::Exited { log }) => bail!("the worker stopped:\n{log}"),
            Some(_) => {}
            None => bail!("the worker did not answer within 3 minutes (log: {})", composer.log_path().display()),
        }
    };
    println!(
        "worker ready in {:.1} s: {} {}, PyTorch {}, {}",
        started.elapsed().as_secs_f64(),
        ams_infer::compose::MODEL_NAME,
        info.version,
        info.torch,
        match (&info.gpu, info.vram_gb) {
            (Some(gpu), Some(gb)) => format!("{gpu} ({gb} GB)"),
            _ => "no CUDA GPU".to_string(),
        }
    );
    if let Some(tier) = &info.tier {
        println!("tier {}: language model {}, DiT {}, rendering {} ({})", tier.name, tier.lm, tier.dit, tier.render, tier.reason);
    }
    if !info.can_write() {
        bail!("no compatible composition backend available");
    }
    let mut request = request.clone();
    if let (None, Ok(models)) = (&request.precision, &setup.models) {
        if let Some(precision) = choose_precision(&info, models) {
            eprintln!("the language model this GPU would use is incomplete in {}: using {}", models.dir.display(), precision.name());
            request.precision = Some(precision.name().to_string());
        }
    }
    let is_wav = out.extension().map_or(false, |e| e.eq_ignore_ascii_case("wav"));
    let wav = if is_wav { out.to_path_buf() } else { work.join(format!("song-{}.wav", std::process::id())) };
    let need = ams_infer::compose::disk_needed(request.duration, request.stream);
    let folder = wav.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if let Some(free) = ams_infer::compose::free_space(folder) {
        if free < need {
            bail!("not enough free disk space in {}: {:.0} MB free, {:.0} MB needed", folder.display(), free as f64 / 1e6, need as f64 / 1e6);
        }
    }
    if let Some(copy) = stream {
        let _ = std::fs::remove_file(copy);
    }
    let stop = stop_flag();
    let asked = Instant::now();
    composer.generate(&request, &wav)?;
    let mut asked_to_stop = None;
    let mut first_sound = None;
    let mut last = String::new();
    let result = loop {
        if stop.load(Ordering::Relaxed) && asked_to_stop.is_none() {
            asked_to_stop = Some(Instant::now());
            eprintln!("\nstopping...");
            composer.cancel();
        }
        if asked_to_stop.map_or(false, |t| t.elapsed() > Duration::from_secs(20)) {
            composer.kill();
            for leftover in ams_infer::compose::leftovers(&wav) {
                let _ = std::fs::remove_file(leftover);
            }
            bail!("the worker did not stop within 20 s and was ended");
        }
        match composer.wait(Duration::from_millis(250)) {
            Some(Event::Stage(stage)) => {
                let line = describe_stage(&stage);
                if line != last {
                    eprint!("\r{line:<60}");
                    last = line;
                }
            }
            Some(Event::Plan(plan)) => {
                eprintln!(
                    "\rplan: {} BPM, {}, {}/4, {} s, language {}{:<20}",
                    plan.bpm.map_or("?".into(), |b| format!("{b:.0}")),
                    plan.key.as_deref().unwrap_or("?"),
                    plan.time_signature.as_deref().unwrap_or("?"),
                    plan.duration.map_or("?".into(), |d| format!("{d:.0}")),
                    plan.language.as_deref().unwrap_or("?"),
                    ""
                );
            }
            Some(Event::Score(score)) => eprintln!("\rscore:\n{score}"),
            Some(Event::Pcm(pcm)) => {
                if first_sound.is_none() {
                    first_sound = Some(asked.elapsed().as_secs_f64());
                    eprintln!("\rfirst sound after {:.1} s{:<40}", asked.elapsed().as_secs_f64(), "");
                }
                if let Some(copy) = stream {
                    copy_stream(&pcm.file, copy, pcm.samples)?;
                }
            }
            Some(Event::Done(result)) => break result,
            Some(Event::Cancelled) => bail!("stopped"),
            Some(Event::Failed { kind, message }) => {
                // A worker that failed keeps its memory until it ends.
                bail!("failed ({kind:?}): {message}")
            }
            Some(Event::Exited { log }) => {
                for leftover in ams_infer::compose::leftovers(&wav) {
                    let _ = std::fs::remove_file(leftover);
                }
                bail!("the worker stopped:\n{log}")
            }
            _ => {}
        }
    };
    eprintln!();
    let pcm = ams_infer::compose::stream_file(&wav);
    if let Some(copy) = stream {
        copy_stream(&pcm, copy, u64::MAX)?;
    }
    let _ = std::fs::remove_file(&pcm);
    if !is_wav {
        let audio = ams_media::decode_all(&wav)?;
        let format = match out.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
            Some("flac") => ams_sing::session::ExportFormat::Flac,
            Some("mp3") => ams_sing::session::ExportFormat::Mp3,
            Some("m4a") => ams_sing::session::ExportFormat::M4a,
            _ => bail!("write .wav, .flac, .mp3 or .m4a"),
        };
        let written = ams_sing::session::export_as(&audio, out, ams_sing::session::ExportSpec::of(format));
        let _ = std::fs::remove_file(&wav);
        written?;
    }
    if let Some(score) = &result.score {
        let path = out.with_extension("abc");
        std::fs::write(&path, score).with_context(|| format!("writing {}", path.display()))?;
        println!("score: {}", path.display());
    }
    let t = &result.timing;
    let plan = &result.plan;
    println!(
        "wrote {} ({:.1} s, seed {}, ended: {}): {} BPM, {}, {}/4, lyric language {}",
        out.display(),
        result.secs,
        result.seed,
        result.ended,
        plan.bpm.map_or("?".into(), |b| format!("{b:.0}")),
        plan.key.as_deref().unwrap_or("?"),
        plan.time_signature.as_deref().unwrap_or("?"),
        result.language
    );
    println!(
        "{} {} rendering in {} window(s), loop depth {}, {:.1} tokens/s",
        result.precision, result.render, result.windows, result.loop_depth, result.lm_tokens_per_second
    );
    println!(
        "time: total {:.1} s, first sound {}; load {:.1}, plan {:.1}, score {:.1}, music {:.1}, text {:.1}, diffusion {:.1}, decode {:.1}",
        t.total,
        t.first_audio.map_or("-".into(), |f| format!("{f:.1} s")),
        t.load,
        t.plan,
        t.score,
        t.music,
        t.text,
        t.diffusion,
        t.decode
    );
    let peaks: Vec<String> = result.peaks_gib.iter().map(|(stage, (a, r))| format!("{stage} {a:.2}/{r:.2}")).collect();
    println!("peak GPU memory {:.2} GiB (allocated/reserved per stage: {})", result.peak_vram_gb, peaks.join(", "));
    if result.gain_db < 0.0 {
        println!("the song was turned down by {:.2} dB so as not to clip", -result.gain_db);
    }
    Ok(())
}

/// Copy what the stream file holds past what `copy` already has (at most
/// `samples` stereo frames in all).
fn copy_stream(from: &Path, copy: &Path, samples: u64) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let have = std::fs::metadata(copy).map(|m| m.len()).unwrap_or(0);
    let Ok(mut source) = std::fs::File::open(from) else { return Ok(()) };
    let end = source.metadata()?.len().min(samples.saturating_mul(8));
    if end <= have {
        return Ok(());
    }
    source.seek(SeekFrom::Start(have))?;
    let mut bytes = Vec::with_capacity((end - have) as usize);
    source.take(end - have).read_to_end(&mut bytes)?;
    let mut target = std::fs::OpenOptions::new().create(true).append(true).open(copy)?;
    target.write_all(&bytes)?;
    Ok(())
}

fn print_model(p: &ams_infer::ModelPackage) {
    let m = &p.manifest;
    println!("{}  {}  [{}; {:.0} MB]", m.id, m.name, m.task, p.total_bytes() as f64 / 1e6);
    if !m.sources.is_empty() {
        println!("  outputs: {}", m.sources.join(", "));
    }
    println!("  licence: code {}; weights {}", m.license.code, m.license.weights);
    if !m.license.note.is_empty() {
        println!("  note:    {}", m.license.note);
    }
}

fn models(action: ModelCmd) -> Result<()> {
    let store = ams_infer::ModelStore::default_location()?;
    match action {
        ModelCmd::List => {
            let list = store.list();
            if list.is_empty() {
                println!("no models installed in {}", store.root.display());
            }
            list.iter().for_each(print_model);
        }
        ModelCmd::Install { dir } => {
            let package = store.install_from_dir(&dir)?;
            println!("installed (checksums verified):");
            print_model(&package);
        }
        ModelCmd::Verify { id } => {
            store.get(&id)?.verify()?;
            println!("{id}: all files match the manifest");
        }
        ModelCmd::Remove { id } => {
            store.remove(&id)?;
            println!("removed {id}");
        }
    }
    Ok(())
}

fn separate(project: &Path, asset: Option<&str>, model: &str, stems: u8, device: &str, threads: usize) -> Result<()> {
    use ams_infer::Device;
    use ams_stems::StemLayout;
    let layout = match stems {
        2 => StemLayout::VocalsAndAccompaniment,
        4 => StemLayout::All,
        _ => bail!("--stems must be 2 or 4"),
    };
    let device = match device.split_once(':') {
        None if device == "cpu" => Device::Cpu,
        None if device == "directml" => Device::DirectMl(None),
        Some(("directml", index)) => Device::DirectMl(Some(index.parse().context("adapter index")?)),
        _ => bail!("--device must be cpu, directml or directml:<index>"),
    };
    let mut dir = open_project(project)?;
    let asset_id = match asset {
        Some(prefix) => {
            let hits: Vec<_> = dir.project.assets.iter().filter(|a| a.id.starts_with(prefix)).collect();
            match hits.as_slice() {
                [one] => one.id.clone(),
                [] => bail!("no asset id starts with {prefix}"),
                _ => bail!("{prefix} matches {} assets; give more of the id", hits.len()),
            }
        }
        None => {
            let imported: Vec<_> = dir.project.assets.iter().filter(|a| a.kind == AssetKind::Imported).collect();
            match imported.as_slice() {
                [one] => one.id.clone(),
                [] => bail!("project has no imported audio"),
                _ => bail!("project has {} imported assets; choose one with --asset", imported.len()),
            }
        }
    };
    let package = ams_infer::ModelStore::default_location()?.get(model)?;
    let stop = stop_flag();
    let outcome = ams_stems::separate_into_project(&mut dir, &asset_id, &package, device, threads, layout, |p| {
        eprint!("{}separating: segment {}/{}", 13u8 as char, p.done, p.total); // 13 = carriage return
        !stop.load(Ordering::Relaxed)
    })?;
    dir.save()?;
    match &outcome.report {
        Some(r) => {
            eprintln!();
            println!(
                "separated {:.1} s with {} on {} in {:.1} s ({:.2}x real time, {} segments){}",
                r.audio_secs,
                r.model,
                r.device,
                r.compute_secs,
                r.audio_secs / r.compute_secs,
                r.segments,
                r.resampled_from.map(|hz| format!("; input resampled from {hz} Hz")).unwrap_or_default()
            );
        }
        None => println!("stems were already in the project; nothing recomputed"),
    }
    for s in &outcome.stems {
        println!(
            "  {:<14} asset {}  peak {}{}",
            s.name,
            &s.asset_id[..12],
            s.peak_dbfs.map(|p| format!("{p:.1} dBFS")).unwrap_or_else(|| "silent".into()),
            if s.stored_as_float { "  (over full scale; stored as 32-bit float)" } else { "" }
        );
    }
    if outcome.muted_tracks > 0 {
        println!("  muted {} track(s) playing the original so the mix does not double", outcome.muted_tracks);
    }
    if package.manifest.license.weights == "UNCLEAR" {
        println!("  note: the licence of this model's weights is unclear; see `ams models list`");
    }
    Ok(())
}

fn probe(file: &Path) -> Result<()> {
    let mut reader = MediaReader::open(file)?;
    let info = reader.info().clone();
    let mut analyzer = Analyzer::new(info.sample_rate, info.channels as usize)?;
    while let Some(chunk) = reader.next_chunk()? {
        analyzer.push(chunk)?;
    }
    let (stats, peaks) = analyzer.finish();
    let report = serde_json::json!({
        "file": file.display().to_string(),
        "media": info,
        "backend": reader.backend().name(),
        "timing_exact": reader.timing_exact(),
        "decode_errors": reader.decode_errors(),
        "stats": stats,
        "peak_blocks": peaks.blocks(),
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn import(project: &Path, file: &Path, ack_rights: bool) -> Result<()> {
    let mut dir = open_project(project)?;
    let first = dir.project.assets.is_empty() && dir.project.tracks.is_empty();
    let outcome = dir.import(file, AssetKind::Imported)?;
    if ack_rights {
        if let Some(a) = dir.project.assets.iter_mut().find(|a| a.id == outcome.asset.id) {
            a.rights_acknowledged = true;
        }
    }
    let s = &outcome.stats;
    // An empty project adopts the rate of the first song so that the common
    // single-song case never resamples.
    if first && (32_000..=192_000).contains(&s.sample_rate) && dir.project.sample_rate != s.sample_rate {
        println!("project sample rate set to {} Hz to match the first import", s.sample_rate);
        dir.project.sample_rate = s.sample_rate;
    }
    let name = file.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    dir.add_track_for_asset(&outcome.asset, s.frames, &name, 0);
    dir.save()?;

    let m = &outcome.asset.media;
    println!(
        "imported {} [{} {} Hz {} ch{}] {:.2} s{}",
        outcome.asset.original_name,
        m.codec,
        m.sample_rate,
        m.channels,
        m.bits_per_sample.map(|b| format!(" {b} bit")).unwrap_or_default(),
        s.duration_secs,
        if outcome.deduplicated { " (already in project, not copied again)" } else { "" }
    );
    let db = |v: Option<f64>, unit: &str| v.map(|x| format!("{x:.1} {unit}")).unwrap_or_else(|| "n/a (silent)".into());
    println!("  loudness {}  true peak {}  range {}", db(s.integrated_lufs, "LUFS"), db(s.true_peak_dbtp, "dBTP"), db(s.loudness_range_lu, "LU"));
    if outcome.asset.decoder != "symphonia" {
        println!("  decoded with {}; a decoded copy is kept in the project cache", outcome.asset.decoder);
    }
    if !outcome.asset.timing_exact {
        println!("  warning: timing may be off by a codec frame (tens of ms) for this format without FFmpeg;");
        println!("           lyrics and pitch sync will inherit that offset");
    }
    if m.channels > 2 {
        println!("  note: {} channels will be downmixed to stereo", m.channels);
    }
    if s.clip_events > 0 {
        println!("  warning: source is clipped ({} samples in {} places)", s.clipped_samples, s.clip_events);
    }
    if outcome.decode_errors > 0 {
        println!("  warning: {} damaged packets were skipped while decoding", outcome.decode_errors);
    }
    if !ack_rights {
        println!("  rights not confirmed for this asset (pass --ack-rights if you may use it)");
    }
    Ok(())
}

fn info(project: &Path) -> Result<()> {
    let dir = open_project(project)?;
    let p = &dir.project;
    println!("{} (format v{}, {} Hz, id {})", p.name, p.format_version, p.sample_rate, p.id);
    println!("assets:");
    for a in &p.assets {
        println!(
            "  {} {:?} {} [{} {} Hz {} ch] rights:{}",
            &a.id[..12],
            a.kind,
            a.original_name,
            a.media.codec,
            a.media.sample_rate,
            a.media.channels,
            if a.rights_acknowledged { "confirmed" } else { "unconfirmed" }
        );
    }
    println!("tracks:");
    for t in &p.tracks {
        println!(
            "  {} gain {:+.1} dB pan {:+.2}{}{}",
            t.name,
            t.gain_db,
            t.pan,
            if t.mute { " [mute]" } else { "" },
            if t.solo { " [solo]" } else { "" }
        );
        for c in &t.clips {
            println!("    clip asset {} start {} offset {} length {}", &c.asset_id[..12], c.start, c.source_offset, c.length);
        }
    }
    Ok(())
}

fn export(input: &Path, out: &Path, format: Option<Format>, rate: Option<u32>, bits: u32, dither: bool) -> Result<()> {
    let format = match format {
        Some(f) => f,
        None => match out.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
            Some("wav") => Format::Wav,
            Some("flac") => Format::Flac,
            _ => bail!("cannot tell the format from the output name; pass --format wav|flac"),
        },
    };
    let depth = match (bits, format) {
        (16, _) => BitDepth::I16,
        (24, _) => BitDepth::I24,
        (32, Format::Wav) => BitDepth::F32,
        (32, Format::Flac) => bail!("FLAC stores integer PCM; use --bits 16 or 24"),
        _ => bail!("--bits must be 16, 24 or 32"),
    };

    let mut mix = if input.is_dir() {
        let dir = open_project(input)?;
        let (mix, report) = ams_render::render(&dir)?;
        if report.clips_rendered == 0 {
            bail!("project has nothing to render");
        }
        if report.decode_errors > 0 {
            eprintln!("warning: {} damaged packets were skipped in source files", report.decode_errors);
        }
        mix
    } else {
        ams_media::decode_all(input)?
    };

    if let Some(target) = rate {
        if target != mix.sample_rate {
            let mut rs = StreamResampler::new(mix.sample_rate, target, mix.channels)?;
            let mut converted = Vec::new();
            rs.push(&mix.samples, &mut converted)?;
            rs.finish(&mut converted)?;
            mix = AudioBuffer { sample_rate: target, channels: mix.channels, samples: converted };
        }
    }

    // Only dither when actually reducing to 16 bit.
    let dither = dither && depth == BitDepth::I16;
    let report = match format {
        Format::Wav => ams_media::write_wav(out, &mix, depth, dither)?,
        Format::Flac => ams_media::write_flac(out, &mix, depth, dither)?,
    };
    println!(
        "wrote {} ({} Hz, {} ch, {} bit, {:.2} s)",
        report.path.display(),
        mix.sample_rate,
        mix.channels,
        depth.bits(),
        report.frames as f64 / mix.sample_rate as f64
    );
    if report.clipped_samples > 0 {
        println!(
            "warning: {} samples exceeded full scale and were clipped; lower the gain or export 32-bit float",
            report.clipped_samples
        );
    }
    Ok(())
}

fn play(file: &Path, start: f64) -> Result<()> {
    let stop = stop_flag();
    let mut last = -1i64;
    let report = ams_engine::play_file(file, start, &stop, |pos| {
        if pos as i64 != last {
            last = pos as i64;
            eprint!("\r{:>4} s", last);
        }
    })?;
    eprintln!();
    println!(
        "{} on \"{}\" ({} Hz, {} ch){}: {:.2} s, {} underruns, {} decode errors",
        if report.stopped_early { "stopped" } else { "played" },
        report.device,
        report.device_rate,
        report.device_channels,
        if report.resampled { format!(", resampled from {} Hz", report.source_rate) } else { String::new() },
        report.frames_played as f64 / report.device_rate as f64,
        report.underruns,
        report.decode_errors
    );
    Ok(())
}

fn record(project: &Path, seconds: Option<f64>) -> Result<()> {
    let mut dir = open_project(project)?;
    let stop = stop_flag();
    let tmp = dir.root.join(format!("take-{}.wav", ams_project::now_ms()));
    eprintln!("recording{}... Ctrl+C to stop", seconds.map(|s| format!(" for {s} s")).unwrap_or_default());
    let report = ams_engine::record_wav(&tmp, seconds, &stop)?;
    if report.frames == 0 {
        let _ = std::fs::remove_file(&tmp);
        bail!("nothing was recorded from \"{}\"", report.device);
    }
    let outcome = dir.import(&tmp, AssetKind::Recording)?;
    std::fs::remove_file(&tmp)?;
    if let Some(a) = dir.project.assets.iter_mut().find(|a| a.id == outcome.asset.id) {
        a.rights_acknowledged = true; // the user's own recording
    }
    let takes = dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording).count();
    dir.add_track_for_asset(&outcome.asset, outcome.stats.frames, &format!("Take {takes}"), 0);
    dir.save()?;
    println!(
        "recorded {:.2} s from \"{}\" ({} Hz, {} ch), peak {}, {} dropped samples",
        report.frames as f64 / report.sample_rate as f64,
        report.device,
        report.sample_rate,
        report.channels,
        report.peak_dbfs.map(|p| format!("{p:.1} dBFS")).unwrap_or_else(|| "silent".into()),
        report.dropped_samples
    );
    if report.peak_dbfs.is_none() {
        println!("warning: the take is digital silence; check the input device and microphone permission");
    }
    Ok(())
}

fn parse_time(text: &str) -> Result<f64> {
    let parts: Vec<&str> = text.split(':').collect();
    let mut secs = 0.0;
    for part in &parts {
        let value: f64 = part.trim().parse().with_context(|| format!("\"{text}\" is not a time"))?;
        if value < 0.0 {
            bail!("\"{text}\" is not a time");
        }
        secs = secs * 60.0 + value;
    }
    if parts.len() > 3 {
        bail!("\"{text}\" is not a time");
    }
    Ok(secs)
}

fn export_format(out: &Path) -> Result<ams_sing::session::ExportFormat> {
    use ams_sing::session::ExportFormat;
    Ok(match out.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("wav") => ExportFormat::Wav,
        Some("flac") => ExportFormat::Flac,
        Some("mp3") => ExportFormat::Mp3,
        Some("m4a") => ExportFormat::M4a,
        _ => bail!("the output must end in .wav, .flac, .mp3 or .m4a"),
    })
}

#[allow(clippy::too_many_arguments)]
fn clip(file: &Path, start: &str, end: Option<&str>, fade_in: f64, fade_out: f64, keep: &str, tags: &ams_media::Tags, out: &Path) -> Result<()> {
    let format = export_format(out)?;
    let keep = match keep {
        "all" => None,
        "music" => Some(ams_stems::Keep::Music),
        "vocals" => Some(ams_stems::Keep::Vocals),
        _ => bail!("--keep must be all, music or vocals"),
    };
    let (start, end) = (parse_time(start)?, end.map(parse_time).transpose()?);
    let mut audio = ams_media::extract_clip(file, start, end)?;
    if let Some(keep) = keep {
        let package = ams_infer::ModelStore::default_location()?.get("htdemucs")?;
        let (part, report) = ams_stems::keep_part(&audio, &package, ams_infer::Device::Cpu, 0, keep, |p| {
            eprint!("{}separating: segment {}/{}", 13u8 as char, p.done, p.total);
            true
        })?;
        eprintln!();
        println!("separated {:.1} s in {:.1} s; the result is the model's estimate, traces of the removed part can remain", report.audio_secs, report.compute_secs);
        audio = part;
    }
    ams_media::apply_fades(&mut audio, fade_in, fade_out);
    ams_sing::session::export_tagged(&audio, out, ams_sing::session::ExportSpec::of(format), tags)?;
    println!("wrote {} ({:.2} s from {:.2} s, {} Hz, {} ch)", out.display(), audio.duration_secs(), start, audio.sample_rate, audio.channels);
    Ok(())
}

fn tune(file: &Path, out: &Path, mode: &str, strength: Option<f32>) -> Result<()> {
    use ams_sing::session::TuneMode;
    let format = export_format(out)?;
    let Some(mode) = TuneMode::from_key(mode) else { bail!("--mode must be auto, natural, studio or electronic") };
    let mut options = mode.options();
    if let Some(strength) = strength {
        options.strength = strength.clamp(0.0, 1.0);
    }
    let audio = ams_media::decode_all(file)?;
    let mono: Vec<f32> = audio.samples.chunks_exact(audio.channels).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
    let (tuned, report) = ams_tune::tune(&mono, audio.sample_rate, ams_tune::Target::Chromatic, &options)?;
    let result = AudioBuffer { sample_rate: audio.sample_rate, channels: 1, samples: tuned };
    ams_sing::session::export_mix(&result, out, format)?;
    println!(
        "wrote {}: {:.1} s voiced, {:.1} s corrected (mean {:.0} cents, max {:.0} cents), {:.1} s left alone as too far off",
        out.display(),
        report.voiced_secs,
        report.corrected_secs,
        report.mean_correction_cents,
        report.max_correction_cents,
        report.skipped_secs
    );
    if audio.channels > 1 {
        println!("note: the input had {} channels and was mixed to mono", audio.channels);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_is_understood() {
        for args in [
            &["import", "a.amsproj", "song.mp3"][..],
            &["export", "song.mp3", "-o", "out.wav"],
            &["separate", "a.amsproj"],
            &["clip", "video.mp4", "--start", "0", "-o", "c.mp3"],
            &["tune", "voice.wav", "-o", "out.wav"],
            &["compose", "--caption", "calm piano", "-o", "x.wav"],
            &["compose", "--caption", "pop", "--duration", "0", "--score", "--precision", "int4", "--loop-depth", "1", "--render", "staged", "-o", "x.wav"],
            &["devices"],
            &["doctor"],
            &["repair", "--from", "x.zip"],
            &["probe", "song.mp3"],
            &["info", "a.amsproj"],
            &["models", "list"],
            &["compose", "--verify"],
        ] {
            assert!(Cli::try_parse_from(std::iter::once("ams").chain(args.iter().copied())).is_ok(), "{args:?}");
        }
    }
}
