//! Optional local lyric tools. The child works on a private scratch file,
//! never on a microphone. Dropping the job cancels only its own child.
use crate::lang::tr;
use ams_sing::hanzi::{self, Form};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, OnceLock, atomic::{AtomicBool, AtomicU32, Ordering}};
use std::time::{Duration, Instant};
use crate::lyric_model::{self, Model};
use crate::lyric_run::{self, Limits, Trouble};
use crate::lyric_way::{self, Way};
use crate::write::SongModel;

static RECOGNIZING: AtomicBool = AtomicBool::new(false);
pub(crate) fn recognizing() -> bool { RECOGNIZING.load(Ordering::Acquire) }

/// A dropped task may still be waiting for its child to actually exit.
/// The UI must neither wait on this lock nor load Flash in the meantime.
pub(crate) fn model_busy() -> bool {
    recognizing() || crate::model_queue::busy()
}
struct Recognition;
impl Drop for Recognition {
    fn drop(&mut self) { RECOGNIZING.store(false, Ordering::Release); }
}

pub struct Task {
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU32>,
    rx: mpsc::Receiver<Result<String, String>>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Task {
    /// `idle` is the song model, if one is in memory: it goes first.
    fn start(ctx: egui::Context, idle: Option<SongModel>,
             job: impl FnOnce(&AtomicBool, &AtomicU32) -> Result<String, String> + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let progress = Arc::new(AtomicU32::new(0));
        let done = progress.clone();
        // From here on no song model is started, also while this waits.
        let ticket = crate::model_queue::ticket();
        std::thread::spawn(move || {
            // The ticket already prevents another composer from starting.
            // Retire ours before waiting: a job ahead may be waiting for
            // this same composer to exit. Never block the window thread.
            drop(idle);
            let Some(slot) = ticket.acquire(Some(&flag)) else { return };
            // And one that was let go elsewhere may still be ending.
            if !slot.alone(&flag) { return; }
            let result = job(&flag, &done);
            drop(slot);
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        Self { cancel, rx, progress }
    }

    pub fn progress(&self) -> u32 { self.progress.load(Ordering::Relaxed) }

    pub fn poll(&self) -> Option<Result<String, String>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err(tr("本地模型未返回有效结果。").into())),
        }
    }

    /// `form`: the script for Chinese lyrics ([`crate::chinese::form`]).
    pub fn write(ctx: egui::Context, caption: String, lang: String, form: Option<Form>, secs: f32,
                 idle: Option<SongModel>) -> Self {
        Self::start(ctx, idle, move |flag, _| write_song(&caption, &lang, form, secs, flag))
    }

    pub fn plan(ctx: egui::Context, caption: String, idle: Option<SongModel>) -> Self {
        Self::start(ctx, idle, move |flag, _| plan_request(&caption, flag))
    }

    pub fn recognize(ctx: egui::Context, vocals: PathBuf, lang: &'static str,
                     selected: Option<PathBuf>, idle: Option<SongModel>) -> Self {
        RECOGNIZING.store(true, Ordering::Release);
        let token = Recognition;
        Self::start(ctx, idle, move |flag, progress| {
            let _active = token;
            transcribe(&vocals, lang, selected.as_deref(), flag, progress)
                .and_then(|segments| recognized(segments, lang, |code| crate::chinese::form(code, "")))
        })
    }
}

// Outside development only the offline test build carries these tools.
/// Resolve relative to the installed program, never to a song or PATH.
fn tools() -> Result<PathBuf, String> {
    let absent = || tr("未安装本地歌词工具。").to_string();
    if ams_core::channel::offline_trial() {
        return ams_core::integrity::program_dir().map(|dir| dir.join("tools")).ok_or_else(absent);
    }
    if !ams_core::channel::is_dev() { return Err(absent()); }
    if let Some(dir) = ams_core::channel::dev_override("SONATINA_TOOLS").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return Ok(dir);
    }
    let exe = std::env::current_exe().map_err(|_| absent())?;
    let target = exe.ancestors().find(|p| p.file_name().is_some_and(|s| s == "target"));
    let local_trial = exe.parent().filter(|p| p.ends_with("Sonatina-trial"))
        .and_then(Path::parent).filter(|p| p.ends_with("dist")).and_then(Path::parent);
    let root = target.and_then(Path::parent).or(local_trial).or_else(|| exe.parent()).ok_or_else(absent)?;
    Ok(root.join("tools"))
}

// Consume only complete lines. A split "1 10" must not briefly read
// as "1 1". Ignore arbitrarily long diagnostic lines without growing RAM.
#[derive(Default)]
struct ProgressLines { line: Vec<u8>, overflow: bool }
impl ProgressLines {
    fn push(&mut self, data:&[u8], done:&AtomicU32) {
        for &byte in data {
            if byte!=b'\n' {
                if self.line.len()<256 { self.line.push(byte); } else { self.overflow=true; }
                continue;
            }
            if !self.overflow {
                if let Some(line)=std::str::from_utf8(&self.line).ok().and_then(|s|s.strip_prefix("PROGRESS ")) {
                    let mut parts=line.split_whitespace().map(str::parse::<u32>);
                    if let (Some(Ok(n)),Some(Ok(total)))=(parts.next(),parts.next()) {
                        if total>0 && n<=total {
                            done.store(((n as u64*100/total as u64).min(99)) as u32,Ordering::Relaxed);
                        }
                    }
                }
            }
            self.line.clear();
            self.overflow=false;
        }
    }
}

#[test]
fn progress_handles_partial_writes_large_logs_and_bad_counters() {
    let mut lines=ProgressLines::default();
    let value=AtomicU32::new(0);
    lines.push(&vec![b'x';200000],&value);
    lines.push(b"\nPROGRESS 1 1",&value);
    assert_eq!(value.load(Ordering::Relaxed),0);
    lines.push(b"0\r\nPROGRESS 8 0\nPROGRESS 20 2\n",&value);
    assert_eq!(value.load(Ordering::Relaxed),10);
    lines.push(b"PROGRESS 100 100\n",&value);
    assert_eq!(value.load(Ordering::Relaxed),99);
}

fn verify_trial_tool(path: &Path) -> Result<Option<ams_core::integrity::Pinned>, String> {
    if !ams_core::channel::offline_trial() { return Ok(None); }
    ams_core::integrity::verify_component(path).ok().flatten().map(Some)
        .ok_or_else(|| tr("Sonatina 的程序文件已损坏。").to_string())
}

/// Why there is no writer: its model is there, but not whole, or nothing is.
pub(crate) fn why_no_lyricist() -> &'static str {
    let there = tools().is_ok_and(|dir| dir.join("lyricist").join(lyric_model::MODEL.file).is_file());
    if there { tr("Sonatina 的程序文件已损坏。") } else { tr("未安装本地歌词工具。") }
}

/// What to tell the user of `trouble`. A slow computer is not a broken model.
fn said(trouble: Trouble) -> String {
    match trouble {
        Trouble::Cancelled => String::new(),
        Trouble::Silent | Trouble::Slow => tr("本地模型处理超时。请关闭其他占用内存的程序后再试。").into(),
        Trouble::Failed(_) => tr("本地模型意外退出，请再试一次。").into(),
        Trouble::Damaged => tr("Sonatina 的程序文件已损坏。").into(),
    }
}

enum Completion<'a> {
    Plan(&'a str),
    /// The theme, put into another language.
    Theme(&'a str),
    /// `careful`: what was written before was of no use.
    Lyrics { grammar: &'a str, long: bool, temperature: &'a str, careful: bool },
}

/// The program that writes lyrics and its model.
#[derive(Debug, PartialEq)]
struct Lyricist { exe: PathBuf, file: PathBuf, model: &'static Model }

/// The library that uses graphics cards, from the program's folder. It lies
/// in a folder of its own: only a run that is meant for a card loads it, so
/// that no graphics driver can keep the processor from writing.
const GRAPHICS: &str = r"vulkan\ggml-vulkan.dll";

/// The newest model that is there whole, in `models`' order; of one model a
/// developer's own pair first. Never the program of one and the model of
/// the other place.
fn lyricist_in(dir: &Path, allow_config: bool, models: [&'static Model; 2]) -> Option<Lyricist> {
    let custom = std::fs::read(dir.join("lyricist.json")).ok().filter(|_| allow_config)
        .and_then(|b| serde_json::from_slice::<[PathBuf; 2]>(&b).ok())
        .filter(|pair| pair.iter().all(|p| p.is_absolute() && p.is_file()));
    let exe = dir.join("lyricist").join("llama-completion.exe");
    models.into_iter().zip([false, true]).find_map(|(model, earlier)| {
        if let Some([exe, file]) = custom.clone().filter(|[_, file]| Model::is_earlier(file) == earlier) {
            return Some(Lyricist { exe, file, model });
        }
        let file = model.in_dir(&dir.join("lyricist"))?;
        (exe.is_absolute() && exe.is_file()).then(|| Lyricist { exe: exe.clone(), file, model })
    })
}

fn lyricist() -> Option<Lyricist> {
    lyricist_in(&tools().ok()?, ams_core::channel::is_dev(), [&lyric_model::MODEL, &lyric_model::EARLIER])
}

pub(crate) fn has_lyricist() -> bool { lyricist().is_some() }

fn turns() -> lyric_model::Turns { lyricist().map_or(lyric_model::MODEL.turns, |l| l.model.turns) }

/// What this run of Sonatina has seen of the graphics card. Not kept: after
/// a new driver or a restart it is tried again.
#[derive(Default)]
struct Seen { refused: AtomicBool, proven: AtomicBool }
static CARD: Seen = Seen { refused: AtomicBool::new(false), proven: AtomicBool::new(false) };

impl Seen {
    /// Until the first word. The first start on a card compiles its
    /// programs (8 s measured) and may read the model from a slow disk.
    fn patience(&self) -> Duration { Duration::from_secs(if self.proven.load(Ordering::Relaxed) { 20 } else { 45 }) }
}

/// What this computer says of itself; the tests have others answer.
trait Computer {
    fn facts(&self, writer: &Lyricist, graphics: bool, flag: &AtomicBool) -> lyric_way::Facts;
    fn cards(&self) -> Vec<lyric_way::Card>;
    /// One of our own models left the card a moment ago.
    fn just_ended(&self) -> bool;
    /// The folder of the program.
    fn folder(&self) -> Option<PathBuf>;
    /// Held by the copy of Sonatina that writes on the card.
    fn lock(&self) -> PathBuf;
}

struct This;
impl Computer for This {
    fn facts(&self, writer: &Lyricist, graphics: bool, flag: &AtomicBool) -> lyric_way::Facts { lyric_way::facts(graphics, || writer.devices(flag)) }
    fn cards(&self) -> Vec<lyric_way::Card> { lyric_way::cards() }
    fn just_ended(&self) -> bool { crate::model_queue::just_ended() }
    fn folder(&self) -> Option<PathBuf> { ams_core::integrity::program_dir() }
    fn lock(&self) -> PathBuf { lyric_run::log_path().with_file_name("lyric-card.lock") }
}

/// A program about to start. Its files of the package were checked and
/// cannot be changed until it has ended.
struct Ready { cmd: Command, held: Vec<ams_core::integrity::Pinned> }
impl From<Command> for Ready {
    fn from(cmd: Command) -> Ready { Ready { cmd, held: Vec::new() } }
}

/// One copy of Sonatina writes on the card at a time. `Err`: another does.
fn card_for_us(path: PathBuf) -> Result<Option<std::fs::File>, ()> {
    let _ = path.parent().map(std::fs::create_dir_all);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    match options.open(path) {
        Ok(file) => Ok(Some(file)),
        // ERROR_SHARING_VIOLATION; anything else is no reason to do without.
        Err(e) if e.raw_os_error() == Some(32) => Err(()),
        Err(_) => Ok(None),
    }
}

impl Lyricist {
    /// The program, and the library for a card, are the ones of the package
    /// (packages only). Before every start, also the one that only lists.
    fn checked(&self, card: bool) -> Result<Vec<ams_core::integrity::Pinned>, Trouble> {
        let library = card.then(|| self.exe.with_file_name(GRAPHICS));
        let mut held = Vec::new();
        for path in [Some(self.exe.clone()), library].into_iter().flatten() {
            held.extend(verify_trial_tool(&path).map_err(|_| Trouble::Damaged)?);
        }
        // Its size was looked at; reading 4 GB for the checksum waits until
        // nothing usable comes from it. Until the run ends it stays as it is.
        held.extend(ams_core::integrity::pin(&self.file));
        Ok(held)
    }

    /// The devices by the program's own names; asked once.
    fn devices(&self, flag: &AtomicBool) -> Vec<lyric_way::Device> {
        static LIST: OnceLock<Vec<lyric_way::Device>> = OnceLock::new();
        if let Some(list) = LIST.get() { return list.clone(); }
        let mut cmd = self.program();
        cmd.env("GGML_BACKEND_PATH", GRAPHICS).arg("--list-devices");
        let mut text = Vec::new();
        let Ok(temp) = tempfile::tempdir() else { return Vec::new() };
        let Ok(_held) = self.checked(true) else { return Vec::new() };
        let limits = Limits { first: None, whole: Duration::from_secs(15) };
        let ran = lyric_run::run(cmd, &temp.path().join("devices"), flag, limits, &mut |data| text.extend_from_slice(data));
        if ran == Err(Trouble::Cancelled) { return Vec::new(); }
        // A driver that hangs or fails here has no devices for us.
        LIST.get_or_init(|| if ran.is_ok() { lyric_way::read_devices(&String::from_utf8_lossy(&text)) } else { Vec::new() }).clone()
    }

    /// Where to write now, and the facts it was decided by.
    fn way(&self, computer: &dyn Computer, seen: &Seen, flag: &AtomicBool) -> (Way, lyric_way::Facts) {
        let graphics = self.model.layers > 0 && !seen.refused.load(Ordering::Relaxed)
            && self.exe.with_file_name(GRAPHICS).is_file()
            // The switch the user's guide names for a driver in trouble.
            && !computer.folder().is_some_and(|dir| dir.join("disable-vulkan.txt").exists());
        let mut facts = computer.facts(self, graphics, flag);
        let mut way = lyric_way::choose(&facts, self.model);
        // For measuring one way: `processor`, `lean` or `Vulkan1:20`.
        if let Some(asked) = ams_core::channel::dev_override("SONATINA_LYRIC_WAY").and_then(|v| v.into_string().ok()) {
            way = match asked.split_once(':') {
                Some((device, layers)) if !seen.refused.load(Ordering::Relaxed) => Way::Card { device: device.into(), layers: layers.parse().unwrap_or(lyric_way::ALL) },
                _ => Way::Processor { copy: asked != "lean", modern: true },
            };
            return (way, facts);
        }
        // The song model's memory may be counted for a moment after its end.
        let until = Instant::now() + Duration::from_secs(2);
        while !facts.devices.is_empty() && !matches!(way, Way::Card { layers: lyric_way::ALL, .. })
            && computer.just_ended() && Instant::now() < until && !flag.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            facts.cards = computer.cards();
            way = lyric_way::choose(&facts, self.model);
        }
        (way, facts)
    }

    /// The program without a user's own settings for it.
    fn program(&self) -> Command {
        let mut cmd = Command::new(&self.exe);
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("LLAMA_") || upper.starts_with("GGML_") { cmd.env_remove(name); }
        }
        cmd.env("CUDA_VISIBLE_DEVICES", "-1");
        cmd
    }

    /// The model's file is not the one it should be. Its size is looked at
    /// before every use; all 4 GB are read (3 s or more) only when nothing
    /// usable came, and once.
    fn damaged(&self, flag: &AtomicBool) -> bool {
        static WHOLE: AtomicBool = AtomicBool::new(false);
        struct Until<'a>(std::fs::File, &'a AtomicBool);
        impl std::io::Read for Until<'_> {
            fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
                if self.1.load(Ordering::Relaxed) { return Err(std::io::Error::other("cancelled")); }
                self.0.read(into)
            }
        }
        if self.model.sha256.is_empty() || WHOLE.load(Ordering::Relaxed) { return false; }
        let Ok(file) = std::fs::File::open(&self.file) else { return true };
        let Ok(found) = ams_core::integrity::sha256_hex(Until(file, flag)) else { return false };
        WHOLE.store(found == self.model.sha256, Ordering::Relaxed);
        found != self.model.sha256
    }

    fn command(&self, way: &Way, mode: &Completion<'_>, prompt: &str, threads: usize) -> Command {
        let mut cmd = self.program();
        cmd.args(["--offline", "-m"]).arg(&self.file)
            .args(["-c", "3072", "-b", "256", "-ub", "256", "-fit", "off", "--no-warmup", "-t", &threads.to_string()])
            .args(["--no-display-prompt", "--single-turn", "--no-conversation"]);
        match way {
            // Without cooperative matrices: with them the first start takes
            // 35 s instead of 8, later ones the same, and another model
            // wrote noise.
            Way::Card { device, layers } => cmd.env("GGML_BACKEND_PATH", GRAPHICS)
                .env("GGML_VK_DISABLE_COOPMAT", "1").env("GGML_VK_DISABLE_COOPMAT2", "1")
                .args(["-dev", device, "-ngl", &layers.to_string()]),
            Way::Processor { copy, .. } => {
                if !copy { cmd.arg("--no-repack"); }
                cmd.args(["-dev", "none", "-ngl", "0"])
            }
        };
        // The grammar on the command line, not as a file: llama.cpp opens a
        // grammar file by a path in the old code page, which fails for many
        // user names.
        match mode {
            Completion::Plan(grammar) => cmd.args(["--grammar", grammar, "--temp", "0", "-n", "24"]),
            Completion::Theme(grammar) => cmd.args(["--grammar", grammar, "--temp", "0", "-n", "160"]),
            Completion::Lyrics { grammar, long, temperature, .. } => cmd.args([
                "--grammar", grammar, "--temp", temperature, "-n", if *long { "1280" } else { "640" },
            ]),
        };
        cmd.arg("-p").arg(prompt);
        cmd
    }
}

/// How long `way` may take. A plan must not block other jobs as long as a
/// whole lyric when a program hangs.
fn limits(way: &Way, lyric: bool, seen: &Seen) -> Limits {
    let secs = Duration::from_secs;
    match way {
        Way::Card { .. } => Limits { first: Some(seen.patience()), whole: seen.patience() + secs(if lyric { 60 } else { 15 }) },
        Way::Processor { modern, .. } => Limits { first: None, whole: secs(if lyric { 300 } else { 90 }) * if *modern { 1 } else { 2 } },
    }
}

/// What the program says on `way`; when a graphics card stays silent, fails
/// or writes nothing, once more on `spare`, and from then on always there.
/// Where the second copy did not fit into the memory after all, once more
/// without it. Each program has ended before the next one starts.
fn answer(way: Way, spare: Way, start: &dyn Fn(&Way) -> Result<Ready, Trouble>, limits: &dyn Fn(&Way) -> Limits, seen: &Seen, flag: &AtomicBool) -> Result<String, Trouble> {
    let once = |way: &Way| {
        #[cfg(test)]
        tests::TRIED.with_borrow_mut(|all| all.push(way.clone()));
        let temp = tempfile::tempdir().map_err(|e| Trouble::Failed(e.to_string()))?;
        let mut text = Vec::new();
        let Ready { cmd, held } = start(way)?;
        let ran = lyric_run::run(cmd, &temp.path().join("reply.txt"), flag, limits(way), &mut |data| text.extend_from_slice(data));
        drop(held);
        ran?;
        // A token limit can split a UTF-8 character. Reject damaged output in
        // the lyric validator so a single retry can recover it.
        Ok(String::from_utf8_lossy(&text).into_owned())
    };
    let on_processor = |way: &Way| match (once(way), way) {
        (Err(Trouble::Failed(_)), Way::Processor { copy: true, modern }) => once(&Way::Processor { copy: false, modern: *modern }),
        (result, _) => result,
    };
    if let Way::Card { .. } = way {
        match once(&way) {
            Err(Trouble::Cancelled) => return Err(Trouble::Cancelled),
            Ok(text) if text.split("[end of text]").next().is_some_and(|t| !t.trim().is_empty()) => {
                seen.proven.store(true, Ordering::Relaxed);
                return Ok(text);
            }
            _ => seen.refused.store(true, Ordering::Relaxed),
        }
        return on_processor(&spare);
    }
    on_processor(&way)
}

fn complete(prompt: &str, mode: Completion<'_>, flag: &AtomicBool) -> Result<String, String> {
    let writer = lyricist().ok_or_else(why_no_lyricist)?;
    complete_on(&This, &CARD, &writer, prompt, mode, flag).map_err(said)
}

fn complete_on(computer: &dyn Computer, seen: &Seen, writer: &Lyricist, prompt: &str, mode: Completion<'_>, flag: &AtomicBool) -> Result<String, Trouble> {
    if matches!(mode, Completion::Lyrics { careful: true, .. }) { seen.refused.store(true, Ordering::Relaxed); }
    let (mut way, facts) = writer.way(computer, seen, flag);
    let spare = lyric_way::processor(&facts, writer.model);
    let mut card = None;
    if let Way::Card { .. } = way {
        match card_for_us(computer.lock()) {
            Ok(lock) => { card = lock; crate::model_queue::on_card(); }
            Err(()) => way = spare.clone(),
        }
    }
    let start = |way: &Way| {
        let held = writer.checked(matches!(way, Way::Card { .. }))?;
        Ok(Ready { cmd: writer.command(way, &mode, prompt, lyric_way::threads(&facts)), held })
    };
    let lyric = matches!(mode, Completion::Lyrics { .. });
    let result = answer(way, spare, &start, &|way| limits(way, lyric, seen), seen, flag);
    drop(card);
    result
}

// No free-form program, command, filename or external URL comes from the
// planner. Only the fixed actions and supported languages are accepted.
fn plan_request(caption: &str, flag: &AtomicBool) -> Result<String, String> {
    let grammar = r#"root ::= ("song" | "instrumental" | "lyrics" | "compose" | "arrange" | "backing") " " ("auto" | "zh" | "en" | "ja" | "ko" | "de" | "fr" | "es" | "pt" | "yue")"#;
    // The instructions and examples are Simplified: so is the request.
    let subject: String = hanzi::simplified(caption).chars().filter(|c| !matches!(c,'<'|'>'|'\0')).take(700).collect();
    let turns = turns();
    let prompt = format!("{}判断音乐创作任务和歌词语言，只输出两个代码。整首歌或普通主题=song（只提到乐器或风格也是song），明确不要人声的纯音乐=instrumental，只写歌词=lyrics，根据给定歌词谱曲=compose，改编已有歌曲=arrange，将原曲改编为纯音乐=backing。未指定语言=auto。例：写一首英语摇滚歌曲 → song en。要求：{subject}{}", turns.user, turns.model);
    let out = complete(&prompt, Completion::Plan(grammar), flag)?;
    Ok(out.split("[end of text]").next().unwrap_or("").trim().to_owned())
}

fn write_song(caption: &str, language: &str, form: Option<Form>, secs: f32, flag: &AtomicBool) -> Result<String, String> {
    write_song_by(&lyricist().ok_or_else(why_no_lyricist)?, caption, language, form, secs, flag, complete)
}

fn write_song_by(writer: &Lyricist, caption: &str, language: &str, form: Option<Form>, secs: f32, flag: &AtomicBool,
                 ask: impl Fn(&str, Completion<'_>, &AtomicBool) -> Result<String, String>) -> Result<String, String> {
    let result = write_song_with(caption, language, form, secs, flag, writer.model, ask);
    if result.is_err() && !flag.load(Ordering::Relaxed) && writer.damaged(flag) { return Err(tr("Sonatina 的程序文件已损坏。").into()); }
    result
}

/// `ask` is the text model ([`complete`]); the tests answer for it.
fn write_song_with(caption: &str, language: &str, form: Option<Form>, secs: f32, flag: &AtomicBool, model: &Model,
                   ask: impl Fn(&str, Completion<'_>, &AtomicBool) -> Result<String, String>) -> Result<String, String> {
    use crate::lyric_language::{self as own, Length};
    // The model writes Chinese in Simplified, or in a mixture when asked
    // for Traditional: it is asked in the script it knows, and what comes
    // back is converted.
    let written = |words: String| form.map_or(words.clone(), |form| hanzi::convert(&words, form));
    let language = own::code(language);
    let length = Length::of(secs);
    let clear = |text: &str, most: usize| text.chars().filter(|c| !matches!(c,'<'|'>'|'\0')).take(most).collect::<String>();
    let mut theme = clear(&hanzi::simplified(caption), 400);
    if let Some((prompt, grammar)) = own::translation(&model.turns, &theme, language).filter(|_| model.translates) {
        // Without it the theme goes as the user wrote it: the check below
        // still holds.
        if let Ok(answer) = ask(&prompt, Completion::Theme(&grammar), flag) {
            let answer = clear(answer.split("[end of text]").next().unwrap_or_default(), 400);
            if answer.chars().any(char::is_alphabetic) { theme = answer.trim().to_string(); }
        }
        if flag.load(Ordering::Relaxed) { return Err(String::new()); }
    }
    let opens = !model.translates && own::opens_with_theme(&theme, language);
    let prompt = own::prompt(&model.turns, language, &theme, length, opens);
    // The opening [verse] is already in the prompt. The grammar gives the
    // sections and lines, or the model repeats the pair until its token cap.
    let grammar = own::grammar(language, length, opens);
    let long = length == Length::Long;
    // The languages this model knows less well do better a little colder.
    let first = match language { "zh" | "yue" | "en" => "0.78", "ja" => "0.7", _ => "0.6" };
    let mut spare = None;
    for (attempt, temperature) in [first, "0.65", "0.5"].into_iter().enumerate() {
        // Never again for a cancelled request or a missing or failed
        // program, and a third time only when nothing could be used.
        if flag.load(Ordering::Relaxed) { return Err(String::new()); }
        if attempt == 2 && spare.is_some() { break; }
        // Two answers without any use may be the graphics card's fault:
        // the last is asked for on the processor.
        let answer = ask(&prompt, Completion::Lyrics { grammar: &grammar, long, temperature, careful: attempt == 2 }, flag)?;
        // The theme in the lyric's language is not part of the lyric.
        let answer = if opens { answer.split_once("[verse]").map_or("", |(_, words)| words) } else { &answer };
        // A text in another language is never shown, whatever its form.
        let Some(words) = clean_lyrics(answer).filter(|words| own::fits(words, language)) else { continue };
        if own::complete(&words, length) { return Ok(written(words)); }
        spare = Some(words);
    }
    spare.map(written).ok_or_else(|| tr("本地模型未返回有效结果。").into())
}

fn clean_lyrics(output: &str) -> Option<String> {
    let text = output.split("[end of text]").next()?.split("<｜end").next()?.split("<turn|>").next()?.trim().trim_start_matches("[verse]").trim();
    let mut result = String::from("[verse]");
    let mut sung = 0;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()).take(48) {
        if line.contains('<') || line.starts_with("~~~") || line.contains('\u{fffd}') { return None; }
        if line.starts_with('[') {
            if !line.ends_with(']') { return None; }
            result.push('\n');
        } else {
            if !line.chars().any(char::is_alphanumeric) { return None; }
            sung += 1;
        }
        result.push('\n');
        result.push_str(line);
    }
    (sung >= 2 && result.chars().count() <= 3400).then_some(result)
}

fn usable_line(t: &str) -> bool {
    let line = hanzi::simplified(t.trim().trim_start_matches(['(', '[', '（'])).to_lowercase();
    // A standalone label often hallucinated during instrumental intros.
    if line.trim_end_matches([')', ']', '）']).trim() == "zither harp" { return false; }
    if ["字幕", "subtitles", "thanks for watching", "感谢观看", "谢谢观看", "music]", "音乐]"].iter().any(|s| line.starts_with(s)) { return false; }
    let letters: Vec<_> = line.chars().filter(|c| c.is_alphanumeric()).collect();
    if letters.is_empty() || letters.len() > 300 { return false; }
    !(1..=6).any(|n| letters.len() >= (n * 5).max(8) && letters[n..].iter().zip(&letters).all(|(a,b)| a == b))
}

/// The two files the recogniser reads, and their sizes.
pub(crate) const ASR_WEIGHTS: [(&str, u64); 2] = [("Qwen3-ASR-1.7B-Q8_0.gguf", 2165034944), ("mmproj-Qwen3-ASR-1.7B-Q8_0.gguf", 355709344)];

/// What this computer has for recognising lyrics.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Recognizer { Ready, NoModel, NoRuntime }

pub(crate) fn recognizer() -> Recognizer {
    let dir = tools().ok().filter(|_| ams_infer::compose::Setup::detect().python.is_ok());
    look(dir.as_deref(), &ASR_WEIGHTS)
}

/// The program that runs the model, and the script that drives it.
fn asr_programs(tools: &Path) -> Option<(PathBuf, PathBuf)> {
    let server = tools.join("qwen3-asr/runtime/llama-server.exe");
    let script = tools.parent()?.join("workers/qwen_asr.py");
    (server.is_file() && script.is_file()).then_some((server, script))
}

fn look(tools: Option<&Path>, files: &[(&str, u64)]) -> Recognizer {
    let Some(dir) = tools.filter(|d| asr_programs(d).is_some()) else { return Recognizer::NoRuntime };
    let models = std::fs::read(dir.join("qwen_asr.json")).ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("models")?.as_str().map(PathBuf::from))
        .unwrap_or_else(|| dir.join("qwen3-asr/speech/qwen3-asr-1.7b"));
    if holds(&models, files) { Recognizer::Ready } else { Recognizer::NoModel }
}

/// Both files, whole, directly in this folder.
pub(crate) fn holds(folder: &Path, files: &[(&str, u64)]) -> bool {
    files.iter().all(|(name, size)| folder.join(name).metadata().is_ok_and(|m| m.is_file() && m.len() == *size))
}

#[test]
fn a_missing_recogniser_is_told_from_missing_model_files() {
    let root = tempfile::tempdir().unwrap();
    let tools = root.path().join("tools");
    let files = [("a.gguf", 3u64), ("b.gguf", 2)];
    assert_eq!(look(None, &files), Recognizer::NoRuntime);
    std::fs::create_dir_all(tools.join("qwen3-asr/runtime")).unwrap();
    std::fs::create_dir_all(tools.join("qwen3-asr/speech/qwen3-asr-1.7b")).unwrap();
    std::fs::create_dir_all(root.path().join("workers")).unwrap();
    // The model alone is of no use: a folder is not what is missing.
    let models = tools.join("qwen3-asr/speech/qwen3-asr-1.7b");
    std::fs::write(models.join("a.gguf"), b"abc").unwrap();
    std::fs::write(models.join("b.gguf"), b"ab").unwrap();
    assert_eq!(look(Some(&tools), &files), Recognizer::NoRuntime);
    std::fs::write(tools.join("qwen3-asr/runtime/llama-server.exe"), b"").unwrap();
    assert_eq!(look(Some(&tools), &files), Recognizer::NoRuntime);
    std::fs::write(root.path().join("workers/qwen_asr.py"), b"").unwrap();
    assert_eq!(look(Some(&tools), &files), Recognizer::Ready);
    // A download cut short is not the model.
    std::fs::write(models.join("b.gguf"), b"a").unwrap();
    assert_eq!(look(Some(&tools), &files), Recognizer::NoModel);
    // Files kept elsewhere, as chosen earlier.
    let other = root.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(tools.join("qwen_asr.json"), serde_json::to_vec(&serde_json::json!({"models": other})).unwrap()).unwrap();
    assert_eq!(look(Some(&tools), &files), Recognizer::NoModel);
    for (name, bytes) in [("a.gguf", b"abc".as_slice()), ("b.gguf", b"ab")] { std::fs::write(other.join(name), bytes).unwrap(); }
    assert!(holds(&other, &files));
    assert_eq!(look(Some(&tools), &files), Recognizer::Ready);
}

/// What the recogniser heard: when, what, and in which language (a code,
/// or `auto` when it named none).
type Segments = Vec<(f64, String, String)>;

fn transcribe(vocals: &Path, lang: &str, selected: Option<&Path>, flag: &AtomicBool, progress: &AtomicU32) -> Result<Segments, String> {
    let dir = tools()?;
    let absent = || tr("未安装本地歌词工具。").to_string();
    let config = dir.join("qwen_asr.json");
    let (server, script) = asr_programs(&dir).ok_or_else(absent)?;
    let python = ams_infer::compose::Setup::detect().python.map_err(|_| absent())?;
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let input = temp.path().join("voice.wav");
    let output = temp.path().join("segments.json");
    let mut cmd = Command::new(&python);
    let prepare = || -> ams_core::Result<()> {
        let mut reader = ams_media::MediaReader::open(vocals)?;
        let channels = reader.info().channels as usize;
        let mut resampler = ams_dsp::StreamResampler::new(reader.info().sample_rate, 16000, 1)?;
        let mut samples = Vec::new();
        let mut mono = Vec::new();
        while let Some(chunk) = reader.next_chunk()? {
            if flag.load(Ordering::Relaxed) { return Ok(()); }
            mono.clear();
            mono.extend(chunk.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
            resampler.push(&mono, &mut samples)?;
        }
        resampler.finish(&mut samples)?;
        let audio = ams_core::AudioBuffer { samples, sample_rate: 16000, channels: 1 };
        ams_media::write_wav(&input, &audio, ams_media::BitDepth::I16, false)?;
        Ok(())
    };
    prepare().map_err(|e| e.to_string())?;
    if flag.load(Ordering::Relaxed) { return Err(String::new()); }
    let _python = verify_trial_tool(&python)?;
    let _worker = verify_trial_tool(&script)?;
    let _manifest = verify_trial_tool(&script.with_file_name("qwen_asr_manifest.json"))?;
    let _server = verify_trial_tool(&server)?;
    cmd.args(["-I","-B","-X","utf8"]).arg(script).arg(config).arg(&input).arg(crate::chinese::model_code(lang)).arg(&output).arg("--watch");
    if let Some(folder) = selected { cmd.arg("--models").arg(folder); }
    let mut lines = ProgressLines::default();
    let limits = Limits { first: None, whole: Duration::from_secs(600) };
    // The recogniser may use the card.
    crate::model_queue::on_card();
    lyric_run::run(cmd, &temp.path().join("log"), flag, limits, &mut |data| lines.push(data, progress)).map_err(said)?;
    let result = std::fs::read(output).map_err(|e| e.to_string())?;
    read_segments(&result)
}

fn read_segments(json: &[u8]) -> Result<Segments, String> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Segment {
        Named(f64, String, String),
        /// From a worker that does not say the language.
        Plain(f64, String),
    }
    let segments: Vec<Segment> = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    Ok(segments.into_iter().map(|segment| match segment {
        Segment::Named(start, text, code) => (start, text, code),
        Segment::Plain(start, text) => (start, text, "auto".to_string()),
    }).collect())
}

/// The recognised lines as LRC, Chinese ones in the script the user reads
/// (`form` gives it for a language code). The recogniser writes Simplified,
/// now and then Traditional, whatever the song is. The whole song gets one
/// script; a Japanese or Korean line in it is never converted. Chinese
/// characters whose language it did not say (it says none for a few words
/// between pauses) are Chinese unless the song has such a line.
fn recognized(mut segments: Segments, picked: &str, form: impl Fn(&str) -> Option<Form>) -> Result<String, String> {
    use ams_sing::reading::{script_of, Script};
    let chinese = |code: &str| matches!(code, "zh" | "yue");
    name_by_script(&mut segments);
    let count = |wanted: &str| segments.iter().filter(|(_, _, code)| code == wanted).count();
    let (mandarin, cantonese, theirs) = (count("zh"), count("yue"), count("ja") + count("ko"));
    let code = if picked != "auto" { picked } else if cantonese > mandarin { "yue" } else { "auto" };
    if let Some(form) = form(code) {
        let mut ours: Vec<_> = segments.iter_mut()
            .filter(|(_, text, code)| chinese(code) || (theirs == 0 && script_of([text.as_str()]) == Some(Script::Chinese)))
            .map(|(_, text, _)| text).collect();
        // Together: a line may only show in the others what it is.
        let words = hanzi::convert_lines(ours.iter().map(|text| text.as_str()), form);
        for (text, words) in ours.iter_mut().zip(words) {
            **text = words;
        }
    }
    let mut lyrics = ams_project::Lyrics { lines: Vec::new(), provenance: ams_core::Provenance::Measured, source: "Qwen3-ASR-1.7B".into() };
    for (start, text, _) in segments {
        if start.is_finite() && start >= 0. && usable_line(&text) &&
            lyrics.lines.last().is_none_or(|line| start > line.start) {
            lyrics.lines.push(ams_project::LyricLine { start, end: None, text });
        }
    }
    if lyrics.lines.is_empty() || lyrics.lines.len() > 2000 {
        return Err(tr("本地模型未返回有效结果。").to_string());
    }
    Ok(ams_sing::to_lrc(&lyrics))
}

/// The recogniser may give a phrase the language of the one before it: a
/// Chinese line after English ones is "en". What a phrase is written in
/// says more. 夜空 alone may be Chinese or Japanese: in a song with kana it
/// is Japanese, and must not be rewritten as Chinese.
fn name_by_script(segments: &mut Segments) {
    let script = |text: &str| ams_infer::compose::guess_language(text);
    let count = |code: &str| segments.iter().filter(|(_, text, _)| script(text) == Some(code)).count();
    let japanese = count("ja") >= count("zh").max(1);
    for (_, text, code) in segments.iter_mut() {
        let own = match (script(text), code.as_str()) {
            (Some("zh"), "ja") => continue,
            (Some("zh"), _) if japanese && ams_sing::letters::kanji_only(text) => "ja",
            (Some("zh"), "zh" | "yue" | "auto") => continue,
            (Some(own), _) => own,
            _ => continue,
        };
        *code = own.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyric_model::{EARLIER, MODEL};

    /// `words` as the answer to `prompt`: after the theme when it was asked
    /// for first.
    fn reply(prompt: &str, words: &str) -> String {
        if prompt.ends_with("[theme]\n") { format!("Bahnhof, 駅, 역\n\n[verse]\n{words} [end of text]") } else { words.into() }
    }

    /// A stand-in for the recogniser that does what the real one did with a
    /// German and with a Spanish song: every reading is right, but called
    /// English, and a phrase it is told is English comes back translated.
    #[test]
    fn a_song_left_to_auto_is_not_translated() {
        let python = std::env::var_os("AMS_TEST_PYTHON").map(PathBuf::from)
            .or_else(|| Command::new("python").arg("--version").output().ok()?.status.success().then(|| PathBuf::from("python")));
        let Some(python) = python else { return eprintln!("skipped: no Python (set AMS_TEST_PYTHON)") };
        let script = r#"
import sys; sys.path.insert(0, sys.argv[1])
import qwen_asr as q
def run(phrases, name, lang="auto", english="The rain falls."):
    told = []
    def decode(endpoint, samples, lang, allow_split=True, scored=False, detected=None):
        whole = len(samples) > q.RATE*4
        if whole:
            if detected is not None: detected.append(name)
            return " ".join(phrases)
        told.append(lang)
        text = phrases[len(told)-1]
        return (english if lang == "en" and name == "en" and q.spoken(" ".join(phrases)) != "en" else text, 0.)
    q.decode = decode
    parts = [(i*100, i*2*q.RATE, i*2*q.RATE+q.RATE) for i in range(len(phrases))]
    out = q.accurate(None, [0]*(q.RATE*2*len(phrases)+9000), lang, parts, lambda n, total: None)
    return [text for _,text,_ in out], {code for _,_,code in out}, set(told)
songs = dict(
    de=["Der Regen fällt auf die Stadt", "und ich gehe langsam durch die Nacht", "Morgen bin ich wieder da"],
    es=["La lluvia cae sobre la ciudad", "y tu canción me vuelve a hablar", "Mañana voy a regresar"],
    fr=["La rue est vide et la pluie tombe", "je marche encore dans la nuit", "Ta voix me suit"],
    pt=["A chuva cai sobre a cidade", "e eu não sei para onde ir", "Amanhã vou voltar"],
    en=["The rain is falling on the street", "and I will wait for you", "Hold the night a little longer"],
    ja=["駅のホームに風が吹く", "君の声をまだ覚えている", "今夜もひとり"],
    ko=["비가 그친 역 앞에서", "너를 기다리던 그 밤", "오늘도 나는 걸어가"],
    zh=["窗外的雨慢慢落下来", "你留的灯还没有关", "我把思念唱给远方听"])
for code, words in songs.items():
    for name in ("en", code):
        got = run(words, name)
        assert got == (words, {code}, {code}), (code, name, got)
assert run(songs["de"], "de", "de") == (songs["de"], {"de"}, {"de"})
# Cantonese and Japanese in Chinese characters stay what the model says.
assert q.spoken("東京夜景", "ja") == "ja" and q.spoken("你留的灯", "yue") == "yue" and q.spoken("你留的灯", "en") == "zh"
# A song in two languages: each phrase is told by itself.
both = songs["en"][:2] + songs["zh"][:2]
assert q.languages([(" ".join(both), "en")]) == ["auto"]
assert q.languages([(songs["en"][1]+" "+songs["en"][0], "en"), (songs["zh"][0], "en"), ("La", "en")]) == ["en", "zh", "auto"]
# A breath between German phrases is not Chinese.
assert q.languages([(songs["de"][1]+" "+songs["de"][0], "en"), ("嗯", "zh")]) == ["de", "de"]
assert q.languages([(songs["de"][1]+" "+songs["de"][0], "en"), ("Ah", "zh")]) == ["de", "de"]
"#;
        let workers = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workers");
        let ran = Command::new(python).args(["-I", "-B", "-X", "utf8", "-c", script]).arg(workers).output().unwrap();
        assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    }

    /// As the real recogniser named the phrases of a song in two languages.
    #[test]
    fn phrases_named_after_their_neighbour_are_still_converted() {
        let heard = |lines: &[(&str, &str)]| -> Segments {
            lines.iter().enumerate().map(|(i, (text, code))| (i as f64 * 4., text.to_string(), code.to_string())).collect()
        };
        let mixed = recognized(heard(&[("Every heartbeat makes us stronger.", "en"), ("窗外的雨慢慢落下来。", "en"), ("你留的灯还没有关。", "zh"), ("Fading slow.", "zh")]), "auto", |_| Some(Form::Taiwan)).unwrap();
        assert!(mixed.contains("窗外的雨慢慢落下來") && mixed.contains("還沒有關") && mixed.contains("Fading slow"), "{mixed}");
        // Kanji alone, in a Japanese song and named Chinese, stay Japanese.
        let song = recognized(heard(&[("駅のホームに風が吹く", "ja"), ("会社帰", "zh"), ("今夜もひとりで歩いていく", "ja")]), "auto", |_| Some(Form::Taiwan)).unwrap();
        assert!(song.contains("会社帰"), "{song}");
        let korean = recognized(heard(&[("비가 그친 역 앞에서", "zh"), ("국회 國会", "zh")]), "auto", |_| Some(Form::Simplified)).unwrap();
        assert!(korean.contains("國会"), "{korean}");
    }

    thread_local! { pub(super) static TRIED: std::cell::RefCell<Vec<Way>> = const { std::cell::RefCell::new(Vec::new()) }; }

    static NEW: Model = Model { file: "new.gguf", size: 1, ..MODEL };
    static OLD: Model = Model { file: "Spark-old.gguf", size: 1, ..EARLIER };

    #[test]
    fn missing_configured_model_uses_local_pair_and_trial_ignores_config() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let custom = [dir.join("custom.exe"),dir.join("moved.gguf")];
        let find = |config| lyricist_in(dir, config, [&NEW, &OLD]);
        std::fs::write(dir.join("lyricist.json"), serde_json::to_vec(&custom).unwrap()).unwrap();
        std::fs::write(&custom[0], b"x").unwrap();
        assert_eq!(find(true), None);
        std::fs::create_dir(dir.join("lyricist")).unwrap();
        let exe = dir.join("lyricist").join("llama-completion.exe");
        let local = |model: &'static Model| Some(Lyricist { exe: exe.clone(), file: dir.join("lyricist").join(model.file), model });
        std::fs::write(&exe, b"x").unwrap();
        // Neither model: said on the page, nothing is started.
        assert_eq!(find(true), None);
        // An update that brought no new model: the old one goes on.
        std::fs::write(dir.join("lyricist").join(OLD.file), b"x").unwrap();
        assert_eq!(find(true), local(&OLD));
        // The new one half copied: still the old one.
        std::fs::write(dir.join("lyricist").join(NEW.file), b"").unwrap();
        assert_eq!(find(true), local(&OLD));
        std::fs::write(dir.join("lyricist").join(NEW.file), b"x").unwrap();
        assert_eq!(find(true), local(&NEW));
        std::fs::write(&custom[1],b"x").unwrap();
        assert_eq!(find(true), Some(Lyricist { exe: custom[0].clone(), file: custom[1].clone(), model: &NEW }));
        assert_eq!(find(false), local(&NEW));
        // A developer's pair with the old model does not hide the new one.
        let earlier = [custom[0].clone(), dir.join("Spark-X.gguf")];
        std::fs::write(&earlier[1], b"x").unwrap();
        std::fs::write(dir.join("lyricist.json"), serde_json::to_vec(&earlier).unwrap()).unwrap();
        assert_eq!(find(true), local(&NEW));
        std::fs::remove_file(dir.join("lyricist").join(NEW.file)).unwrap();
        assert_eq!(find(true), Some(Lyricist { exe: earlier[0].clone(), file: earlier[1].clone(), model: &OLD }));
        assert_eq!(find(false), local(&OLD));
    }
    #[test]
    fn rejects_caption_and_loop_noise() {
        assert!(!usable_line("ʰʰʰʰʰʰʰʰʰʰʰʰʰʰʰʰʰ"));
        assert!(!usable_line("(字幕: Example)"));
        assert!(!usable_line("Zither Harp"));
        assert!(usable_line("Zither harp and strings"));
        assert!(usable_line("我背着吉他"));
        for caption in ["感谢观看", "感謝觀看", "谢谢观看", "謝謝觀看", "[音樂]"] {
            assert!(!usable_line(caption), "{caption}");
        }
    }

    fn heard(lines: &[(&str, &str)]) -> Segments {
        lines.iter().enumerate().map(|(i, (text, code))| (i as f64 + 1.0, text.to_string(), code.to_string())).collect()
    }

    /// The recogniser answers in Simplified: what the user gets is in the
    /// script that was chosen, and only what is Chinese is converted.
    #[test]
    fn recognised_chinese_comes_in_the_script_that_was_chosen() {
        let song = [("头发被风吹乱了", "zh"), ("我只有你 皇后", "zh"), ("一只", "zh"), ("oh yeah", "auto")];
        let lrc = |lines: &[(&str, &str)], picked: &str, form: Option<Form>| recognized(heard(lines), picked, |_| form).unwrap();
        assert_eq!(lrc(&song, "zh-hant", Some(Form::Taiwan)), "[00:01.00]頭髮被風吹亂了\n[00:02.00]我只有你 皇后\n[00:03.00]一隻\n[00:04.00]oh yeah\n");
        assert_eq!(lrc(&song, "auto", Some(Form::Taiwan)), lrc(&song, "zh-hant", Some(Form::Taiwan)));
        assert_eq!(lrc(&song, "auto", None), "[00:01.00]头发被风吹乱了\n[00:02.00]我只有你 皇后\n[00:03.00]一只\n[00:04.00]oh yeah\n");
        // The other way round: Traditional heard, Simplified chosen.
        assert_eq!(lrc(&[("頭髮被風吹亂了", "zh"), ("皇后的裙襬", "zh")], "zh", Some(Form::Simplified)), "[00:01.00]头发被风吹乱了\n[00:02.00]皇后的裙摆\n");
        // Cantonese in Hong Kong's forms.
        assert_eq!(lrc(&[("我哋喺呢里听着歌", "yue")], "yue", Some(Form::HongKong)), "[00:01.00]我哋喺呢裏聽着歌\n");
        // Without a language named, a song all in Chinese characters is Chinese.
        assert_eq!(lrc(&[("听见了", "auto"), ("在这里", "auto")], "auto", Some(Form::Taiwan)), "[00:01.00]聽見了\n[00:02.00]在這裡\n");
        // A Japanese song, its line without kana included, stays as heard.
        let japanese = [("国の歌を聞く", "ja"), ("会社国学", "ja"), ("来世", "auto")];
        assert_eq!(lrc(&japanese, "auto", Some(Form::Taiwan)), "[00:01.00]国の歌を聞く\n[00:02.00]会社国学\n[00:03.00]来世\n");
        // Beside Chinese lines too.
        assert_eq!(lrc(&[("听见了", "zh"), ("会社国学", "ja")], "auto", Some(Form::Taiwan)), "[00:01.00]聽見了\n[00:02.00]会社国学\n");
        // Which language decides the script of an open choice.
        let asked = std::cell::RefCell::new(Vec::new());
        for lines in [vec![("听", "yue"), ("歌", "yue"), ("好听", "zh")], vec![("好听", "zh")]] {
            recognized(heard(&lines), "auto", |code| { asked.borrow_mut().push(code.to_string()); None }).unwrap();
        }
        assert_eq!(*asked.borrow(), ["yue", "auto"]);
    }

    /// A line in another language beside them does not leave the unnamed
    /// lines of a Chinese song in Simplified.
    #[test]
    fn unnamed_chinese_lines_are_converted_beside_another_language() {
        let lrc = |lines: &[(&str, &str)], form: Form| {
            let lrc = recognized(heard(lines), "auto", |_| Some(form)).unwrap();
            lrc.lines().map(|line| line.split_once(']').unwrap().1.to_string()).collect::<Vec<_>>()
        };
        let song = [("头发乱了", "auto"), ("我还在这里等着你回来", "zh"), ("I love you baby don't go", "en"), ("听见了吗", "auto"), ("I love you 宝贝", "en"), ("oh yeah", "auto")];
        assert_eq!(lrc(&song, Form::Taiwan), ["頭髮亂了", "我還在這裡等著你回來", "I love you baby don't go", "聽見了嗎", "I love you 寶貝", "oh yeah"]);
        // The Cantonese lines tell what the plain ones of the song are.
        let song = [("我哋喺度唱歌", "yue"), ("食完饭一齐去行吓街", "zh"), ("I miss you", "en"), ("今晚松晒领带", "auto")];
        assert_eq!(lrc(&song, Form::HongKong), ["我哋喺度唱歌", "食完飯一齊去行吓街", "I miss you", "今晚鬆晒領帶"]);
        // With Japanese or Korean in the song an unnamed line may be theirs.
        for other in [("夜の街を歩く", "ja"), ("너를 기다려", "ko")] {
            assert_eq!(lrc(&[("听见了吗", "zh"), other, ("会社国学", "auto"), ("你还在", "zh")], Form::Taiwan), ["聽見了嗎", other.0, "会社国学", "你還在"]);
        }
    }

    #[test]
    fn the_worker_may_or_may_not_name_the_language() {
        let named = read_segments("[[1.5,\"听见了\",\"zh\"],[4,\"\",\"auto\"]]".as_bytes()).unwrap();
        assert_eq!(named, [(1.5, "听见了".to_string(), "zh".to_string()), (4.0, String::new(), "auto".to_string())]);
        let plain = read_segments("[[1.5,\"听见了\"]]".as_bytes()).unwrap();
        assert_eq!(recognized(plain, "zh-hant", |_| Some(Form::Taiwan)).unwrap(), "[00:01.50]聽見了\n");
        assert!(read_segments(b"[[1.5]]").is_err());
    }

    /// A text model that answers in Simplified, or in a mixture.
    #[test]
    fn ai_lyrics_come_in_the_script_that_was_chosen() {
        let flag = AtomicBool::new(false);
        let prompts = std::cell::RefCell::new(Vec::new());
        let write = |answer: &str, caption: &str, language: &str, form: Option<Form>| {
            write_song_with(caption, language, form, 60., &flag, &MODEL, |prompt, _, _| {
                prompts.borrow_mut().push(prompt.to_string());
                Ok(reply(prompt, answer))
            }).unwrap()
        };
        let answer = "头发被风吹乱\n雨落在这里\n我只有你\n一只船\n\n[chorus]\n听著鐘声\n心里的灯\n别走\n干杯";
        let traditional = "[verse]\n頭髮被風吹亂\n雨落在這裡\n我只有你\n一隻船\n\n[chorus]\n聽著鐘聲\n心裡的燈\n別走\n乾杯";
        assert_eq!(write(answer, "關於雨的歌", "繁體中文", Some(Form::Taiwan)), traditional);
        assert!(prompts.borrow()[0].contains("用中文写") && prompts.borrow()[0].contains("关于雨的歌"), "{:?}", prompts.borrow());
        let back = write(traditional, "雨", "简体中文", Some(Form::Simplified));
        assert!(back.starts_with("[verse]\n头发被风吹乱\n雨落在这里") && back.ends_with("别走\n干杯"), "{back}");
        // The second try (a malformed first answer) is converted as well.
        let retry = write("头发\n这里", "雨", "繁體中文", Some(Form::Taiwan));
        assert_eq!(retry, "[verse]\n頭髮\n這裡");
        let japanese = "夜の国\n会いたい\n雨の歌\n遠い声\n\n[chorus]\n国の歌\n声\n会う\n来る";
        assert_eq!(write(japanese, "雨", "日本語", None), format!("[verse]\n{japanese}"));
    }
    /// Eight lines per language, as the model wrote them.
    const VERSES: [(&str, &str); 9] = [
        ("简体中文", "旧书店窗边落叶轻落\n错过的风拂过旧时光\n爵士音符在角落轻摇\n旧纸残留着过往\n\n[chorus]\n错过的人留在秋声里\n爵士旋律缝补着遗憾\n旧书店藏着过往的痕迹\n秋色沉淀着未完成的梦"),
        ("粵語", "落雨嗰晚我喺車站\n你冇再同我講嘢\n啲燈慢慢熄晒\n我哋仲未走\n\n[chorus]\n唔好走住先\n聽埋呢首歌\n聽日先至返屋企\n今晚陪住我"),
        ("日本語", "雨が降って駅の廊下は濡れ\n遠くの町を目を閉じて\n肩のすくみがまだ残る\n雨の声が静かに響く\n\n[chorus]\n雨が降る夜、駅を訪れる\n遠い地を離れる時に\n今の旅のため、歩き続ける\n今日はまだ帰れない"),
        ("한국어", "한쪽 끝에 쏟아진 불빛\n낮이 사라지고 밤이 찾아오네\n빛이 흐르는 공원은 평화롭고\n나는 천천히 걸어가네\n\n[chorus]\n조금만 더 같이 걷자\n시간은 여전히 길고\n이 밤은 끝나지 않아\n우리는 떠나지 않아"),
        ("English", "The street still holds the same light\nWe stand where we once were\nThe silence keeps the weight\nWe meet in the fading of the day\n\n[chorus]\nI stay on this street, still here\nWe carry the weight, quiet and strong\nStill walking toward the horizon\nAnd the night is not so long"),
        ("Español", "La luz del amanecer cae sobre la arena\nCaminamos en la calma\nEl mar suave no se pierde\nY el viento me llama\n\n[chorus]\nEste verano se llena de luz\nUn primer amor que florece\nNos acercamos sin miedo\nY en cada paso amanece"),
        ("Français", "Je quitte mon pays, la route est longue\nLes ombres dansent dans la nuit\nUne pluie fouette les vitres\nEt le cœur est lourd aussi\n\n[chorus]\nOn marche encore sous la pluie\nLe temps est lent, le ciel est gris\nJe garde un peu de ta voix\nElle me ramène chez toi"),
        ("Deutsch", "Wir gehen langsam durch die Stadt\nDie Nacht ist still und leer\nEin Stern steht über dem Haus\nUnd ich will nicht mehr zurück\n\n[chorus]\nIn der Stille schlägt mein Herz\nDas Licht ist noch nicht aus\nWir bleiben hier, nur du und ich\nUnd keiner muss nach Haus"),
        ("Português", "A luz do dia acende o mar\nCom o tempo o amor não se perde\nSinto que a vida é um caminho\nE o vento sopra para mim\n\n[chorus]\nÉ um verão cheio de paz\nCom o seu abraço no meu\nTudo se torna mais leve\nQue a noite não tem mais fim"),
    ];

    /// The model answers in another language than it was asked for: every
    /// language against every other one.
    #[test]
    fn lyrics_in_the_wrong_language_are_never_shown() {
        let flag = AtomicBool::new(false);
        for (model, (wanted, words)) in [&MODEL, &EARLIER].into_iter().flat_map(|m| VERSES.map(|v| (m, v))) {
            for (other, wrong) in VERSES {
                let chinese = |name: &str| matches!(name, "简体中文" | "粵語");
                if wanted == other || (chinese(wanted) && chinese(other)) { continue; }
                // Always the wrong one: an error, not the text.
                let asked = std::cell::Cell::new(0);
                let refused = write_song_with("雨夜的车站", wanted, None, 60., &flag, model, |prompt, mode, _| {
                    if matches!(mode, Completion::Theme(_)) { return Ok("rain".into()); }
                    asked.set(asked.get() + 1);
                    // The last one never on a card that may be at fault.
                    assert!(matches!(mode, Completion::Lyrics { careful, .. } if careful == (asked.get() == 3)));
                    Ok(reply(prompt, wrong))
                });
                assert_eq!(refused, Err(tr("本地模型未返回有效结果。").to_string()), "{wanted} asked, {other} written");
                assert_eq!(asked.get(), 3, "{wanted}, {other}");
                // The wrong one first: the next answer is taken.
                let turn = std::cell::Cell::new(0);
                let got = write_song_with("雨夜的车站", wanted, None, 60., &flag, model, |prompt, mode, _| {
                    if matches!(mode, Completion::Theme(_)) { return Ok("rain".into()); }
                    turn.set(turn.get() + 1);
                    Ok(reply(prompt, if turn.get() == 1 { wrong } else { words }))
                });
                assert_eq!(got, Ok(format!("[verse]\n{words}")), "{wanted} asked, {other} written first");
            }
        }
    }

    /// Asked in the language itself, with that language's letters only, in
    /// every attempt; and about the theme as the model translated it.
    #[test]
    fn every_attempt_asks_in_the_language_and_allows_only_its_letters() {
        let flag = AtomicBool::new(false);
        for (name, _) in VERSES {
            for secs in [20., 60., 0.] {
                let seen = std::cell::RefCell::new(Vec::new());
                let _ = write_song_with("雨夜的车站，民谣", name, None, secs, &flag, &EARLIER, |prompt, mode, _| {
                    match mode {
                        Completion::Theme(_) => return Ok(if name == "日本語" { "雨の夜の駅" } else { "a rainy station" }.into()),
                        Completion::Lyrics { grammar, .. } => seen.borrow_mut().push((prompt.to_string(), grammar.to_string())),
                        Completion::Plan(_) => unreachable!(),
                    }
                    Ok("今天天气很好".into())
                });
                let seen = seen.borrow();
                assert!(seen.len() >= 2, "{name}");
                for (prompt, grammar) in seen.iter() {
                    let chinese = matches!(name, "简体中文" | "粵語");
                    assert_eq!(prompt.contains("写一首原创歌词"), chinese, "{prompt}");
                    assert_eq!(prompt.contains("雨夜的车站"), chinese, "{prompt}");
                    assert_eq!(grammar.contains("[A-Za-z"), !chinese && !matches!(name, "日本語" | "한국어"), "{name}");
                    assert!(!grammar.contains("[^"), "{name}");
                }
            }
        }
    }

    /// Remarks, an unfinished form and the same line over and over are asked
    /// for again; what is left after that is better than nothing, as long
    /// as it is in the language.
    #[test]
    fn remarks_and_repetition_are_asked_again() {
        let flag = AtomicBool::new(false);
        let (_, good) = VERSES[6];
        let again = "La nuit est dans la rue\n".repeat(4);
        for bad in [format!("Voici les paroles de la chanson\n{good}"), format!("{again}\n[chorus]\n{again}"), good.split("\n\n").next().unwrap().to_string()] {
            let turn = std::cell::Cell::new(0);
            let got = write_song_with("pluie", "Français", None, 60., &flag, &MODEL, |prompt, _, _| {
                turn.set(turn.get() + 1);
                Ok(reply(prompt, if turn.get() == 1 { &bad } else { good }))
            });
            assert_eq!((got, turn.get()), (Ok(format!("[verse]\n{good}")), 2), "{bad}");
        }
        let short = write_song_with("pluie", "Français", None, 60., &flag, &MODEL, |prompt, _, _| Ok(reply(prompt, "Je marche dans la rue et la pluie\nJe ne sais plus où tu es")));
        assert_eq!(short.unwrap(), "[verse]\nJe marche dans la rue et la pluie\nJe ne sais plus où tu es");
        // Cancelled between two answers: not asked again.
        let turn = std::cell::Cell::new(0);
        let stopped = AtomicBool::new(false);
        let got = write_song_with("pluie", "Français", None, 60., &stopped, &MODEL, |_, _, flag| { turn.set(turn.get() + 1); flag.store(true, Ordering::Relaxed); Ok("今天".into()) });
        assert_eq!((got, turn.get()), (Err(String::new()), 1));
    }

    /// Pretend programs on a card that hang, fail, say nothing or go too
    /// slowly: each has ended before the processor starts, the processor
    /// writes once, and the card is not tried again in this run.
    #[cfg(windows)]
    #[test]
    fn a_card_that_is_no_use_leaves_it_to_the_processor() {
        use crate::lyric_run::tests::{free, hang, pretend};
        let dir = tempfile::tempdir().unwrap();
        let held = dir.path().join("held");
        let never = AtomicBool::new(false);
        let card = Way::Card { device: "Vulkan1".into(), layers: lyric_way::ALL };
        let spare = Way::Processor { copy: true, modern: true };
        let limits = |_: &Way| Limits { first: Some(Duration::from_millis(900)), whole: Duration::from_millis(1800) };
        for (what, on_card) in [("hangs", hang(&held)), ("goes too slowly", format!("echo la& {}", hang(&held))), ("fails", "exit 1".into()), ("breaks down in the middle", "echo la& exit 1".into()), ("says nothing", "exit 0".into()), ("ends at once", "echo [end of text]".into())] {
            let seen = Seen::default();
            let started = std::cell::RefCell::new(Vec::new());
            let start = |way: &Way| {
                started.borrow_mut().push(way.clone());
                assert!(!held.exists() || free(&held), "{what}: still there");
                Ok(pretend(if *way == spare { "echo words" } else { &on_card }).into())
            };
            assert_eq!(answer(card.clone(), spare.clone(), &start, &limits, &seen, &never).as_deref(), Ok("words\r\n"), "{what}");
            assert_eq!(*started.borrow(), [card.clone(), spare.clone()], "{what}");
            assert!(seen.refused.load(Ordering::Relaxed) && !seen.proven.load(Ordering::Relaxed), "{what}");
        }
        // The program for the card cannot even be started.
        let seen = Seen::default();
        let start = |way: &Way| if *way == spare { Ok(pretend("echo words").into()) } else { Err(Trouble::Damaged) };
        assert_eq!(answer(card.clone(), spare.clone(), &start, &limits, &seen, &never).as_deref(), Ok("words\r\n"));
        // A card that works: the processor is not asked, and the next start
        // is given less time.
        let seen = Seen::default();
        let before = seen.patience();
        let start = |way: &Way| { assert_eq!(*way, card); Ok(pretend("echo la").into()) };
        assert_eq!(answer(card.clone(), spare.clone(), &start, &limits, &seen, &never).as_deref(), Ok("la\r\n"));
        assert!(!seen.refused.load(Ordering::Relaxed) && seen.patience() < before);
        // The processor in trouble as well: told, and not tried for ever.
        let tries = std::cell::Cell::new(0);
        let start = |_: &Way| { tries.set(tries.get() + 1); Ok(pretend("exit 1").into()) };
        assert!(matches!(answer(card.clone(), spare.clone(), &start, &limits, &seen, &never), Err(Trouble::Failed(_))));
        assert_eq!(tries.get(), 3);
        // Cancelled on the card: the processor does not begin.
        let cancel = AtomicBool::new(false);
        let seen = Seen::default();
        let start = |way: &Way| { assert_eq!(*way, card); cancel.store(true, Ordering::Relaxed); Ok(pretend(&hang(&held)).into()) };
        assert_eq!(answer(card.clone(), spare, &start, &limits, &seen, &cancel), Err(Trouble::Cancelled));
        assert!(!seen.refused.load(Ordering::Relaxed));
    }

    #[test]
    fn time_limits_fit_the_way() {
        let seen = Seen::default();
        let card = Way::Card { device: "Vulkan0".into(), layers: 20 };
        assert_eq!(limits(&card, true, &seen).first, Some(Duration::from_secs(45)));
        seen.proven.store(true, Ordering::Relaxed);
        assert_eq!(limits(&card, true, &seen).first, Some(Duration::from_secs(20)));
        let of = |modern, lyric| limits(&Way::Processor { copy: false, modern }, lyric, &seen);
        assert!(of(true, true).first.is_none() && of(false, true).whole == 2 * of(true, true).whole && of(true, false).whole < of(true, true).whole);
    }

    /// One copy of the program writes on the card; a second one goes to the
    /// processor meanwhile, and to the card afterwards.
    #[cfg(windows)]
    #[test]
    fn two_copies_do_not_share_a_card() {
        let dir = tempfile::tempdir().unwrap();
        let ours = || card_for_us(dir.path().join("Sonatina").join("card.lock"));
        let first = ours().unwrap();
        assert!(first.is_some() && ours().is_err());
        drop(first);
        assert!(ours().is_ok());
    }

    /// The processor without room for the second copy: once more without
    /// it. Not when the program's files are damaged, and not after a stop.
    #[cfg(windows)]
    #[test]
    fn without_room_for_a_second_copy_it_goes_without() {
        use crate::lyric_run::tests::pretend;
        let (full, lean) = (Way::Processor { copy: true, modern: true }, Way::Processor { copy: false, modern: true });
        let limits = |_: &Way| Limits { first: None, whole: Duration::from_secs(20) };
        let ask = |flag: &AtomicBool, start: &dyn Fn(&Way) -> Result<Ready, Trouble>| {
            TRIED.take();
            (answer(full.clone(), full.clone(), start, &limits, &Seen::default(), flag), TRIED.take())
        };
        let never = AtomicBool::new(false);
        let got = ask(&never, &|way| Ok(pretend(if *way == lean { "echo words" } else { "exit 1" }).into()));
        assert_eq!(got, (Ok("words\r\n".into()), vec![full.clone(), lean.clone()]));
        assert_eq!(ask(&never, &|_| Err(Trouble::Damaged)), (Err(Trouble::Damaged), vec![full.clone()]));
        assert_eq!(ask(&AtomicBool::new(true), &|_| Ok(pretend("exit 1").into())), (Err(Trouble::Cancelled), vec![full.clone()]));
    }

    /// A pretend computer with a card, and a pretend writer that fails at
    /// once: which ways were tried is what counts.
    #[cfg(windows)]
    struct Pretend { dir: tempfile::TempDir, taken: std::cell::Cell<u64>, ended: bool }
    #[cfg(windows)]
    impl Pretend {
        fn new() -> Pretend {
            let dir = tempfile::tempdir().unwrap();
            let fails = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32").join("where.exe");
            std::fs::copy(fails, dir.path().join("llama-completion.exe")).unwrap();
            std::fs::create_dir(dir.path().join("vulkan")).unwrap();
            std::fs::write(dir.path().join(GRAPHICS), b"x").unwrap();
            Pretend { dir, taken: std::cell::Cell::new(1 << 30), ended: false }
        }
        fn writer(&self) -> Lyricist { Lyricist { exe: self.dir.path().join("llama-completion.exe"), file: self.dir.path().join("m.gguf"), model: &MODEL } }
        fn tried(&self, seen: &Seen, careful: bool) -> Vec<Way> {
            TRIED.take();
            let mode = Completion::Lyrics { grammar: "root ::= \"a\"", long: false, temperature: "0.5", careful };
            assert!(matches!(complete_on(self, seen, &self.writer(), "p", mode, &AtomicBool::new(false)), Err(Trouble::Failed(_))));
            TRIED.take()
        }
    }
    #[cfg(windows)]
    impl Computer for Pretend {
        fn facts(&self, _: &Lyricist, graphics: bool, _: &AtomicBool) -> lyric_way::Facts {
            let cards = if graphics { self.cards() } else { Vec::new() };
            let devices = cards.iter().map(|c| lyric_way::Device { id: "Vulkan0".into(), name: c.name.clone(), mib: 8192 }).collect();
            lyric_way::Facts { cards, devices, memory: 12 << 30, cores: 8, modern: true }
        }
        fn cards(&self) -> Vec<lyric_way::Card> {
            let taken = self.taken.replace(1 << 30);
            vec![lyric_way::Card { name: "A card".into(), own: 8 << 30, taken: Some(taken) }]
        }
        fn just_ended(&self) -> bool { self.ended }
        fn folder(&self) -> Option<PathBuf> { Some(self.dir.path().into()) }
        fn lock(&self) -> PathBuf { self.dir.path().join("card.lock") }
    }

    /// Everything that keeps the card out of it, each by itself: another
    /// copy of the program, two useless answers, the user's switch, a card
    /// that is full.
    #[cfg(windows)]
    #[test]
    fn each_protection_of_the_card_is_in_use() {
        let mut computer = Pretend::new();
        let card = Way::Card { device: "Vulkan0".into(), layers: lyric_way::ALL };
        let processor = [Way::Processor { copy: true, modern: true }, Way::Processor { copy: false, modern: true }];
        let seen = Seen::default();
        assert_eq!(computer.tried(&seen, false), [vec![card.clone()], processor.to_vec()].concat());
        assert!(seen.refused.load(Ordering::Relaxed));
        assert_eq!(computer.tried(&seen, false), processor, "not again in this run");
        let seen = Seen::default();
        let other = card_for_us(computer.lock()).unwrap();
        assert_eq!(computer.tried(&seen, false), processor, "another copy writes");
        drop(other);
        assert!(!seen.refused.load(Ordering::Relaxed));
        assert_eq!(computer.tried(&seen, true), processor, "two useless answers");
        assert!(seen.refused.load(Ordering::Relaxed));
        std::fs::write(computer.dir.path().join("disable-vulkan.txt"), "").unwrap();
        assert_eq!(computer.tried(&Seen::default(), false), processor, "the switch");
        std::fs::remove_file(computer.dir.path().join("disable-vulkan.txt")).unwrap();
        // Full, and it stays so as far as is known.
        computer.taken.set(7 << 30);
        assert_eq!(computer.tried(&Seen::default(), false), processor, "a full card");
        // Full of our own song model, which has just gone.
        computer.ended = true;
        computer.taken.set(7 << 30);
        assert_eq!(computer.tried(&Seen::default(), false)[0], card, "waited for");
    }

    /// A model of the right size with other contents: said as what it is,
    /// and only when no lyric came of it.
    #[test]
    fn a_damaged_model_is_named() {
        static SMALL: Model = Model { file: "small.gguf", size: 5, sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824", ..MODEL };
        let dir = tempfile::tempdir().unwrap();
        let writer = Lyricist { exe: dir.path().join("x.exe"), file: dir.path().join(SMALL.file), model: &SMALL };
        let ask = |answer: Result<String, String>| write_song_by(&writer, "pluie", "Français", None, 60., &AtomicBool::new(false), |prompt, _, _| answer.clone().map(|words| reply(prompt, &words)));
        std::fs::write(&writer.file, b"hallo").unwrap();
        assert_eq!(ask(Err("fails".into())), Err(tr("Sonatina 的程序文件已损坏。").to_string()));
        assert!(ask(Ok(VERSES[6].1.into())).is_ok());
        std::fs::write(&writer.file, b"hello").unwrap();
        assert_eq!(ask(Err("fails".into())), Err("fails".into()));
    }

    /// While a song model is in memory, wherever it is held, no job begins.
    #[test]
    fn a_job_waits_for_a_song_model_that_was_let_go() {
        let _turn = crate::model_queue::alone_in_tests();
        let place = crate::model_queue::song(Duration::from_secs(20)).expect("free");
        let begun = Arc::new(AtomicBool::new(false));
        let seen = begun.clone();
        let task = Task::start(egui::Context::default(), None, move |_, _| { seen.store(true, Ordering::Relaxed); Ok("words".into()) });
        std::thread::sleep(Duration::from_millis(250));
        assert!(!begun.load(Ordering::Relaxed) && task.poll().is_none() && model_busy());
        drop(place);
        let until = Instant::now() + Duration::from_secs(10);
        let words = loop { if let Some(got) = task.poll() { break got; } assert!(Instant::now() < until); std::thread::sleep(Duration::from_millis(5)); };
        assert_eq!(words.as_deref(), Ok("words"));
    }

    /// What goes on the command line on each way.
    #[test]
    fn each_way_has_its_own_command() {
        let writer = Lyricist { exe: PathBuf::from("C:/x/lyricist/llama-completion.exe"), file: PathBuf::from("C:/x/lyricist/m.gguf"), model: &MODEL };
        let line = |way: &Way| {
            let cmd = writer.command(way, &Completion::Plan("root ::= \"a\""), "p", 4);
            let env: Vec<String> = cmd.get_envs().filter_map(|(k, v)| Some(format!("{}={}", k.to_string_lossy(), v?.to_string_lossy()))).collect();
            (cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>().join(" "), env.join(" "))
        };
        let (args, env) = line(&Way::Card { device: "Vulkan1".into(), layers: 28 });
        assert!(args.contains("-dev Vulkan1 -ngl 28") && args.contains("-fit off") && !args.contains("--no-repack"), "{args}");
        assert!(env.contains(r"GGML_BACKEND_PATH=vulkan\ggml-vulkan.dll") && env.contains("GGML_VK_DISABLE_COOPMAT=1"), "{env}");
        for (copy, lean) in [(true, false), (false, true)] {
            let (args, env) = line(&Way::Processor { copy, modern: true });
            assert!(args.contains("-dev none -ngl 0") && args.contains("--no-repack") == lean, "{args}");
            // No graphics driver is loaded: a bad one cannot do harm.
            assert!(!env.contains("GGML_"), "{env}");
        }
    }

    /// The package scripts name the same file as the program.
    #[test]
    fn the_package_has_the_same_model() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/lyric_model.json");
        let said: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!((said["file"].as_str(), said["size"].as_u64(), said["sha256"].as_str()), (Some(MODEL.file), Some(MODEL.size), Some(MODEL.sha256)));
    }

    #[test]
    fn keeps_lyrics_only() {
        assert_eq!(clean_lyrics("[verse]\n雨落\n[chorus]\n花开 [end of text]\nnoise").as_deref(), Some("[verse]\n雨落\n\n[chorus]\n花开"));
        assert!(clean_lyrics("<think>\nsecret\n").is_none());
        assert!(clean_lyrics("").is_none());
        assert_eq!(clean_lyrics("雨落\n花开<turn|>\n好的").as_deref(), Some("[verse]\n雨落\n花开"));
        assert!(clean_lyrics("只有一行\n[chorus]\n……").is_none());
        assert!(clean_lyrics("完整主歌\n第二句\n[chor").is_none());
        assert!(clean_lyrics("完整主歌\n第二句\n半个字\u{fffd}").is_none());
    }
    /// The whole way as the page goes it: `SONATINA_TOOLS` names the tools,
    /// `AMS_TEST_LANGS` some of the languages, `AMS_TEST_SECS` the length,
    /// `SONATINA_LYRIC_WAY` a way other than the one found.
    #[test]
    #[ignore = "requires the installed lyric model"]
    fn real_lyrics_in_every_language() {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let (only, secs) = (var("AMS_TEST_LANGS"), var("AMS_TEST_SECS").parse().unwrap_or(60.));
        let theme = |code: &str, turn: usize| match (code, turn % 2) {
            ("zh" | "zh-hant" | "yue", 0) => "a lighthouse keeper writing letters to the sea, indie folk",
            (_, 0) => "雨夜的车站，离开家乡的人，民谣",
            _ => "外婆的旧缝纫机，下午的阳光，温暖民谣",
        };
        let mut failed = Vec::new();
        for (i, (code, name)) in crate::write::LANGUAGES.into_iter().filter(|(code, _)| only.is_empty() || only.split(',').any(|l| l == *code)).enumerate() {
            let turn = var("AMS_TEST_TURN").parse().unwrap_or(i);
            let start = Instant::now();
            TRIED.take();
            let words = write_song(theme(code, turn), name, crate::chinese::form(code, ""), secs, &AtomicBool::new(false));
            println!("== {code} {:.1} s {:?} | {}\n{}\n", start.elapsed().as_secs_f32(), TRIED.take(), theme(code, turn), words.as_deref().unwrap_or("NOTHING USABLE"));
            if words.is_err() { failed.push(code); }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }

    #[test]
    #[ignore = "requires the installed lyric model"]
    fn real_plans() {
        let mut wrong = 0;
        for (caption, wanted) in [
            ("描述中国北方一个资源枯竭的小镇", "song"), ("雨夜的车站，民谣", "song"), ("a rainy night at the station, folk", "song"), ("ein Lied über den Winter, Klavier", "song"), ("夏の終わりの海、切ないバラード", "song"), ("이별 노래, 잔잔한 피아노", "song"),
            ("只要钢琴，不用唱，适合睡觉时听", "instrumental"), ("background piano music for studying, nobody sings", "instrumental"), ("勉強用の静かなピアノ曲、歌は入れないで", "instrumental"), ("Musik ohne Worte zum Einschlafen, Harfe", "instrumental"),
            ("帮我写一段关于毕业的歌词", "lyrics"), ("write some words about my grandmother, no music yet", "lyrics"),
            ("把这首歌变成爵士风格", "arrange"), ("turn this song into a reggae version", "arrange"),
            ("外婆的旧缝纫机，吉他", "song"), ("una canción sobre el mar, guitarra", "song"), ("a birthday tune for my son, ukulele and drums", "song"), ("une chanson d'hiver, violon", "song"),
            ("夜の海、ギターとバイオリン", "song"), ("música de fondo sin voz para leer", "instrumental"), ("잠잘 때 듣는 피아노, 목소리 없이", "instrumental"),
        ] {
            let start = Instant::now();
            TRIED.take();
            let said = plan_request(caption, &AtomicBool::new(false)).unwrap();
            let fine = said.split(' ').next() == Some(wanted);
            wrong += usize::from(!fine);
            println!("{} {:.1} s {said:20} {caption} {:?}", if fine { "ok   " } else { "WRONG" }, start.elapsed().as_secs_f32(), TRIED.take());
        }
        assert!(wrong <= 3, "{wrong}");
    }

    #[test]
    #[ignore = "requires installed local lyric models and a vocal test file"]
    fn local_lyrics_round_trip() {
        let flag = AtomicBool::new(false);
        let text = write_song("雨后的车站和离开家乡，民谣", "中文", Some(Form::Simplified), 60., &flag).unwrap();
        assert!(text.contains("[chorus]"), "{text}");
        println!("{text}");
        let file = std::env::var_os("AMS_TEST_VOCALS").unwrap();
        let srt = recognized(transcribe(Path::new(&file), "zh", None, &flag, &AtomicU32::new(0)).unwrap(), "zh", |_| Some(Form::Simplified)).unwrap();
        println!("{srt}");
        assert!(!ams_sing::parse_lrc(&srt, "Qwen3-ASR-1.7B").unwrap().lines.is_empty());
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires installed Qwen3-ASR 1.7B and an isolated voice fixture"]
fn qwen_lyrics_only() {
    let source = std::env::var_os("AMS_TEST_VOCALS").unwrap();
    let heard = transcribe(Path::new(&source), "zh-hant", None, &AtomicBool::new(false), &AtomicU32::new(0)).unwrap();
    println!("{heard:?}");
    let lrc = recognized(heard, "zh-hant", |_| Some(Form::Taiwan)).unwrap();
    assert!(hanzi::simplified_only(&lrc).is_empty(), "{lrc}");
    let lyrics = ams_sing::parse_lrc(&lrc, "Qwen3-ASR-1.7B").unwrap();
    assert!(lyrics.lines.len() >= 2 && lyrics.lines.windows(2).all(|p| p[0].start < p[1].start));
    println!("{lrc}");
}
