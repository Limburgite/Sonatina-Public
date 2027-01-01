//! The song-writing page. A description of the song, and lyrics (or none,
//! for an instrumental), go to ACE Music v1 Flash running on this computer
//! (`ams_infer::compose`). The songs it writes are kept as drafts: they can
//! be played here, saved as works in any export format, or taken to
//! karaoke like an imported song.
//!
//! Load on demand: the page and the status strip look at files only. The
//! worker starts when a song is started, loads each part when the song
//! needs it and ends by itself a few minutes after the last song (or at
//! once with 释放显存). A song can be heard while it is written: the
//! worker publishes its sound as it renders it, and the page plays what has
//! arrived. The worker limits the stream and saves the same samples to disk.
//!
//! The model's licence asks three things of the app: the text "ACE Music"
//! linked to its site on the screen where music is made
//! ([`ace_music_link`], in the page's right-hand header, which never
//! scrolls) and on the about page ([`flash_about`], [`about_flash`]);
//! and users bound to its use restrictions (section 5 and the Acceptable Use
//! Policy) before they use it ([`terms_text`], asked before the first song
//! and again when the policy is revised).

use crate::app::{child, clock, Act, App, Ask, FORMATS};
use crate::chinese;
use crate::icons;
use crate::lang::tr;
use crate::theme::{self, alpha, white, DIM, FAINT, ICE, PEACH, TEXT, WARN};
use crate::widgets::{self, Pill};
use crate::works::{self, Work, Works};
use ams_engine::StreamPlayer;
use ams_sing::{hanzi, letters};
use ams_infer::compose::{self, guess_language, Composer, Event, FailKind, Load, Missing, Plan, Setup, SongRequest, Stage, Timing, WorkerInfo};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Pos2, Rect, Response, RichText, Sense, Stroke, StrokeKind, Ui};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Lyric languages offered as chips: the model's code and the language's
/// own name (the same in every interface language).
pub(crate) const LANGUAGES: [(&str, &str); 10] =
    [(chinese::SIMPLIFIED, "简体中文"), (chinese::TRADITIONAL, "繁體中文"), (chinese::CANTONESE, "粵語"), ("en", "English"), ("ja", "日本語"), ("ko", "한국어"), ("es", "Español"), ("fr", "Français"), ("de", "Deutsch"), ("pt", "Português")];
const NOTES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
/// Time signatures: what the model is told, and how it is shown.
const METERS: [(&str, &str); 4] = [("2", "2/4"), ("3", "3/4"), ("4", "4/4"), ("6", "6/8")];
/// How long a stopped song may take to stop before the worker is ended.
/// Every stage stops at its next step; loading a model cannot be
/// interrupted and takes up to half a minute on a slow disk, but ending the
/// worker loses nothing (the next song starts a fresh one).
const STOP_GRACE: Duration = Duration::from_secs(10);
/// How long a song waits for the model before it to leave the memory.
const PLACE_GRACE: Duration = Duration::from_secs(10);
// Only the initial protocol handshake, not model loading or generation.
const START_GRACE: Duration = Duration::from_secs(90);
/// The longest song, and the step of the length setting. 0 is "auto".
const LONGEST: f32 = compose::DURATION_RANGE.1 as f32;
/// The shortest length the page offers (the worker takes 1 s and more).
const SHORTEST: f32 = 10.0;
const LENGTH_STEP: f32 = 5.0;
const BACKING_PROMPT: &str = "Instrumental backing track, no singing, leave space for the lead vocal. ";
/// Where the accepted revision of the model's use terms is kept, in the
/// library folder (a file of its own: the settings stay as they are).
const TERMS_FILE: &str = "ace-music-terms.json";

/// The writing program, as far as this page knows.
pub enum Engine {
    /// No worker (never started, ended after its idle time, or released).
    Off,
    Starting,
    Ready(WorkerInfo),
    /// It started but cannot write: the runtime refused (no PyTorch, no
    /// CUDA). Songs wait until the user checks again.
    Broken(String),
    /// It ended unexpectedly; the end of its log. The next song starts a
    /// fresh one.
    Crashed(String),
}

/// A song being written.
/// What the AI was asked to do when the use terms came up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Pending { Words, Smart }

struct Running {
    original: Option<Reference>,
    title: String,
    request: SongRequest,
    out: PathBuf,
    /// False while it waits for the program to start.
    sent: bool,
    stage: Option<Stage>,
    started: Instant,
    /// When the user asked it to stop.
    stopping: Option<Instant>,
    /// The model's plan for the song, once written.
    plan: Option<Plan>,
    /// Seconds from the start to the first sound.
    first_sound: Option<f64>,
    /// Self-check screens: the time shown, frozen.
    shown_secs: Option<f64>,
    /// One of several versions.
    version: Option<Version>,
    /// A retake of a draft.
    retake: Option<RetakeFrom>,
}

impl Running {
    fn elapsed(&self) -> f64 {
        self.shown_secs.unwrap_or_else(|| self.started.elapsed().as_secs_f64())
    }

    /// How long the song will be, as far as is known.
    fn expected_secs(&self) -> f64 {
        self.plan.as_ref().and_then(|p| p.duration).filter(|d| *d > 0.0).unwrap_or(if self.request.duration > 0.0 { self.request.duration } else { compose::AUTO_MIN_SECS })
    }
}

/// Listening to a song while it is written (and to its end afterwards).
struct Listen {
    /// The song's file (the draft it becomes).
    path: PathBuf,
    player: StreamPlayer,
    /// All its sound is in.
    done: bool,
}

/// How a draft was made: what the worker reported.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Made {
    pub precision: String,
    pub render: String,
    pub timing: Timing,
    pub peak_vram_gb: f64,
    /// `stop` (the model ended the song), `limit` or `context`.
    pub ended: String,
    /// The file was turned down by this much so as not to clip.
    pub gain_db: f64,
    pub gpu: String,
    pub tier: String,
}

/// A song that was written, with what it was written from. Kept as
/// `<name>.json` beside `<name>.wav` in the drafts folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Draft {
    #[serde(skip)]
    pub path: PathBuf,
    pub title: String,
    pub request: SongRequest,
    pub seed: i64,
    pub secs: f64,
    /// Seconds it took to write.
    pub took: f64,
    pub made: String,
    /// Model and version that wrote it.
    pub model: String,
    /// The model's plan (tempo, key, metre, length, language).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    /// The ABC score, when one was written first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub how: Option<Made>,
    /// One of several versions of one request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<Version>,
    /// Marked to keep (the unmarked versions of a batch can go at once).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// A retake of another draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retake: Option<RetakeOf>,
}

/// Options for checking the page from the command line
/// (`AMS_SELFCHECK_WRITE`, comma-separated): `secs=180`, `seed=7`, `score`,
/// `stop_at=<stage>` (stop the song when it reaches load, plan, score,
/// music, text, render or decode), `save` (save the result as a work),
/// `wait_idle` (the screenshot waits until the worker has ended by itself),
/// `versions=N` (write N versions) and `retake=S` (then write the newest
/// song again from S seconds on).
#[derive(Default)]
struct SelfCheck {
    versions: Option<u32>,
    retake: Option<f64>,
    secs: Option<f32>,
    seed: Option<i64>,
    score: bool,
    stop_at: Option<String>,
    save: bool,
    wait_idle: bool,
}

impl SelfCheck {
    fn from_env() -> SelfCheck {
        let mut check = SelfCheck::default();
        for part in std::env::var("AMS_SELFCHECK_WRITE").unwrap_or_default().split(',').map(str::trim) {
            match part.split_once('=') {
                Some(("secs", v)) => check.secs = v.parse().ok(),
                Some(("seed", v)) => check.seed = v.parse().ok(),
                Some(("stop_at", v)) => check.stop_at = Some(v.to_string()),
                Some(("versions", v)) => check.versions = v.parse().ok(),
                Some(("retake", v)) => check.retake = v.parse().ok(),
                None if part == "score" => check.score = true,
                None if part == "save" => check.save = true,
                None if part == "wait_idle" => check.wait_idle = true,
                _ => {}
            }
        }
        check
    }
}

mod arrangement;
mod smart;
use arrangement::Reference;

pub struct Writer {
    reference: Option<Reference>,
    smart: Option<smart::Job>,
    preserve_lead: bool,
    mixing: Option<std::sync::mpsc::Receiver<ams_core::Result<Draft>>>,
    restore_form: Option<(f32, Option<u32>, Option<String>, Option<String>)>,
    lyric_job: Option<crate::lyric_tools::Task>,
    lyric_draft: Option<String>,
    old_lyrics: Option<String>,
    pub(crate) pending_retake: Option<(usize, f64)>,
    /// What waits for the use terms to be accepted, if not a song.
    pub(crate) pending: Option<Pending>,
    pub setup: Setup,
    composer: Option<SongModel>,
    pub engine: Engine,
    /// What the program last said about this computer (its GPU), kept after
    /// it ends so the page can still say whether songs can be written.
    known: Option<WorkerInfo>,
    running: Option<Running>,
    /// Since when the song asked for waits for the model before it to leave
    /// the memory ([`Writer::take_place`]).
    waiting: Option<Instant>,
    listen: Option<Listen>,
    pub caption: String,
    pub lyrics: String,
    pub ai_words: bool,
    pub instrumental: bool,
    /// A code from [`LANGUAGES`], or empty to guess from the lyrics.
    pub language: String,
    /// Seconds; 0 lets the model choose.
    pub duration: f32,
    advanced: bool,
    bpm: Option<u32>,
    key: Option<String>,
    meter: Option<String>,
    seed: Option<i64>,
    /// Write an ABC score before the music.
    score: bool,
    pub drafts: Vec<Draft>,
    confirm_delete: Option<PathBuf>,
    /// The revision of the use terms the user accepted.
    terms: Option<String>,
    /// When the page was last drawn: the files are looked at again when it
    /// comes back into view.
    page_seen: Option<Instant>,
    /// Messages waiting for the window (self-check screens put theirs here).
    said: Vec<(bool, String)>,
    check: SelfCheck,
    /// The last progress written to the self-check notes.
    noted: String,
    /// How long the worker waits for the next song before it ends.
    idle: Duration,
    /// Self-check screens: the state shown is staged, no worker behind it.
    staged: bool,
    /// How many versions a song is written in (1-4).
    pub versions: u32,
    /// Versions still to write.
    batch: Option<Batch>,
    /// A version is done and the next one is due (the window checks the
    /// monthly allowance, then calls [`Writer::next_version`]).
    pub(crate) next_due: bool,
    /// A retake point being picked on a draft.
    pick: Option<Pick>,
    /// The kind of style chips shown.
    style_tab: usize,
    /// Comparing a retake: its original is heard (else the retake).
    hear_original: bool,
    /// The retake whose comparison deck is in the player.
    comparing: Option<PathBuf>,
    /// The batch whose unmarked versions are about to be deleted.
    confirm_prune: Option<String>,
    /// For starting the worker again between versions.
    ctx: Option<egui::Context>,
}

/// Where drafts are kept. A fixed name, like "Works": changing the
/// interface language must not scatter them over several folders.
pub fn drafts_folder(library: &Path) -> PathBuf {
    library.join("Generated")
}

fn scan_drafts(library: &Path) -> Vec<Draft> {
    let mut found: Vec<(std::time::SystemTime, Draft)> = std::fs::read_dir(drafts_folder(library))
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().map_or(false, |x| x == "json"))
                .filter_map(|json| {
                    let wav = json.with_extension("wav");
                    let modified = std::fs::metadata(&wav).and_then(|m| m.modified()).ok()?;
                    let mut draft: Draft = serde_json::from_slice(&std::fs::read(&json).ok()?).ok()?;
                    if let Some(ref source) = draft.retake {
                        if !matches!(ams_core::integrity::safe_relative(&source.of), Some(p) if p.components().count() == 1 && p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))) {
                            draft.retake = None;
                        }
                    }
                    draft.path = wav;
                    Some((modified, draft))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, d)| d).collect()
}

/// Remove what a song left in the drafts folder when the app or the worker
/// ended in the middle of it (an unfinished file, the stream of its sound).
/// Only old ones: another window may be writing a song right now.
fn clear_leftovers(library: &Path) {
    let Ok(entries) = std::fs::read_dir(drafts_folder(library)) else { return };
    for path in entries.filter_map(|e| e.ok().map(|e| e.path())) {
        let name = path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        let old = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(false, |age| age > Duration::from_secs(3600));
        if old && (name.ends_with(".wav.part") || name.ends_with(".wav.pcm") || name.ends_with(".take.part")) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// What a song being written to `out` may leave when its worker dies: the
/// worker's leftovers and an unfinished take.
fn song_leftovers(out: &Path) -> Vec<PathBuf> {
    let mut take = compose::take_file(out).into_os_string();
    take.push(".part");
    compose::leftovers(out).into_iter().chain([PathBuf::from(take)]).collect()
}

/// A file name made from `title`, not yet used in `folder`.
fn unused_path(folder: &Path, title: &str, extension: &str) -> PathBuf {
    let stem: String = title.chars().map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { '_' } else { c }).collect();
    let stem = stem.trim().trim_end_matches('.');
    let stem = if stem.is_empty() { "song" } else { stem };
    for n in 1.. {
        let name = if n == 1 { format!("{stem}.{extension}") } else { format!("{stem} ({n}).{extension}") };
        let path = folder.join(name);
        if !path.exists() && !path.with_extension("json").exists() {
            return path;
        }
    }
    unreachable!()
}

/// A short title: the first sung line, or the start of the description.
pub fn title_of(request: &SongRequest) -> String {
    let sung = if request.instrumental { None } else { request.lyrics.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('[')) };
    let source = sung.unwrap_or(request.caption.trim());
    // 18 characters. Of a line in letters twice as many: a word there is
    // several letters long, and is not cut in two.
    let wide = |c: char| c as u32 >= 0x1100;
    let mut room = 36;
    let fits = |c: &char| { room -= if wide(*c) || sung.is_none() { 2 } else { 1 }; room >= 0 };
    let mut title: String = source.chars().take_while(fits).collect();
    let spaced = |c: char| c.is_alphanumeric() && !matches!(c as u32, 0x3040..=0x30FF | 0x3400..=0x9FFF);
    if title.chars().next_back().is_some_and(spaced) && source[title.len()..].starts_with(spaced) {
        if let Some((whole, _)) = title.rsplit_once(char::is_whitespace) { title = whole.to_string(); }
    }
    title = title.trim_end_matches(|c: char| c.is_whitespace() || c.is_ascii_punctuation() || "，。、；：！？".contains(c)).to_string();
    if title.is_empty() {
        return tr("无题").to_string();
    }
    title
}

/// The lyrics as a player should show them: section tags such as `[verse]`
/// taken out, one blank line between sections.
fn sung_lines(lyrics: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in lyrics.lines().map(str::trim) {
        if line.is_empty() || (line.starts_with('[') && line.ends_with(']')) {
            if out.last().map_or(false, |l| !l.is_empty()) {
                out.push("");
            }
        } else {
            out.push(line);
        }
    }
    while out.last() == Some(&"") {
        out.pop();
    }
    out.join("\n")
}

/// The request as the song model gets it: Mandarin words and a Chinese
/// description in Simplified, line for line. Its tokeniser knows that
/// script better: of 13,669 two-character words written differently, 2,206
/// are one token in Simplified and 447 in Traditional, and three times as
/// many Traditional characters are split into bytes.
/// Kept, shown, saved and exported is the request as the user reads it.
/// Cantonese words stay as they are written.
fn for_model(request: &SongRequest) -> SongRequest {
    let chinese = |text: &str| guess_language(text) == Some("zh");
    let mut sent = request.clone();
    if request.language == "zh" && chinese(&request.lyrics) && !in_cantonese(&request.lyrics) {
        sent.lyrics = hanzi::simplified(&request.lyrics);
    }
    if chinese(&request.caption) {
        // Taiwan's own words for two of the styles to pick from.
        sent.caption = hanzi::simplified(&request.caption).replace("饶舌", "说唱").replace("萨克斯风", "萨克斯");
    }
    sent
}

/// Written Cantonese, by the characters Mandarin does not use.
fn in_cantonese(lyrics: &str) -> bool {
    lyrics.chars().filter(|c| "嘅喺咗冇佢哋嚟唔咁啲乜嘢攞瞓嗰諗谂攰畀".contains(*c)).count() >= 2
}

/// A text the model wrote for a song (its score), in the script of the
/// song's lyrics if they are Chinese.
fn like_words(text: &str, lyrics: &str) -> String {
    match chinese::is_traditional(lyrics) {
        Some(true) => chinese::form(chinese::TRADITIONAL, "").map_or_else(|| text.to_string(), |form| hanzi::convert(text, form)),
        _ => text.to_string(),
    }
}

fn work_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("Sonatina").join("flash");
    // Tests run side by side, each on a thread of its own: a worker started
    // by one must not empty the log another is about to read.
    #[cfg(test)]
    let dir = dir.join(format!("{:?}", std::thread::current().id()).replace(['(', ')'], ""));
    dir
}

/// A key as shown, for a key as the model is told it (`C# minor`) or
/// writes it (`E♭ major`).
fn key_label(key: &str) -> String {
    match key.split_once(' ') {
        Some((note, "minor")) => tf!("{note} 小调", note = note),
        Some((note, _)) => tf!("{note} 大调", note = note),
        None => key.to_string(),
    }
}

/// A time signature as shown (`4` is 4/4, `6` is 6/8).
fn meter_label(meter: &str) -> String {
    METERS.iter().find(|(value, _)| *value == meter).map_or_else(|| meter.to_string(), |(_, shown)| shown.to_string())
}

/// The plan in one line: tempo, key, metre, length.
fn plan_line(plan: &Plan) -> String {
    let mut parts = Vec::new();
    if let Some(bpm) = plan.bpm {
        parts.push(format!("{bpm:.0} BPM"));
    }
    if let Some(key) = &plan.key {
        parts.push(key_label(key));
    }
    if let Some(meter) = &plan.time_signature {
        parts.push(meter_label(meter));
    }
    if let Some(secs) = plan.duration.filter(|d| *d > 0.0) {
        parts.push(clock(secs));
    }
    parts.join(" · ")
}

/// The GPU's name without the maker's words in front, which every NVIDIA
/// card shares.
fn short_gpu(name: &str) -> String {
    name.trim().trim_start_matches("NVIDIA ").trim_start_matches("GeForce ").to_string()
}

/// Whether this worker can write songs here ([`WorkerInfo::can_write`]).
fn can_write(info: &WorkerInfo) -> bool {
    info.can_write()
}

/// Why songs cannot be written on this computer's graphics card: none that
/// works, or one too small for the model.
fn no_gpu_text(info: Option<&WorkerInfo>) -> String {
    if info.map_or(false, WorkerInfo::gpu_too_small) {
        tr("这块显卡的显存不够写歌。").to_string()
    } else {
        tr("写歌需要支持 CUDA 的 NVIDIA 显卡。").to_string()
    }
}

/// What the song being written is doing, in a few words, and how far that
/// part has got (none where its end is not known in advance).
fn stage_text(stage: Option<Stage>) -> (String, Option<f32>) {
    let part = |step: u32, of: u32| step as f32 / of.max(1) as f32;
    match stage {
        None => (tr("正在启动作曲程序…").to_string(), None),
        Some(Stage::Loading(_)) => (tr("载入模型").to_string(), None),
        Some(Stage::Plan { attempt, .. }) if attempt > 1 => (tf!("构思这首歌（第 {n} 次）", n = attempt), None),
        Some(Stage::Plan { .. }) => (tr("构思这首歌").to_string(), None),
        Some(Stage::Score { .. }) => (tr("写乐谱").to_string(), None),
        Some(Stage::Music { step, of, seconds }) => (tf!("谱写到 {time}", time = clock(seconds)), Some(part(step, of))),
        Some(Stage::Text { .. }) => (tr("读描述和歌词…").to_string(), None),
        Some(Stage::Diffusion { step, window, windows, .. }) => {
            let within = (step as f32 - 16.0 * window.saturating_sub(1) as f32) / 16.0;
            (tf!("渲染 {window}/{windows}", window = window, windows = windows), Some((window.saturating_sub(1) as f32 + 0.8 * within.clamp(0.0, 1.0)) / windows.max(1) as f32))
        }
        Some(Stage::Decode { step, of, window, windows }) => {
            (tf!("渲染 {window}/{windows}", window = window, windows = windows), Some((window.saturating_sub(1) as f32 + 0.8 + 0.2 * part(step, of)) / windows.max(1) as f32))
        }
    }
}

/// The stage's name for `stop_at` self-checks.
fn stage_name(stage: &Stage) -> &'static str {
    match stage {
        Stage::Loading(_) => "load",
        Stage::Plan { .. } => "plan",
        Stage::Score { .. } => "score",
        Stage::Music { .. } => "music",
        Stage::Text { .. } => "text",
        Stage::Diffusion { .. } => "render",
        Stage::Decode { .. } => "decode",
    }
}

/// The use terms users agree to before their first song: section 5 of the
/// model's licence and its Acceptable Use Policy, in the user's language.
pub fn terms_text() -> String {
    tr("写歌用的是 ACE Music v1 Flash 模型。第一次写歌前，请确认同意它的使用条款：写出的歌由你负责；不得用这个模型或它写出的歌来\n• 违反法律，或侵犯他人的知识产权等权利；\n• 未经本人同意模仿真实歌手或艺人的声音、姓名或形象，或把写出的歌冒充真人的作品或演唱；\n• 制作剥削或伤害未成年人的内容；\n• 宣扬恐怖主义或暴力极端主义，煽动暴力或仇恨，骚扰、威胁或诽谤他人；\n• 在选举或公共卫生问题上误导他人；\n• 非法收集或处理个人数据；\n• 开发武器或用于军事目的；\n• 帮助他人做以上的事；\n• 训练其他 AI 模型。\nAI 写的歌词同样由你负责：它可能与已有作品相似，也可能有误，发布前请先检查。\n完整条款在程序文件夹的 licenses 里。").to_string()
}

fn terms_path(library: &Path) -> PathBuf {
    library.join(TERMS_FILE)
}

/// The revision of the terms accepted in this library, if any.
fn read_terms(library: &Path) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(terms_path(library)).ok()?).ok()?;
    value.get("revision").and_then(|v| v.as_str()).map(str::to_string)
}

/// The about page's lines for the models, as their licences ask: what is
/// used, under which licence, and "ACE Music" with its address in full.
pub fn flash_about() -> String {
    format!("{}\nACE Music: {}\n{}", tf!("写歌使用 {model}，依据其社区许可协议。", model = compose::MODEL_NAME), compose::ATTRIBUTION_URL,
        tf!("AI 写词使用 {model}，依据 Apache 2.0 许可证。", model = crate::lyric_model::NAME))
}

/// "ACE Music", linked to its site, after a short label saying what it is
/// (left out when there is no room for it right of `left`); drawn leftwards
/// from `right` (the middle of its right end). Legible as the licence asks:
/// the size of the app's secondary text, in the accent colour, underlined,
/// always shown. Returns its width.
pub fn ace_music_link(ui: &Ui, right: Pos2, left: f32) -> f32 {
    let painter = ui.painter();
    let (label, name) = (tr("作曲模型"), "ACE Music");
    let font = theme::sans(13.0);
    let name_w = widgets::text_width(painter, name, font.clone());
    let label_w = widgets::text_width(painter, label, font.clone());
    let rect = Rect::from_min_max(pos2(right.x - name_w, right.y - 10.0), pos2(right.x, right.y + 10.0));
    let response = ui.interact(rect, ui.id().with("ace-music-link"), Sense::click());
    let colour = if response.hovered() { Color32::WHITE } else { ICE };
    let labelled = rect.left() - 6.0 - label_w >= left;
    if labelled {
        painter.text(pos2(rect.left() - 6.0, right.y), Align2::RIGHT_CENTER, label, font.clone(), DIM);
    }
    painter.text(pos2(rect.left(), right.y), Align2::LEFT_CENTER, name, font, colour);
    painter.line_segment([pos2(rect.left(), right.y + 8.0), pos2(rect.right(), right.y + 8.0)], Stroke::new(1.0_f32, alpha(colour, 0.8)));
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    if response.on_hover_text(compose::ATTRIBUTION_URL).clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(compose::ATTRIBUTION_URL));
    }
    if labelled { name_w + 6.0 + label_w } else { name_w }
}

impl Writer {
    pub fn new(library: &Path) -> Self {
        clear_leftovers(library);
        let check = if ams_core::channel::is_dev() { SelfCheck::from_env() } else { SelfCheck::default() };
        Writer {
            reference: None,
            smart: None,
            preserve_lead: false,
            mixing: None,
            restore_form: None,
            lyric_job: None,
            lyric_draft: None,
            old_lyrics: None,
            pending_retake: None,
            pending: None,
            setup: Setup::detect(),
            composer: None,
            engine: Engine::Off,
            known: None,
            running: None,
            waiting: None,
            listen: None,
            caption: String::new(),
            lyrics: String::new(),
            ai_words: crate::lyric_tools::has_lyricist(),
            instrumental: false,
            language: String::new(),
            duration: check.secs.unwrap_or(60.0),
            advanced: false,
            bpm: None,
            key: None,
            meter: None,
            seed: check.seed,
            score: check.score,
            drafts: scan_drafts(library),
            confirm_delete: None,
            terms: read_terms(library),
            page_seen: None,
            said: Vec::new(),
            noted: String::new(),
            idle: compose::idle_exit(),
            staged: false,
            versions: check.versions.unwrap_or(1).clamp(1, MOST_VERSIONS),
            batch: None,
            next_due: false,
            pick: None,
            style_tab: 0,
            hear_original: false,
            comparing: None,
            confirm_prune: None,
            ctx: None,
            check,
        }
    }

    /// Still starting the worker for a song (for self-checks).
    pub fn starting(&self) -> bool {
        matches!(self.engine, Engine::Starting)
    }

    pub(crate) fn busy_on_exit(&self) -> bool {
        self.running() || self.lyric_job.is_some() || self.lyric_draft.is_some()
            || ((!self.lyrics.trim().is_empty() || !self.caption.trim().is_empty())
                && !self.drafts.iter().any(|d| d.request.lyrics.trim() == self.lyrics.trim()
                    && (self.caption.trim().is_empty() || d.request.caption.trim() == self.caption.trim())))
    }

    pub fn running(&self) -> bool {
        self.running.is_some() || self.smart.is_some() || self.mixing.is_some()
    }

    /// Nothing is under way that a screenshot should wait for.
    pub fn settled(&self) -> bool {
        self.staged || (!self.running() && !self.starting() && !(self.check.wait_idle && self.composer.is_some()))
    }

    /// A song can be started now, as far as the files tell (for self-checks).
    pub fn ready_to_write(&self) -> bool {
        self.setup.ready() && self.running.is_none() && !matches!(self.engine, Engine::Broken(_)) && self.known.as_ref().map_or(true, can_write)
    }

    /// Songs cannot be written on this computer as it is.
    pub fn cannot_write(&self) -> bool {
        !self.setup.ready() || matches!(&self.engine, Engine::Broken(_)) || self.known.as_ref().map_or(false, |info| !can_write(info))
    }

    /// One line for the status strip: whether this computer can write
    /// songs, from the files (and what an earlier worker said); nothing is
    /// started to find out.
    pub fn status(&self) -> (bool, String) {
        if let Some(missing) = self.setup.missing().first() {
            return (false, match missing {
                Missing::Runtime { .. } => tr("未找到作曲运行环境。").to_string(),
                Missing::Model { files, .. } => tf!("作曲模型不完整，缺少 {n} 个文件。", n = files.len()),
                Missing::Gpu => tr("写歌需要支持 CUDA 的 NVIDIA 显卡。").to_string(),
            });
        }
        if self.known.as_ref().map_or(false, |info| !can_write(info)) {
            return (false, no_gpu_text(self.known.as_ref()));
        }
        if let Engine::Broken(_) = self.engine {
            return (false, tr("作曲运行环境有问题").to_string());
        }
        if !self.setup.cuda && self.known.is_none() {
            return (true, tr("自动选择 Vulkan 或 CPU").to_string());
        }
        (true, tr("模型就绪").to_string())
    }

    /// Looked after every frame: a song asked to stop that has not stopped
    /// within [`STOP_GRACE`] ends the worker; a preview that has played to
    /// the end of a finished song lets its memory go.
    pub fn tidy(&mut self, ctx: &egui::Context) {
        if self.starting() && !self.staged {
            if let Some(waited) = self.running.as_ref().filter(|r| !r.sent).map(|r| r.started.elapsed()) {
                if waited >= START_GRACE {
                    self.running = None;
                    self.drop_batch();
                    self.release();
                    self.said.push((true, tr("本地模型处理超时。请关闭其他占用内存的程序后再试。").into()));
                } else {
                    crate::frame::after(ctx, START_GRACE - waited + Duration::from_millis(50));
                }
            }
        }
        if let Some(asked) = self.running.as_ref().and_then(|r| r.stopping).filter(|_| !self.staged) {
            let waited = asked.elapsed();
            if waited >= STOP_GRACE {
                let (composer, out) = (self.composer.take(), self.running.take().map(|running| running.out));
                self.engine = Engine::Off;
                // Beside the window: a graphics driver may take its time to
                // let the process go, and until then its files are held.
                std::thread::spawn(move || {
                    if let Some(mut composer) = composer {
                        composer.kill();
                    }
                    for leftover in out.iter().flat_map(|out| song_leftovers(out)) {
                        let _ = std::fs::remove_file(leftover);
                    }
                });
                self.listen = None;
                self.said.push((false, tr("作曲程序没有及时停下，已结束它，没有留下文件。").to_string()));
            } else {
                crate::frame::after(ctx, STOP_GRACE - waited + Duration::from_millis(50));
            }
        }
        if self.listen.as_ref().map_or(false, |l| l.done && l.player.ended()) {
            self.listen = None;
        }
        if let Some(pick) = self.pick.as_mut() {
            if let Some(e) = pick.poll() {
                self.pick = None;
                self.said.push((true, tf!("无法播放这个文件：{e}", e = e)));
            } else if pick.peaks.is_none() {
                crate::frame::after(ctx, Duration::from_millis(50));
            }
        }
        if self.listen.as_ref().map_or(false, |l| l.player.is_playing()) {
            crate::frame::animate(ctx);
        }
    }

    /// The page is on screen. When it comes back after a while away, the
    /// files are looked at again (a runtime or model installed meanwhile
    /// is found without a restart).
    pub fn seen(&mut self) {
        let away = self.page_seen.map_or(true, |t| t.elapsed() > Duration::from_secs(2));
        if away && !self.staged && self.running.is_none() && self.composer.is_none() {
            self.setup = Setup::detect();
        }
        self.page_seen = Some(Instant::now());
    }

    fn start(&mut self, ctx: &egui::Context, place: crate::model_queue::Song<'static>) {
        let ctx = ctx.clone();
        match Composer::start(&self.setup, &work_dir(), Some(self.idle), move || ctx.request_repaint()) {
            Ok(composer) => {
                let all = crate::lyric_run::Group::of_process(composer.pid());
                self.composer = Some(SongModel { composer, all, _place: place });
                self.engine = Engine::Starting;
            }
            Err(e) => self.engine = Engine::Broken(e.to_string()),
        }
    }

    /// Look for the runtime and the model again (after installing them).
    pub fn recheck(&mut self) {
        if self.running.is_some() {
            return;
        }
        self.setup = Setup::detect();
        self.release();
        self.known = None;
    }

    /// Give the GPU memory back now by ending the worker (it would end by
    /// itself after its idle time). The process ends off the window's
    /// thread: it is given a moment to quit before it is ended.
    pub(crate) fn busy_for_asr(&self) -> bool {
        self.running() || self.lyric_job.is_some() || self.starting()
    }

    pub(crate) fn yield_for_asr(&mut self) -> Option<SongModel> {
        debug_assert!(!self.busy_for_asr());
        self.take_idle_worker()
    }

    fn take_idle_worker(&mut self) -> Option<SongModel> {
        debug_assert!(self.running.is_none());
        if self.composer.is_some() { self.engine = Engine::Off; }
        self.composer.take()
    }

    pub fn release(&mut self) {
        if self.running.is_some() {
            return;
        }
        self.let_go();
        self.engine = Engine::Off;
    }

    /// The song model ends beside the window, which does not wait for it.
    fn let_go(&mut self) {
        self.waiting = None;
        if let Some(composer) = self.composer.take() {
            std::thread::spawn(move || drop(composer));
        }
    }

    /// Starts the program for the song that was asked for once the model
    /// before it has left the memory: never two in the card's memory.
    fn take_place(&mut self) -> Result<(), String> {
        let (Some(asked), Some(ctx)) = (self.waiting, self.ctx.clone()) else { return Ok(()) };
        if let Some(place) = crate::model_queue::song(Duration::ZERO) {
            self.waiting = None;
            self.start(&ctx, place);
            let Engine::Broken(e) = &self.engine else { return Ok(()) };
            let e = e.clone();
            self.running = None;
            return Err(e);
        }
        if asked.elapsed() < PLACE_GRACE {
            crate::frame::after(&ctx, Duration::from_millis(40));
            return Ok(());
        }
        self.waiting = None;
        self.running = None;
        self.engine = Engine::Off;
        Err(tr("请等待当前模型任务结束。").into())
    }

    /// A worker is up and idle: its memory can be given back.
    fn alive(&self) -> bool {
        self.running.is_none() && matches!(self.engine, Engine::Ready(_)) && (self.composer.is_some() || self.staged)
    }

    // A numeric setting has precedence. Infer a tempo from the current
    // text without writing it into the form or affecting later songs.
    fn bpm_for_request(&self) -> Option<u32> {
        self.bpm.or_else(|| smart::requested_bpm(&self.caption))
    }

    pub fn request(&self) -> SongRequest {
        let lyrics = if self.instrumental || self.preserve_lead { String::new() } else { self.lyrics.trim().to_string() };
        let language = if self.instrumental || lyrics.is_empty() {
            "unknown".to_string()
        } else if self.language.is_empty() {
            letters::language_of(&lyrics).unwrap_or("unknown").to_string()
        } else {
            compose::model_language(chinese::model_code(&self.language)).to_string()
        };
        let lyrics = if self.reference.is_some() && !lyrics.is_empty() && !lyrics.starts_with('[') {
            format!("[verse]\n{lyrics}")
        } else { lyrics };
        SongRequest {
            caption: if self.preserve_lead {
                format!("{BACKING_PROMPT}{}", self.caption.trim())
            } else if !lyrics.is_empty() && self.caption.trim().is_empty() {
                if language == "zh" {
                    // Shown when the song's settings are used again.
                    chinese::own("中文流行，清晰独唱，主歌第一句直接起唱，木吉他和钢琴轻伴奏，完整演唱主歌和副歌，短尾奏")
                } else {
                    "Acoustic pop, clear solo vocal starting on the first beat with the first line of the verse, soft guitar and piano accompaniment, full verses and chorus, short outro.".to_owned()
                }
            } else { self.caption.trim().to_string() },
            instrumental: self.instrumental || lyrics.is_empty(),
            lyrics,
            language,
            duration: self.duration as f64,
            bpm: self.bpm_for_request(),
            key: if self.preserve_lead { self.reference.as_ref().and_then(|r| r.key.clone()) } else { self.key.clone() },
            time_signature: self.meter.clone(),
            seed: self.seed,
            abc: self.score || self.reference.is_some(),
            reference_abc: self.reference.as_ref().map(|r| r.score(self.preserve_lead || self.instrumental || self.lyrics.trim().is_empty())),
            stream: true,
            keep: true,
            ..Default::default()
        }
    }

    /// The language to ask the text model for, by name, and the script for
    /// what it writes in Chinese.
    fn words_language(&self) -> (&'static str, Option<hanzi::Form>) {
        // Left open: the language the description names, else the one it is
        // written in where the characters tell. Latin letters do not: a
        // style is often described in English for a song in any language.
        let code = match self.language.as_str() {
            "" => smart::named_language(&self.caption).or_else(|| {
                // 東京夜景 is Japanese to a Japanese user.
                let own = crate::lang::current() == crate::lang::Lang::Ja && letters::kanji_only(&self.caption);
                chinese::script_code(&self.caption).filter(|_| !own)
            }).unwrap_or_default(),
            picked => picked,
        };
        match LANGUAGES.iter().find(|(c, _)| *c == code) {
            Some((code, name)) => (name, chinese::form(code, &self.caption)),
            // Then the language of the interface.
            None => match crate::lang::current() {
                lang @ (crate::lang::Lang::ZhHans | crate::lang::Lang::ZhHant) => (lang.name(), chinese::form("", &self.caption)),
                lang => (lang.name(), None),
            },
        }
    }

    // Give a non-blocking warning for dense Chinese lyrics. Estimate a
    // sung beat per character with 16 beats reserved for the arrangement.
    // Never truncate the text or silently change an explicit duration.
    fn short_for_words(&self) -> bool {
        if self.instrumental || self.preserve_lead || self.duration <= 0.0 { return false; }
        let count = sung_lines(&self.lyrics).chars().filter(|ch| ('\u{3400}'..='\u{9fff}').contains(ch)).count();
        let bpm = self.bpm_for_request().unwrap_or(96).clamp(30, 300) as f32;
        count >= 12 && self.duration * bpm / 60.0 < count as f32 + 16.
    }

    fn adopt_words(&mut self, words: String) {
        self.old_lyrics = Some(std::mem::replace(&mut self.lyrics, words));
        self.lyric_draft = None;
        self.instrumental = false;
    }

    fn undo_words(&mut self) {
        if let Some(old) = self.old_lyrics.take() { self.lyrics = old; }
    }

    fn attach_reference(&mut self, source: Reference) {
        if self.reference.is_none() {
            self.restore_form = Some((self.duration, self.bpm, self.key.clone(), self.meter.clone()));
        }
        self.duration = source.duration;
        self.bpm = Some(source.bpm);
        self.key = source.key.clone();
        self.meter = Some("4".to_string());
        self.reference = Some(source);
    }

    fn detach_reference(&mut self) {
        self.preserve_lead = false;
        self.reference = None;
        if let Some((duration,bpm,key,meter)) = self.restore_form.take() {
            self.duration = duration;
            self.bpm = bpm;
            self.key = key;
            self.meter = meter;
        }
    }

    /// Put a draft's settings back into the form, seed included.
    fn reuse(&mut self, draft: &Draft) {
        let r = &draft.request;
        // The text assistant belongs to the form it was started from.
        self.smart = None;
        self.lyric_job = None;
        self.lyric_draft = None;
        self.old_lyrics = None;
        self.caption = r.caption.strip_prefix(BACKING_PROMPT).unwrap_or(&r.caption).to_owned();
        self.lyrics = r.lyrics.clone();
        self.ai_words = self.lyrics.trim().is_empty() && crate::lyric_tools::has_lyricist();
        self.instrumental = r.instrumental;
        self.language = if r.language == chinese::SIMPLIFIED && in_cantonese(&r.lyrics) { chinese::CANTONESE.to_string() }
            else if r.language == chinese::SIMPLIFIED { chinese::code_of(&r.lyrics).unwrap_or(chinese::SIMPLIFIED).to_string() }
            else if LANGUAGES.iter().any(|(code, _)| *code == r.language) { r.language.clone() } else { String::new() };
        self.duration = (r.duration as f32).clamp(0.0, LONGEST);
        self.bpm = r.bpm;
        self.key = r.key.clone();
        self.meter = r.time_signature.clone();
        self.seed = Some(draft.seed);
        self.preserve_lead = false;
        self.reference = Reference::from_draft(draft.title.clone(), r);
        self.restore_form = None;
        self.score = r.abc && self.reference.is_none();
        self.advanced = true;
    }

    fn set_ai_words(&mut self, on: bool) {
        self.ai_words = on;
        if !on {
            // Dropping the task signals cancellation. Never replace or clear
            // the editor contents when switching to manual entry.
            self.lyric_job = None;
            self.lyric_draft = None;
        }
    }

    fn missing_words(&self) -> bool {
        !self.preserve_lead && !self.instrumental && self.lyrics.trim().is_empty()
    }

    /// Why a song cannot be started now, if it cannot.
    fn blocked(&self) -> Option<String> {
        if !self.setup.can_compute() || self.known.as_ref().map_or(false, |info| !can_write(info)) {
            return Some(no_gpu_text(self.known.as_ref()));
        }
        if !self.setup.ready() {
            return Some(tr("缺少运行环境或模型，还不能写歌。").to_string());
        }
        if let Engine::Broken(_) = &self.engine {
            return Some(tr("作曲运行环境有问题，见上方说明。").to_string());
        }
        if !self.ai_words && self.missing_words() {
            return Some(tr("请填写歌词或开启 AI 作词。").to_string());
        }
        if self.caption.trim().is_empty() && (self.instrumental || self.preserve_lead || self.lyrics.trim().is_empty()) {
            return Some(tr("请输入创作主题、风格或配器要求。").to_string());
        }
        if self.preserve_lead && self.caption.trim().chars().count() > 4000 {
            return Some(tr("描述和歌词加起来太长了，最多 4096 个字。").to_string());
        }
        let words = if self.instrumental || self.preserve_lead { "" } else { self.lyrics.trim() };
        let tag = if self.reference.is_some() && !words.is_empty() && !words.starts_with('[') { 8 } else { 0 };
        let prompt_len = if self.caption.trim().is_empty() { self.request().caption.chars().count() } else { self.caption.trim().chars().count() };
        if prompt_len + words.chars().count() + tag > 4096 {
            return Some(tr("描述和歌词加起来太长了，最多 4096 个字。").to_string());
        }
        None
    }

    /// The user accepted the use terms of this revision.
    fn accept_terms(&mut self, library: &Path) {
        let record = serde_json::json!({ "revision": compose::TERMS_REVISION, "accepted": works::today_text() });
        if let Ok(bytes) = serde_json::to_vec_pretty(&record) {
            let _ = std::fs::write(terms_path(library), bytes);
        }
        self.terms = Some(compose::TERMS_REVISION.to_string());
    }

    fn terms_accepted(&self) -> bool {
        self.terms.as_deref() == Some(compose::TERMS_REVISION)
    }

    /// Start one song (a version of a batch, or a retake): into the drafts
    /// folder, starting the worker first if there is none.
    fn begin_song(&mut self, library: &Path, ctx: &egui::Context, request: SongRequest, retake: Option<RetakeFrom>) -> Result<(), String> {
        if self.lyric_job.is_some() || self.smart.is_some() || crate::lyric_tools::model_busy() {
            return Err(tr("请等待当前模型任务结束。").into());
        }
        self.ctx = Some(ctx.clone());
        let title = if self.preserve_lead && retake.is_none() {
            let name = self.reference.as_ref().map(|r| r.title.chars().take(30).collect::<String>()).unwrap_or_default();
            format!("{name} · {}", tr("伴奏"))
        } else { title_of(&request) };
        let folder = drafts_folder(library);
        // The song, its unfinished copy and the stream of its sound must
        // fit on the disk: refused now rather than after minutes of work.
        let length = retake.as_ref().and_then(|r| self.drafts.iter().find(|d| d.path == r.from)).map_or(request.duration, |d| d.secs);
        let need = compose::disk_needed(length, request.stream);
        if let Some(free) = compose::free_space(&folder) {
            if free < need {
                return Err(tf!("磁盘空间不足：写这首歌约需 {need} MB，当前仅剩 {free} MB。", need = need / 1_000_000 + 1, free = free / 1_000_000));
            }
        }
        if let Err(e) = std::fs::create_dir_all(&folder) {
            return Err(e.to_string());
        }
        let out = match &retake {
            Some(_) => unused_path(&folder, &format!("{title} {}", tr("重写")), "wav"),
            None => unused_path(&folder, &title, "wav"),
        };
        self.listen = None;
        let original = if self.preserve_lead && retake.is_none() && request.instrumental {
            self.reference.clone().filter(|r| r.vocal.is_some())
        } else { None };
        self.running = Some(Running { original, title, request, out, sent: false, stage: None, started: Instant::now(), stopping: None, plan: None, first_sound: None, shown_secs: None, version: None, retake });
        match self.engine {
            Engine::Ready(_) if self.composer.is_some() => self.send(),
            Engine::Starting if self.composer.is_some() => Ok(()),
            _ => {
                self.let_go();
                self.engine = Engine::Starting;
                self.waiting = Some(Instant::now());
                self.take_place()
            }
        }
    }

    fn send(&mut self) -> Result<(), String> {
        let (Some(running), Some(composer)) = (self.running.as_mut(), self.composer.as_mut()) else { return Ok(()) };
        // A precision whose folder is incomplete would fail to load; ask
        // for one that is whole (only when the worker's choice is not).
        if let (Some(info), Ok(models)) = (composer.info(), &self.setup.models) {
            if let Some(precision) = compose::choose_precision(info, models) {
                running.request.precision = Some(precision.name().to_string());
            }
        }
        let request = for_model(&running.request);
        let sent = match &running.retake {
            Some(retake) => composer.retake(&request, &retake.from, retake.at, &running.out),
            None => composer.generate(&request, &running.out),
        };
        match sent {
            Ok(()) => {
                running.sent = true;
                self.listen = Some(Listen { path: running.out.clone(), player: StreamPlayer::new(48_000), done: false });
                Ok(())
            }
            Err(e) => {
                self.running = None;
                self.drop_batch();
                Err(e.to_string())
            }
        }
    }

    fn stop(&mut self) {
        let Some(running) = self.running.as_mut() else { return };
        if running.stopping.is_some() {
            return;
        }
        running.stopping = Some(Instant::now());
        // The versions not yet written are not written.
        self.batch = None;
        self.next_due = false;
        if running.sent {
            if let Some(composer) = self.composer.as_mut() {
                composer.cancel();
            }
        } else {
            // A worker stuck before hello will never acknowledge a cancel.
            // Retire it off the UI thread so a retry starts a fresh process.
            self.running = None;
            self.release();
            self.said.push((false, tr("已停止，没有留下文件。").to_string()));
        }
    }

    /// Play or pause the song being written (or the one just written).
    fn toggle_listen(&mut self) -> Result<(), String> {
        let Some(listen) = self.listen.as_mut() else { return Ok(()) };
        if listen.player.is_playing() {
            listen.player.pause();
            Ok(())
        } else {
            listen.player.play().map_err(|e| e.to_string())
        }
    }

    /// Something needs the output for itself. What is still being written
    /// only pauses: its sound so far is nowhere else.
    pub fn leave_output(&mut self) {
        if self.running() { self.pause_listening() } else { self.listen = None }
    }

    /// Something else is going to play.
    pub fn pause_listening(&mut self) {
        if let Some(listen) = &self.listen {
            listen.player.pause();
        }
    }

    /// Take in what the program has said. Returns messages for the user:
    /// (is an error, text).
    pub fn pump(&mut self) -> Vec<(bool, String)> {
        let mut said = std::mem::take(&mut self.said);
        if let Some(rx) = &self.mixing {
            match rx.try_recv() {
                Ok(Ok(result)) => {
                    self.mixing = None;
                    self.drafts.insert(0,result);
                    said.push((false, tr("原唱混音及 AI 伴奏已分别保存。").into()));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                _ => {
                    self.mixing = None;
                    said.push((true, tr("原唱混音失败。已保留生成的伴奏。").into()));
                }
            }
        }
        if let Err(e) = self.take_place() {
            self.drop_batch();
            said.push((true, e));
        }
        let Some(composer) = self.composer.as_mut() else { return said };
        let events = composer.poll();
        let mut gone = false;
        let mut refused = None;
        for event in events {
            match event {
                Event::Ready(info) => {
                    let usable = can_write(&info);
                    self.known = Some(info.clone());
                    self.engine = Engine::Ready(info);
                    if self.running.as_ref().map_or(false, |r| !r.sent) {
                        if usable {
                            if let Err(e) = self.send() {
                                said.push((true, tf!("作曲失败：{e}", e = e)));
                            }
                        } else {
                            self.running = None;
                            said.push((true, no_gpu_text(self.known.as_ref())));
                        }
                    }
                }
                Event::Stage(Stage::Loading(Load::Done)) => {}
                Event::Stage(stage) => {
                    let stop_here = self.check.stop_at.as_deref() == Some(stage_name(&stage))
                        || (self.check.stop_at.as_deref() == Some("diffusion") && matches!(stage, Stage::Diffusion { .. }));
                    if let Some(running) = self.running.as_mut() {
                        running.stage = Some(stage);
                    }
                    if stop_here {
                        self.check.stop_at = None;
                        self.stop();
                    }
                }
                Event::Plan(plan) => {
                    if let Some(running) = self.running.as_mut() {
                        running.plan = Some(plan);
                    }
                }
                Event::Score(_) => {}
                Event::Pcm(pcm) => {
                    if let Some(running) = self.running.as_mut() {
                        running.first_sound.get_or_insert(running.started.elapsed().as_secs_f64());
                        if let Some(listen) = self.listen.as_mut().filter(|l| l.path == running.out) {
                            listen.player.feed(&pcm.file, pcm.samples, pcm.gain_db);
                        }
                    }
                }
                Event::Loaded | Event::Unloaded => {}
                Event::Done(result) => {
                    if let Some(running) = self.running.take() {
                        let info = self.known.clone().unwrap_or_default();
                        let score = result.score.as_ref().map(|score| like_words(score, &running.request.lyrics));
                        let draft = Draft {
                            path: result.file.clone(),
                            title: running.title,
                            request: SongRequest { language: result.language.clone(), stream: false, ..running.request },
                            seed: result.seed,
                            secs: result.secs,
                            took: running.started.elapsed().as_secs_f64(),
                            made: works::today_text(),
                            model: format!("{} {}", compose::MODEL_NAME, info.version).trim().to_string(),
                            plan: Some(result.plan.clone()),
                            score,
                            how: Some(Made {
                                precision: result.precision.clone(),
                                render: result.render.clone(),
                                timing: Timing { first_audio: result.timing.first_audio.or(running.first_sound), ..result.timing.clone() },
                                peak_vram_gb: result.peak_vram_gb,
                                ended: result.ended.clone(),
                                gain_db: result.gain_db,
                                gpu: info.gpu.clone().unwrap_or_default(),
                                tier: info.tier.as_ref().map(|t| t.name.clone()).unwrap_or_default(),
                            }),
                            version: running.version.clone(),
                            keep: false,
                            retake: running.retake.as_ref().map(|r| RetakeOf {
                                of: r.from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                                at: result.retake_at.unwrap_or(r.at),
                                kept: false,
                            }),
                        };
                        if let Some(score) = &draft.score {
                            let _ = std::fs::write(draft.path.with_extension("abc"), score);
                        }
                        if let Ok(json) = serde_json::to_vec_pretty(&draft) {
                            if let Err(e) = ams_core::integrity::write_whole(&draft.path.with_extension("json"), &json) {
                                said.push((true, tf!("作曲失败：{e}", e = e)));
                            }
                        }
                        // Heard to the end where it is playing; otherwise its
                        // stream has done its work.
                        let stream = compose::stream_file(&result.file);
                        match self.listen.as_mut().filter(|l| l.path == result.file && l.player.is_playing()) {
                            Some(listen) => {
                                listen.player.finish(true);
                                listen.done = true;
                            }
                            None => {
                                self.listen = None;
                                let _ = std::fs::remove_file(&stream);
                            }
                        }
                        said.push((false, match (&draft.version, &draft.retake) {
                            (Some(v), _) => tf!("已生成第 {n}/{total} 版《{title}》，时长 {length}。", n = v.number, total = v.of, title = draft.title, length = clock(draft.secs)),
                            (_, Some(r)) => tf!("《{title}》已从 {time} 起重新生成，可与原版对比后选择保留版本。", title = draft.title, time = fine_clock(r.at)),
                            _ => tf!("生成完成 · {title} · 时长 {length} · 耗时 {time}", title = draft.title, length = clock(draft.secs), time = clock(draft.took)),
                        }));
                        if let Some(original) = running.original {
                            let (tx, rx) = std::sync::mpsc::channel();
                            self.mixing = Some(rx);
                            let backing = draft.clone();
                            let suffix = tr("原唱混音").to_owned();
                            let ctx = self.ctx.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(arrangement::mix_original(original, backing, &suffix));
                                if let Some(ctx) = ctx { ctx.request_repaint(); }
                            });
                        }
                        self.drafts.insert(0, draft);
                        // The next version follows at once: the worker is loaded.
                        self.next_due = self.batch.as_ref().map_or(false, |b| b.next <= b.total);
                        if !self.next_due {
                            self.batch = None;
                        }
                    }
                }
                Event::Cancelled => {
                    self.running = None;
                    self.listen = None;
                    self.drop_batch();
                    said.push((false, tr("已停止，没有留下文件。").to_string()));
                }
                Event::Failed { kind, message } => {
                    if self.running.as_ref().map_or(false, |r| r.sent) {
                        self.running = None;
                        self.listen = None;
                        self.drop_batch();
                        said.push((true, match kind {
                            FailKind::OutOfMemory => tr("显存不够，没有写完。可以缩短时长再试，或先关掉其他占用显卡的程序。").to_string(),
                            FailKind::DiskFull => tr("磁盘已满，这首歌未能写完。请释放空间后再试。").to_string(),
                            FailKind::Model => tf!("读取作曲模型失败：{e}", e = message),
                            FailKind::Runtime => tf!("作曲运行环境出错：{e}", e = message),
                            FailKind::Other => tf!("作曲失败：{e}", e = message),
                        }));
                    } else if self.running.is_some() || matches!(self.engine, Engine::Starting) {
                        // The worker refused to start (hello). It would
                        // wait for ever: it is let go with the rest below.
                        self.running = None;
                        self.drop_batch();
                        gone = true;
                        refused = Some(message);
                        said.push((true, tr("作曲运行环境有问题，见上方说明。").to_string()));
                    }
                }
                Event::Idle => {
                    self.engine = Engine::Off;
                    gone = true;
                    // A song sent in the moment the worker was leaving was
                    // never started: said so, not left as progress for ever.
                    if let Some(running) = self.running.take() {
                        self.drop_batch();
                        for leftover in song_leftovers(&running.out) {
                            let _ = std::fs::remove_file(leftover);
                        }
                        self.listen = None;
                        said.push((true, tr("作曲程序意外退出了，可以再试一次。").to_string()));
                    }
                }
                Event::Exited { log } => {
                    self.drop_batch();
                    if let Some(running) = self.running.take() {
                        for leftover in song_leftovers(&running.out) {
                            let _ = std::fs::remove_file(leftover);
                        }
                        self.listen = None;
                        said.push((true, tr("作曲程序意外退出了，可以再试一次。").to_string()));
                    }
                    if !matches!(self.engine, Engine::Broken(_)) {
                        self.engine = Engine::Crashed(log);
                    }
                    gone = true;
                }
            }
        }
        if gone {
            if let Some(composer) = self.composer.take() {
                // Still running when it refused to start: stopping it may
                // take a moment, which the window does not wait for.
                std::thread::spawn(move || drop(composer));
            }
        }
        if let Some(message) = refused {
            self.engine = Engine::Broken(message);
        }
        said
    }

    /// Where the program's log is, for reporting a problem.
    pub fn log_path() -> PathBuf {
        work_dir().join("flash.log")
    }

    /// The worker's process, while there is one (self-checks).
    pub fn worker_pid(&self) -> Option<u32> {
        self.composer.as_ref().map(|composer| composer.pid())
    }
}

/// The song model's process with its place among the heavy models. The
/// place is given back after the process has ended: fields go in order, and
/// a [`Composer`] waits for its process. What that started in turn is
/// waited for as well: some Pythons only start another one, which then
/// holds the model.
pub(crate) struct SongModel { composer: Composer, all: Option<crate::lyric_run::Group>, _place: crate::model_queue::Song<'static> }

impl Drop for SongModel {
    fn drop(&mut self) {
        if let Some(all) = &mut self.all { all.look(); }
    }
}

impl std::ops::Deref for SongModel {
    type Target = Composer;
    fn deref(&self) -> &Composer { &self.composer }
}

impl std::ops::DerefMut for SongModel {
    fn deref_mut(&mut self) -> &mut Composer { &mut self.composer }
}

impl Drop for Writer {
    /// Closing the window in the middle of a song: the worker is ended and
    /// what the song left is cleared.
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            if let Some(composer) = self.composer.as_mut() {
                composer.kill();
            }
            for leftover in song_leftovers(&running.out) {
                let _ = std::fs::remove_file(leftover);
            }
        }
    }
}

/// What was pressed on the page; carried out after drawing.
enum Pressed {
    Smart,
    PickSource,
    Generate,
    Stop,
    Release,
    Recheck,
    Listen,
    SeekListen(f64),
    Play(PathBuf),
    Seek(f64),
    Save(usize),
    Sing(PathBuf),
    Reuse(usize),
    Reveal(PathBuf),
    Delete(usize),
    /// Versions, retakes and comparisons ([`takes`]).
    Take(Asked),
}

impl App {
    pub(crate) fn pump_writer(&mut self, ctx: &egui::Context) {
        self.poll_smart(ctx);
        let said = self.writer.pump();
        if self.writer.next_due {
            if let Some(ctx) = self.writer.ctx.clone() {
                if let Err(e) = self.writer.next_version(&self.env.library, &ctx) {
                    self.error(tf!("无法启动作曲程序：{e}", e = e));
                }
            }
        }
        let shot = self.launch.screenshot.is_some();
        for (is_error, text) in said {
            if shot && !self.writer.staged {
                self.notes.push(format!("write: {text}"));
                if let Some(draft) = self.writer.drafts.first().filter(|_| !is_error) {
                    self.notes.push(format!("write: draft {} ({:.1} s, seed {}, language {}, plan {:?})", draft.path.display(), draft.secs, draft.seed, draft.request.language, draft.plan));
                    if let Some(how) = &draft.how {
                        self.notes.push(format!("write: made {how:?}"));
                    }
                    if std::mem::take(&mut self.writer.check.save) {
                        self.save_draft(0);
                        if let Some(work) = self.works.items.first() {
                            self.notes.push(format!("write: saved as work {} ({}, {:.1} s, ai {})", work.path.display(), work.format, work.secs, work.ai));
                        }
                    }
                    if let Some(draft) = self.writer.drafts.first() {
                        self.notes.push(format!("write: take {} ({}), version {:?}, retake {:?}", compose::take_file(&draft.path).display(), compose::take_file(&draft.path).is_file(), draft.version, draft.retake));
                    }
                    // Then the newest song written again from a point.
                    if !self.writer.next_due && self.writer.batch.is_none() {
                        if let (Some(at), Some(ctx)) = (self.writer.check.retake.take(), self.writer.ctx.clone()) {
                            let started = self.writer.retake(&self.env.library, &ctx, 0, at);
                            self.notes.push(format!("write: retake from {at} s started: {started:?}"));
                        }
                    }
                }
            }
            self.message = Some((is_error, text));
        }
        if shot && !self.writer.staged {
            self.note_writing();
        }
    }

    /// Self-checks: where a song being written has got to, once per change.
    fn note_writing(&mut self) {
        let Some(running) = &self.writer.running else { return };
        let (text, _) = stage_text(running.stage.filter(|_| running.sent));
        let heard = self.writer.listen.as_ref().map_or(0.0, |l| l.player.available_secs());
        let key = format!("{text}{}", heard > 0.0);
        if key != self.writer.noted {
            let sound = if heard > 0.0 { format!(" (sound so far {heard:.1} s)") } else { String::new() };
            let worker = self.writer.worker_pid().map_or("no worker".to_string(), |pid| format!("worker {pid}"));
            self.notes.push(format!("write: at {:.1} s: {text}{sound} [{worker}]", running.started.elapsed().as_secs_f64()));
            self.writer.noted = key;
        }
    }

    /// Start a song from the page: the use terms first (once per revision).
    fn write_song(&mut self, ctx: &egui::Context) {
        self.clear_lyric_error();
        if !self.writer.terms_accepted() {
            self.ask = Some(Ask::FlashTerms);
            return;
        }
        if let Err(e) = self.writer.generate(&self.env.library, ctx) {
            self.error(tf!("无法启动作曲程序：{e}", e = e));
        }
    }

    /// The use terms were accepted in the notice: remember, and write the
    /// song that was asked for.
    pub(crate) fn terms_accepted(&mut self, ctx: &egui::Context) {
        self.writer.accept_terms(&self.env.library);
        if !self.writer.staged {
            if let Some((index, at)) = self.writer.pending_retake.take() {
                self.takes_asked(ctx, takes::Asked::Retake(index, at));
                return;
            }
            match self.writer.pending.take() {
                Some(Pending::Words) => self.write_words(ctx),
                Some(Pending::Smart) => self.start_smart(ctx),
                None => self.write_song(ctx),
            }
        }
    }

    /// The AI is asked for something: the use terms come first, once per
    /// revision. `false`: it waits for them.
    fn may_use_ai(&mut self, what: Pending) -> bool {
        let may = self.writer.terms_accepted();
        if !may {
            self.writer.pending = Some(what);
            self.ask = Some(Ask::FlashTerms);
        }
        may
    }

    /// Lyrics for the theme on the page, as a draft to look at.
    fn write_words(&mut self, ctx: &egui::Context) {
        if !self.may_use_ai(Pending::Words) { return; }
        let (lang, form) = self.writer.words_language();
        self.clear_lyric_error();
        let idle = self.writer.take_idle_worker();
        self.writer.lyric_job = Some(crate::lyric_tools::Task::write(ctx.clone(), self.writer.caption.clone(), lang.to_owned(), form, self.writer.duration, idle));
    }

    pub(crate) fn write_page(&mut self, ui: &mut Ui, area: Rect, acts: &mut Vec<Act>) {
        let ctx = ui.ctx().clone();
        // Frames still come while minimized; that is not being looked at.
        if !crate::frame::hidden(&ctx) {
            self.writer.seen();
        }
        let painter = ui.painter().clone();
        theme::glass(&painter, area, 26.0);
        let inner = area.shrink(26.0);
        let split = inner.left() + (inner.width() * 0.56).round();
        let left = Rect::from_min_max(inner.min, pos2(split - 14.0, inner.bottom()));
        let right = Rect::from_min_max(pos2(split + 14.0, inner.top()), inner.max);
        painter.line_segment([pos2(split, inner.top() + 6.0), pos2(split, inner.bottom() - 6.0)], egui::Stroke::new(1.0_f32, white(18)));

        let mut pressed = Vec::new();
        self.write_form(ui, left, &mut pressed);
        self.write_drafts(ui, right, &mut pressed);

        for press in pressed {
            match press {
                Pressed::Smart => self.start_smart(&ctx),
                Pressed::PickSource => acts.push(Act::Go(crate::app::Tab::Library)),
                Pressed::Generate => self.write_song(&ctx),
                Pressed::Stop => self.writer.stop(),
                Pressed::Release => self.writer.release(),
                Pressed::Recheck => self.writer.recheck(),
                Pressed::Listen => {
                    let starting = !self.writer.listen.as_ref().map_or(true, |l| l.player.is_playing());
                    if starting {
                        // One thing plays at a time.
                        self.player = None;
                        if let Some(song) = self.song.as_mut() {
                            if !song.is_recording() {
                                song.deck.pause();
                            }
                            song.stop_preview();
                        }
                    }
                    if let Err(e) = self.writer.toggle_listen() {
                        self.error(tf!("无法播放这个文件：{e}", e = e));
                    }
                }
                Pressed::SeekListen(secs) => {
                    if let Some(listen) = &self.writer.listen {
                        listen.player.seek(secs);
                    }
                }
                Pressed::Play(path) => {
                    // The song just written, heard from its stream: stopped,
                    // or (paused) played again from its file.
                    let streamed = self.writer.listen.as_ref().filter(|l| l.path == path).map(|l| l.player.is_playing());
                    self.writer.listen = self.writer.listen.take().filter(|l| l.path != path);
                    if streamed != Some(true) {
                        self.toggle_work(&path);
                    }
                }
                Pressed::Seek(secs) => {
                    if let Some(player) = &self.player {
                        player.deck.seek(secs);
                    }
                }
                Pressed::Save(i) => self.save_draft(i),
                Pressed::Sing(path) => acts.push(Act::Sing(path)),
                Pressed::Reuse(i) => {
                    let draft = self.writer.drafts[i].clone();
                    self.writer.reuse(&draft);
                }
                Pressed::Reveal(path) => works::reveal(&path),
                Pressed::Delete(i) => {
                    if let Some(path) = self.writer.drafts.get(i).map(|d| d.path.clone()) {
                        self.forget_draft(&path);
                        remove_draft_files(&path);
                    }
                    self.writer.confirm_delete = None;
                }
                Pressed::Take(asked) => self.takes_asked(&ctx, asked),
            }
        }
    }

    /// Save a draft into the works folder in the chosen export format.
    fn save_draft(&mut self, index: usize) {
        let Some(draft) = self.writer.drafts.get(index).cloned() else { return };
        let current = FORMATS.iter().find(|f| f.0 == self.settings.export_format).unwrap_or(&FORMATS[0]);
        let (label, spec) = (current.1, current.2);
        if spec.needs_ffmpeg() && self.env.ffmpeg.is_none() {
            self.error(tr("未检测到 FFmpeg，无法导出所选格式。请选择 WAV 或不高于 96 kHz 的 FLAC。"));
            return;
        }
        let folder = Works::folder(&self.env.library);
        let out = unused_path(&folder, &draft.title, spec.format.extension());
        let lyrics = if draft.request.instrumental { String::new() } else { sung_lines(&draft.request.lyrics) };
        let tags = ams_media::Tags {
            title: Some(draft.title.clone()),
            lyrics: Some(lyrics),
            comment: Some(tf!("用 AI 写成（Sonatina · {model} · 种子 {seed}）", model = draft.model, seed = draft.seed)),
            ..Default::default()
        };
        let written = std::fs::create_dir_all(&folder)
            .map_err(ams_core::Error::from)
            .and_then(|_| ams_media::decode_all(&draft.path))
            .and_then(|audio| ams_sing::session::export_tagged(&audio, &out, spec, &tags).map(|_| audio.duration_secs()));
        match written {
            Ok(secs) => {
                self.works.add(Work { path: out.clone(), format: label.to_string(), made: works::today_text(), secs, ai: true });
                self.works.save(&self.env.library);
                self.info(tf!("已存为作品：{file}（在「曲库 → 作品」里）", file = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
            }
            Err(e) => self.error(tf!("导出失败：{e}", e = e)),
        }
    }

    fn write_form(&mut self, ui: &mut Ui, rect: Rect, pressed: &mut Vec<Pressed>) {
        let painter = ui.painter().clone();
        icons::PEN.stroke(&painter, pos2(rect.left() + 12.0, rect.top() + 15.0), 24.0, ICE, 1.6);
        let title = painter.text(pos2(rect.left() + 36.0, rect.top()), Align2::LEFT_TOP, tr("作曲"), theme::bold(22.0), TEXT);
        // What the writing program is doing, beside the title.
        let w = &self.writer;
        let (colour, status, tip): (Color32, String, Option<String>) = if !w.setup.ready() {
            (WARN, tr("组件未安装").to_string(), None)
        } else {
            match &w.engine {
                _ if w.known.as_ref().map_or(false, |info| !can_write(info)) => {
                    let tip = w.known.as_ref().and_then(|info| info.tier.as_ref()).map(|t| t.reason.clone()).filter(|r| !r.is_empty());
                    let text = if w.known.as_ref().map_or(false, WorkerInfo::gpu_too_small) { tr("显存不足") } else { tr("没有找到可用的 NVIDIA 显卡") };
                    (WARN, text.to_string(), tip)
                }
                Engine::Off if !w.setup.cuda => (ICE, tr("自动选择 Vulkan 或 CPU").to_string(), None),
                Engine::Off => (ICE, tr("模型就绪").to_string(), None),
                Engine::Ready(info) if info.device == "cpu" => (ICE, tr("CPU 作曲 · 耗时较长").to_string(), None),
                Engine::Ready(info) if info.device == "vulkan" =>
                    (ICE, format!("Vulkan + CPU · {}", info.gpu.as_deref().unwrap_or("GPU")), info.gpu.clone()),
                Engine::Starting => (DIM, tr("正在启动作曲程序…").to_string(), None),
                Engine::Ready(info) => {
                    let gpu = short_gpu(info.gpu.as_deref().unwrap_or_default());
                    let gb = info.vram_gb.map(|g| format!("{g:.0}")).unwrap_or_default();
                    (ICE, tf!("就绪 · {gpu} · 显存 {gb} GB", gpu = gpu, gb = gb), info.tier.as_ref().map(|t| t.reason.clone()).filter(|r| !r.is_empty()))
                }
                Engine::Broken(e) => (WARN, tr("作曲运行环境有问题").to_string(), Some(e.clone())),
                Engine::Crashed(log) => (WARN, tr("作曲程序意外退出了").to_string(), Some(log.clone())),
            }
        };
        let status_left = title.right() + 14.0;
        painter.circle_filled(pos2(status_left + 4.0, title.center().y + 1.0), 3.5, colour);
        let shown = widgets::elide(&painter, &status, theme::sans(13.0), rect.right() - status_left - 16.0);
        let status_rect = painter.text(pos2(status_left + 14.0, title.center().y + 1.0), Align2::LEFT_CENTER, shown, theme::sans(13.0), colour);
        if let Some(tip) = tip {
            ui.interact(status_rect, ui.id().with("write-status"), Sense::hover()).on_hover_text(tip);
        }

        let strip = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 46.0), rect.max);
        let body = Rect::from_min_max(pos2(rect.left(), rect.top() + 44.0), pos2(rect.right(), strip.top() - 12.0));
        let mut body_ui = child(ui, body, "write-form");
        if self.writer.smart.is_some() || self.writer.mixing.is_some() { body_ui.disable(); }
        egui::ScrollArea::vertical().id_salt("write-form-scroll").auto_shrink([false, false]).show(&mut body_ui, |ui| {
            self.write_fields(ui, pressed, body.height());
        });
        self.write_strip(ui, strip, pressed);
    }

    fn ai_switch(&mut self, ui: &mut Ui, row: Rect, at: f32, editable: bool) -> f32 {
        let label = tr("AI 作词");
        let title = theme::sans(13.);
        let width = widgets::text_width(ui.painter(), label, title.clone());
        let start = if at + width + 49. <= row.right() { pos2(at, row.center().y) }
            else { ui.allocate_exact_size(vec2(row.width(), 34.), Sense::hover()).0.left_center() };
        let on = self.writer.ai_words;
        let ink = if !editable { FAINT } else if on { TEXT } else { DIM };
        let text = ui.painter().text(start, Align2::LEFT_CENTER, label, title, ink);
        let hit = widgets::click(ui, text.expand2(vec2(3., 5.)), "words-label", editable);
        let centre = pos2(start.x + width + 28., start.y);
        let toggle = widgets::toggle(ui, "words-toggle", centre, on, editable, label);
        if toggle.clicked() || hit.clicked() {
            if !on && !crate::lyric_tools::has_lyricist() {
                self.info(crate::lyric_tools::why_no_lyricist());
            } else {
                self.writer.set_ai_words(!on);
            }
        }
        if start.y == row.center().y { centre.x + 21. } else { row.right() }
    }

    fn lyric_language(&mut self, ui: &mut Ui, row: Rect, after: f32, editable: bool) {
        let lang = |key: &str| LANGUAGES.iter().find(|(code, _)| *code == key).map(|(_, name)| *name);
        let auto = match chinese::code_of(&self.writer.lyrics).and_then(lang) {
            Some(name) => tf!("自动（{name}）", name = name),
            None => tr("自动").to_string(),
        };
        let label = tr("歌词语言");
        let shown = lang(&self.writer.language).unwrap_or(&auto);
        let font = theme::sans(13.);
        let label_w = widgets::text_width(ui.painter(), label, font.clone());
        let field_w = (widgets::text_width(ui.painter(), shown, font.clone()) + 36.).max(114.);
        let total = label_w + 8. + field_w;
        let line = if after + 8. + total <= row.right() { row }
            else { ui.allocate_exact_size(vec2(row.width(), 34.), Sense::hover()).0 };
        let y = line.center().y;
        let rect = Rect::from_center_size(pos2(line.right() - field_w * 0.5, y), vec2(field_w, 30.));
        let button = widgets::click(ui, rect, "write-language", editable);
        let popup = button.id.with("menu");
        if button.clicked() { ui.memory_mut(|m| m.toggle_popup(popup)); }
        if self.launch.screenshot.is_some() && self.launch.screen.as_deref() == Some("write-language") {
            ui.memory_mut(|m| m.open_popup(popup));
        }
        let open = ui.memory(|m| m.is_popup_open(popup));
        let hot = (open || button.hovered()) && editable;
        let painter = ui.painter();
        painter.text(pos2(rect.left() - 8., y), Align2::RIGHT_CENTER, label, font.clone(), DIM);
        painter.rect_filled(rect, 15., alpha(ICE, if hot { 0.17 } else { 0.08 }));
        painter.rect_stroke(rect, 15., Stroke::new(1.0_f32, alpha(ICE, if hot { 0.8 } else { 0.28 })), StrokeKind::Inside);
        painter.text(pos2(rect.center().x - 7., y), Align2::CENTER_CENTER, shown, font, if editable { TEXT } else { DIM });
        let x = rect.right() - 16.;
        let dy = if open { -2. } else { 2. };
        for dx in [-4., 4.] {
            painter.line_segment([pos2(x + dx, y - dy), pos2(x, y + dy)], Stroke::new(1.6_f32, ICE));
        }
        if !open { return; }
        if !editable || !ui.is_rect_visible(rect) {
            ui.memory_mut(|m| m.close_popup());
            return;
        }
        let side = if ui.ctx().screen_rect().bottom() - rect.bottom() < 340. {
            egui::AboveOrBelow::Above
        } else { egui::AboveOrBelow::Below };
        let mut menu = child(ui, rect, "language-popup");
        menu.visuals_mut().window_fill = Color32::from_rgb(28, 46, 79);
        menu.visuals_mut().window_stroke = Stroke::new(1.0_f32, alpha(ICE, 0.26));
        menu.visuals_mut().menu_corner_radius = 14.into();
        let width = (field_w + 4.).max(144.);
        // Right-align the menu to the form, leaving the draft list clear.
        let mut anchor = button;
        let outer = width + egui::Frame::popup(menu.style()).total_margin().sum().x;
        anchor.rect.min.x = anchor.rect.right() - outer;
        anchor.rect = anchor.rect.expand2(vec2(0., 4.));
        egui::popup_above_or_below_widget(&menu, popup, &anchor, side, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            ui.spacing_mut().item_spacing.y = 1.;
            for (code, name) in std::iter::once(("", auto.as_str())).chain(LANGUAGES) {
                let active = self.writer.language == code;
                let (area, resp) = ui.allocate_exact_size(vec2(width, 28.), Sense::click());
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                if resp.hovered() || active {
                    ui.painter().rect_filled(area, 9., alpha(ICE, if resp.hovered() {0.19} else {0.11}));
                }
                let col = if active { ICE } else { TEXT };
                ui.painter().text(area.left_center() + vec2(10.,0.), Align2::LEFT_CENTER, name, theme::sans(13.), col);
                if active { icons::CHECK.stroke(ui.painter(), area.right_center() - vec2(15.,0.), 17., ICE, 2.); }
                if resp.clicked() { self.writer.language = code.into(); }
            }
        });
    }

    // Error toasts persist until dismissed. Retrying this model should
    // not display the previous failure beside an active generation job.
    fn clear_lyric_error(&mut self) {
        if self.message.as_ref().is_some_and(|(error, text)| *error &&
            [tr("本地模型未返回有效结果。"), tr("未安装本地歌词工具。"),
             tr("本地模型意外退出，请再试一次。"), tr("本地模型处理超时。请关闭其他占用内存的程序后再试。"),
             tr("Sonatina 的程序文件已损坏。")]
                .contains(&text.as_str())) {
            self.message = None;
        }
    }

    // Reserve room for the action before placing the language selector.
    // The full-width draft preview stays below the controls.
    fn lyric_assistant(&mut self, ui: &mut Ui, row: Rect, at: f32, editable: bool) -> f32 {
        if !self.writer.ai_words {
            if self.writer.old_lyrics.is_none() { return at; }
            let undo = tr("撤销");
            let w = widgets::pill_width(ui.painter(), undo, false, 26.);
            let pos = if at + w <= row.right() { pos2(at, row.center().y) }
                else { ui.allocate_exact_size(vec2(row.width(), 34.), Sense::hover()).0.left_center() };
            if widgets::pill(ui, "words-undo", pos, 26., None, undo, Pill::Ghost, editable).0.clicked() {
                self.writer.undo_words();
            }
            return if pos.y == row.center().y { at + w } else { at };
        }
        if let Some(result) = self.writer.lyric_job.as_ref().and_then(|job| job.poll()) {
            self.writer.lyric_job = None;
            match result {
                Ok(words) => self.writer.lyric_draft = Some(words),
                Err(message) => self.error(message),
            }
        }
        let busy = self.writer.lyric_job.is_some();
        let pending = self.writer.lyric_draft.is_some();
        let label = if pending { tr("采用歌词") } else { tr("生成词稿") };
        let extra = if busy || pending { Some(tr("取消")) }
            else if self.writer.old_lyrics.is_some() { Some(tr("撤销")) } else { None };
        let needed = widgets::pill_width(ui.painter(), label, false, 26.0)
            + extra.map_or(0.0, |s| 8.0 + widgets::pill_width(ui.painter(), s, false, 28.0))
            + if busy { 28.0 } else { 0.0 };
        let start = if at + needed <= row.right() { pos2(at, row.center().y) }
            else { ui.allocate_exact_size(vec2(row.width(), 34.), Sense::hover()).0.left_center() };
        let (button, _) = widgets::pill(ui, "words", start, 26.0, None, label, if pending { Pill::Peach } else { Pill::Ghost }, editable && !busy);
        if button.clicked() {
            if let Some(words) = self.writer.lyric_draft.take() {
                self.writer.adopt_words(words);
            } else if self.writer.caption.trim().is_empty() {
                self.info(tr("请输入创作主题、风格或配器要求。"));
            } else {
                self.write_words(ui.ctx());
            }
        }
        let right = pos2(button.rect.right() + 8.0, start.y);
        if busy || pending {
            let cancel = widgets::pill(ui, "words-stop", right, 28.0, None, tr("取消"), Pill::Ghost, true).0;
            if cancel.clicked() {
                self.writer.lyric_job = None;
                self.writer.lyric_draft = None;
            }
            if busy {
                let area = Rect::from_center_size(pos2(cancel.rect.right() + 16., start.y), vec2(20.,20.));
                ui.put(area, egui::Spinner::new());
            }
        } else if self.writer.old_lyrics.is_some()
            && widgets::pill(ui, "words-undo", right, 28.0, None, tr("撤销"), Pill::Ghost, editable).0.clicked() {
            self.writer.undo_words();
        }
        if start.y == row.center().y { start.x + needed } else { at }
    }

    fn lyric_preview(&self, ui: &mut Ui, width: f32) {
        if let Some(words) = &self.writer.lyric_draft {
            let galley = widgets::wrap(ui.painter(), words, theme::sans(14.0), ICE, width - 18.0);
            let area = ui.allocate_exact_size(vec2(width, galley.size().y + 16.0), Sense::hover()).0;
            theme::well(ui.painter(), area, 10.0);
            ui.painter().galley(area.min + vec2(9.0, 8.0), galley, ICE);
        }
    }

    fn write_fields(&mut self, ui: &mut Ui, pressed: &mut Vec<Pressed>, viewport: f32) {
        let width = ui.available_width() - 12.0;
        let start = ui.cursor().top();
        let rest_id = ui.id().with("write-rest");
        let rest = ui.data(|d| d.get_temp::<f32>(rest_id)).unwrap_or(300.0);
        let lyrics_h = (viewport - rest).clamp(120.0, 340.0).round();
        let mut lyrics_used = 0.0;
        let heading = |ui: &mut Ui, text: &str| {
            ui.add_space(10.0);
            let r = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover()).0;
            ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, text, theme::sans(13.5), TEXT);
        };
        let note = |ui: &mut Ui, text: &str, colour: Color32| -> Response {
            let galley = widgets::wrap(ui.painter(), text, theme::sans(12.5), colour, width);
            let r = ui.allocate_exact_size(vec2(width, galley.size().y + 4.0), Sense::hover());
            ui.painter().galley(r.0.min + vec2(0.0, 2.0), galley, colour);
            r.1
        };

        // What is missing, when something is: the problem only.
        let missing: Vec<String> = self
            .writer
            .setup
            .missing()
            .into_iter()
            .map(|m| match m {
                Missing::Runtime { .. } => tr("未找到作曲运行环境。").to_string(),
                Missing::Model { files, .. } => tf!("作曲模型不完整，缺少 {n} 个文件。", n = files.len()),
                Missing::Gpu => tr("写歌需要支持 CUDA 的 NVIDIA 显卡。").to_string(),
            })
            .collect();
        let broken = match &self.writer.engine {
            Engine::Broken(e) => Some(e.clone()),
            _ => None,
        };
        if !missing.is_empty() || broken.is_some() {
            ui.add_space(4.0);
            for text in &missing {
                note(ui, &format!("• {text}"), WARN);
            }
            if let Some(e) = &broken {
                note(ui, &format!("• {}", tr("作曲运行环境有问题")), WARN).on_hover_text(e);
            }
            ui.add_space(4.0);
            let r = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover()).0;
            if widgets::pill(ui, "write-recheck", pos2(r.left(), r.center().y), 32.0, Some(&icons::RESTART), tr("重新检查"), Pill::Frost, self.writer.running.is_none()).0.clicked() {
                pressed.push(Pressed::Recheck);
            }
        }

        let editable = !self.writer.running();
        heading(ui, tr("描述"));
        text_box(ui, "write-caption", &mut self.writer.caption, tr("风格、乐器、情绪、人声……例如：温暖的原声流行，轻柔的女声，木吉他和钢琴，慢板"), 74.0, editable, None);
        ui.add_space(6.0);
        self.assisted_controls(ui, width, editable, pressed);
        self.style_helper(ui, width, editable);

        if self.writer.preserve_lead {
            note(ui, tr("生成独立伴奏，再与原唱人声混合。仅作用于改编文件，不影响 K 歌录音。"), ICE);
        } else {
        // Lyrics: the heading, sung or instrumental, and the language share
        // one row, so the lyrics box gets the height.
        ui.add_space(10.0);
        let vocal = [tr("有歌词"), tr("纯音乐")];
        let head_font = theme::sans(13.5);
        let (row, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
        let head = ui.painter().text(pos2(row.left(), row.center().y), Align2::LEFT_CENTER, tr("歌词"), head_font.clone(), TEXT);
        let vocal_w = vocal.iter().map(|l| widgets::pill_width(ui.painter(), l, false, 30.0)).sum::<f32>() + 8.0;
        let chips_left = head.right() + 10.0;
        if let (Some(i), _) = widgets::chips(ui, "write-vocal", pos2(chips_left, row.top() + 2.0), vocal_w + 1.0, &vocal, self.writer.instrumental as usize) {
            if editable {
                self.writer.instrumental = i == 1;
                // A hidden task would block the smart action indefinitely.
                if self.writer.instrumental { self.writer.lyric_job = None; }
            }
        }
        if !self.writer.instrumental {
            let end = self.ai_switch(ui, row, chips_left + vocal_w + 14., editable);
            let extra = self.writer.lyric_draft.is_some() || self.writer.lyric_job.is_some()
                || (self.writer.ai_words && self.writer.old_lyrics.is_some());
            let actions = self.lyric_assistant(ui, row, if extra { row.right() } else { end + 4. }, editable);
            self.lyric_language(ui, row, if extra { end } else { actions }, editable && self.writer.lyric_job.is_none());
            self.lyric_preview(ui, width);
            ui.add_space(4.0);
            let hint = if self.writer.ai_words { tr("每行一句，支持 [verse]、[chorus]、[bridge]。留空时由智能创作生成歌词。") }
                else { tr("每行一句，可添加 [verse]、[chorus] 等段落标记。") };
            text_box(ui, "write-lyrics", &mut self.writer.lyrics, hint, lyrics_h, editable, Some(lyrics_id()));
            lyrics_used = lyrics_h + 4.0;
            ui.add_space(6.0);
            self.tag_row(ui, width, editable);
        }

        }
        // Length: all the way left lets the model choose.
        ui.add_space(8.0);
        let r = ui.allocate_exact_size(vec2(width, 52.0), Sense::hover()).0;
        let mut duration = self.writer.duration;
        let shown = if duration <= 0.0 { tr("自动").to_string() } else { clock(duration as f64) };
        if self.writer.reference.is_some() {
            ui.painter().text(r.left_center(), Align2::LEFT_CENTER, format!("{}  {shown}   ·   {} BPM   ·   4/4", tr("时长"), self.writer.bpm.unwrap_or(96)), theme::sans(14.0), TEXT);
        } else if widgets::setting(ui, "write-duration", r, tr("时长"), &mut duration, 0.0..=LONGEST, LENGTH_STEP, 60.0, &shown, tr("越长写得越慢。拖到最左边是「自动」：由模型决定长度，至少 30 秒。")).changed && editable {
            // Automatic, or 10 s and more.
            if duration > 0.0 && duration < SHORTEST {
                duration = if self.writer.duration < duration { SHORTEST } else { 0.0 };
            }
            self.writer.duration = duration;
        }
        ui.add_space(4.0);
        if !self.writer.preserve_lead { self.versions_row(ui, width, editable); }

        // The rest is optional: left alone, the model decides.
        ui.add_space(6.0);
        let r = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
        let open = self.writer.advanced;
        let set = [self.writer.bpm.is_some(), self.writer.key.is_some(), self.writer.meter.is_some(), self.writer.seed.is_some(), self.writer.score].iter().filter(|b| **b).count();
        let label = if set > 0 && !open { tf!("更多设置（已设定 {n} 项）", n = set) } else { tr("更多设置").to_string() };
        let hot = r.1.hovered();
        (if open { &icons::MINUS } else { &icons::PLUS }).stroke(ui.painter(), pos2(r.0.left() + 8.0, r.0.center().y), 14.0, if hot { TEXT } else { DIM }, 1.5);
        ui.painter().text(pos2(r.0.left() + 24.0, r.0.center().y), Align2::LEFT_CENTER, label, theme::sans(13.5), if hot { TEXT } else { DIM });
        if r.1.clicked() {
            self.writer.advanced = !open;
        }
        if open {
            ui.add_space(4.0);
            ui.add_enabled_ui(editable, |ui| {
                egui::Grid::new("write-advanced").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
                    ui.label(RichText::new(tr("速度")).color(TEXT));
                    ui.add_enabled_ui(self.writer.reference.is_none(), |ui| { ui.horizontal(|ui| {
                        let mut fixed = self.writer.bpm.is_some();
                        if ui.checkbox(&mut fixed, tr("指定")).changed() {
                            self.writer.bpm = fixed.then_some(90);
                        }
                        if let Some(bpm) = self.writer.bpm.as_mut() {
                            ui.add(egui::DragValue::new(bpm).range(30..=300).suffix(" BPM"));
                        }
                    }); });
                    ui.end_row();

                    ui.label(RichText::new(tr("调")).color(TEXT));
                    let shown = self.writer.key.as_deref().map(key_label).unwrap_or_else(|| tr("自动").to_string());
                    ui.add_enabled_ui(!self.writer.preserve_lead, |ui| { egui::ComboBox::from_id_salt("write-key").selected_text(shown).height(320.0).show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.writer.key, None, tr("自动"));
                        for mode in ["major", "minor"] {
                            for note in NOTES {
                                let key = format!("{note} {mode}");
                                let label = key_label(&key);
                                ui.selectable_value(&mut self.writer.key, Some(key), label);
                            }
                        }
                    }); });
                    ui.end_row();

                    ui.label(RichText::new(tr("拍子")).color(TEXT));
                    ui.add_enabled_ui(self.writer.reference.is_none(), |ui| { ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.writer.meter, None, tr("自动"));
                        for (value, shown) in METERS {
                            ui.selectable_value(&mut self.writer.meter, Some(value.to_string()), shown);
                        }
                    }); });
                    ui.end_row();

                    ui.label(RichText::new(tr("种子")).color(TEXT));
                    ui.horizontal(|ui| {
                        let mut fixed = self.writer.seed.is_some();
                        if ui.checkbox(&mut fixed, tr("固定")).on_hover_text(tr("同样的设置加同样的种子，会写出同一首歌；不固定则每次都不同。")).changed() {
                            self.writer.seed = fixed.then_some(self.writer.drafts.first().map_or(42, |d| d.seed));
                        }
                        if let Some(seed) = self.writer.seed.as_mut() {
                            ui.add(egui::DragValue::new(seed).range(0..=i32::MAX as i64));
                        }
                    });
                    ui.end_row();

                    ui.label(RichText::new(tr("乐谱")).color(TEXT));
                    if self.writer.reference.is_some() { ui.label(tr("原唱旋律")); } else {
                    ui.checkbox(&mut self.writer.score, tr("先写 ABC 乐谱")).on_hover_text(tr("先写出乐谱再写音乐：更慢，第一声出来得更晚；乐谱和歌一起保存。"));
                    }
                    ui.end_row();
                });
            });
        }
        ui.add_space(10.0);

        let measured = ui.cursor().top() - start - lyrics_used;
        if (measured - rest).abs() > 0.5 {
            ui.data_mut(|d| d.insert_temp(rest_id, measured));
            ui.ctx().request_repaint();
        }
    }

    /// The key that starts a song, or the progress of the one being written.
    fn write_strip(&mut self, ui: &mut Ui, strip: Rect, pressed: &mut Vec<Pressed>) {
        let painter = ui.painter().clone();
        let y = strip.center().y;
        if let Some(running) = &self.writer.running {
            let (text, fraction) = if running.stopping.is_some() { (tr("正在停止…").to_string(), None) } else { stage_text(running.stage.filter(|_| running.sent)) };
            let stop_width = widgets::pill_width(&painter, tr("停止"), true, 36.0);
            let text_right = strip.right() - stop_width - 16.0;
            let stage = match (&running.version, &running.retake) {
                (Some(v), _) => format!("{} · {text}", tf!("第 {n}/{total} 版", n = v.number, total = v.of)),
                (_, Some(r)) => format!("{} · {text}", tf!("从 {time} 起重写", time = fine_clock(r.at))),
                _ => text,
            };
            let head = tf!("《{title}》 {stage}", title = running.title, stage = stage);
            painter.text(pos2(strip.left(), y - 9.0), Align2::LEFT_CENTER, widgets::elide(&painter, &head, theme::sans(14.0), text_right - strip.left()), theme::sans(14.0), TEXT);
            let elapsed = tf!("已用时 {time}", time = clock(running.elapsed()));
            let elapsed_w = widgets::text_width(&painter, &elapsed, theme::sans(12.0));
            let track = Rect::from_min_max(pos2(strip.left(), y + 9.0), pos2(text_right - elapsed_w - 14.0, y + 13.0));
            painter.rect_filled(track, 2.0, white(24));
            match fraction {
                Some(f) => {
                    painter.rect_filled(Rect::from_min_max(track.min, pos2(track.left() + track.width() * f.clamp(0.0, 1.0), track.bottom())), 2.0, ICE);
                }
                None => {
                    // No measurable progress in this part: a moving mark,
                    // not a made-up percentage.
                    let t = if self.writer.staged { 0.35 } else { (ui.ctx().input(|i| i.time) * 0.6).fract() as f32 };
                    let x = track.left() + (track.width() - 60.0).max(0.0) * t;
                    painter.rect_filled(Rect::from_min_max(pos2(x, track.top()), pos2(x + 60.0, track.bottom())), 2.0, alpha(ICE, 0.7));
                    if !self.writer.staged {
                        crate::frame::animate(ui.ctx());
                    }
                }
            }
            painter.text(pos2(track.right() + 12.0, track.center().y), Align2::LEFT_CENTER, elapsed, theme::sans(12.0), DIM);
            ui.ctx().request_repaint_after(Duration::from_millis(500));
            if widgets::pill(ui, "write-stop", pos2(strip.right() - stop_width, y), 36.0, Some(&icons::STOP), tr("停止"), Pill::Frost, running.stopping.is_none()).0.clicked() {
                pressed.push(Pressed::Stop);
            }
            return;
        }
        if self.writer.mixing.is_some() {
            painter.text(strip.left_center(), Align2::LEFT_CENTER, tr("原唱混音"), theme::sans(14.0), ICE);
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            return;
        }
        if let Some(job) = &self.writer.smart {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            let text = if job.writing { tr("歌词生成中") } else { tr("创作参数分析中") };
            painter.text(strip.left_center(), Align2::LEFT_CENTER, text, theme::sans(14.0), ICE);
            let stop = tr("取消");
            let x = strip.right() - widgets::pill_width(&painter, stop, false, 32.0);
            if widgets::pill(ui, "stop-smart", pos2(x, y), 32.0, None, stop, Pill::Frost, true).0.clicked() {
                self.writer.smart = None;
            }
            return;
        }
        let blocked = self.writer.blocked();
        let versions = self.writer.versions.clamp(1, MOST_VERSIONS);
        let auto = self.writer.ai_words && self.writer.missing_words();
        let go_text = if self.writer.preserve_lead { tr("原唱混音").to_string() } else if versions > 1 {
            tf!("写 {n} 个版本", n = versions)
        } else if auto {
            tr("开始生成").to_string()
        } else if self.writer.instrumental {
            tr("生成纯音乐").to_string()
        } else { tr("按词作曲").to_string() };
        let (go, width) = widgets::pill(ui, "write-go", pos2(strip.left(), y), 42.0, Some(&icons::WAND), &go_text, Pill::Solid, blocked.is_none() && self.writer.lyric_job.is_none() && (self.writer.instrumental || self.writer.preserve_lead || self.writer.lyric_draft.is_none()));
        if go.clicked() {
            pressed.push(if auto { Pressed::Smart } else { Pressed::Generate });
        }
        let mut right = strip.right();
        if self.writer.alive() {
            let cpu = self.writer.known.as_ref().map_or(!self.writer.setup.cuda, |i| i.device != "cuda");
            let release = if cpu { tr("释放内存") } else { tr("释放显存") };
            let w = widgets::pill_width(&painter, release, false, 32.0);
            right -= w;
            let minutes = (self.writer.idle.as_secs_f64() / 60.0).ceil().max(1.0) as u64;
            let tip = format!("{}\n{}", if cpu { tr("释放内存") } else { tr("将作曲模型移出显存，供其他程序使用。下次写歌时会重新载入，需要更长时间。") }, tf!("生成结束后空闲 {n} 分钟将自动释放资源。", n = minutes));
            if widgets::pill(ui, "write-release", pos2(right, y), 32.0, None, release, Pill::Ghost, true).0.on_hover_text(tip).clicked() {
                pressed.push(Pressed::Release);
            }
            right -= 12.0;
        }
        let hint = if let Some(reason) = blocked {
            reason
        } else if !self.writer.instrumental && !self.writer.preserve_lead && self.writer.lyric_draft.is_some() {
            tr("请先采用或取消歌词草稿。").to_owned()
        } else if self.writer.short_for_words() {
            tr("歌词较密，末句可能不完整。可增加时长。").to_owned()
        } else { return };
        let colour = WARN;
        // Up to two lines beside the key, centred on it.
        let area = Rect::from_min_max(pos2(strip.left() + width + 14.0, strip.top()), pos2(right, strip.bottom()));
        let galley = widgets::wrap(&painter, &hint, theme::sans(12.5), colour, area.width());
        if galley.size().y <= area.height() {
            painter.galley(pos2(area.left(), y - galley.size().y / 2.0), galley, colour);
        } else {
            widgets::fit_paragraph(&painter, area, &hint, 12.0, 11.0, colour);
        }
    }

    /// The song being written, at the top of the list: its plan, and the
    /// sound so far to listen to.
    fn writing_card(&self, ui: &mut Ui, pressed: &mut Vec<Pressed>) {
        let Some(running) = &self.writer.running else { return };
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, 104.0), Sense::hover());
        let painter = ui.painter().clone();
        let card = row.shrink2(vec2(0.0, 4.0));
        painter.rect_filled(card, 16.0, alpha(ICE, 0.08));
        painter.rect_stroke(card, 16.0, Stroke::new(1.0_f32, alpha(ICE, 0.32)), StrokeKind::Inside);
        let (y1, y2, y3) = (card.top() + 22.0, card.top() + 46.0, card.bottom() - 22.0);
        let listen = self.writer.listen.as_ref().filter(|l| l.path == running.out);
        let heard = listen.map_or(0.0, |l| l.player.available_secs());
        let playing = listen.map_or(false, |l| l.player.is_playing());
        let (icon, tip) = if playing { (&icons::PAUSE, tr("暂停")) } else { (&icons::PLAY, tr("边写边听")) };
        if widgets::glyph(ui, "writing-play", pos2(card.left() + 24.0, y1), 18.0, icon, true, listen.is_some() && running.stopping.is_none(), Color32::WHITE, tip).clicked() {
            pressed.push(Pressed::Listen);
        }
        let tag = match (&running.version, &running.retake) {
            (Some(v), _) => tf!("正在写第 {n}/{total} 版", n = v.number, total = v.of),
            (_, Some(_)) => tr("正在重写").to_string(),
            _ => tr("正在写").to_string(),
        };
        painter.text(pos2(card.right() - 14.0, y1), Align2::RIGHT_CENTER, &tag, theme::sans(12.0), ICE);
        let tag_w = widgets::text_width(&painter, &tag, theme::sans(12.0));
        let name = widgets::elide(&painter, &running.title, theme::bold(15.0), card.width() - 70.0 - tag_w);
        painter.text(pos2(card.left() + 46.0, y1), Align2::LEFT_CENTER, name, theme::bold(15.0), TEXT);
        let about = match (&running.plan, &running.retake) {
            (_, Some(r)) => tf!("从 {time} 起重写，之前的保持不变", time = fine_clock(r.at)),
            (Some(plan), _) => plan_line(plan),
            (None, _) => tr("模型正在构思速度、调性和结构").to_string(),
        };
        painter.text(pos2(card.left() + 46.0, y2), Align2::LEFT_CENTER, widgets::elide(&painter, &about, theme::sans(12.5), card.width() - 60.0), theme::sans(12.5), DIM);
        if heard > 0.0 {
            let total = running.expected_secs().max(heard);
            let now = listen.map_or(0.0, |l| l.player.position_secs());
            let line = Rect::from_min_max(pos2(card.left() + 46.0, y3 - 2.0), pos2(card.right() - 110.0, y3 + 2.0));
            // What has arrived, under the position.
            painter.rect_filled(Rect::from_min_max(pos2(line.left(), y3 - 2.5), pos2(line.left() + line.width() * (heard / total) as f32, y3 + 2.5)), 2.5, alpha(ICE, 0.35));
            if let Some(f) = widgets::scrub(ui, "writing-scrub", line, (now / total) as f32, true) {
                pressed.push(Pressed::SeekListen((f as f64 * total).min(heard)));
            }
            let waiting = listen.map_or(false, |l| l.player.waiting());
            let text = if waiting { tr("等后面的声音…").to_string() } else { format!("{} / {}", clock(now), clock(heard)) };
            painter.text(pos2(card.right() - 14.0, y3), Align2::RIGHT_CENTER, text, theme::sans(11.5), if waiting { ICE } else { DIM });
        } else {
            let text = if running.stopping.is_some() { tr("正在停止…") } else { tr("渲染开始后可试听。") };
            let galley = widgets::wrap(&painter, text, theme::sans(12.0), FAINT, card.width() - 60.0);
            painter.galley(pos2(card.left() + 46.0, y3 - galley.size().y / 2.0), galley, FAINT);
        }
    }

    fn write_drafts(&mut self, ui: &mut Ui, rect: Rect, pressed: &mut Vec<Pressed>) {
        let painter = ui.painter().clone();
        let title = painter.text(rect.left_top() + vec2(0.0, 3.0), Align2::LEFT_TOP, tr("生成记录"), theme::bold(17.0), TEXT);
        let mut taken = title.right();
        if !self.writer.drafts.is_empty() {
            taken = painter.text(pos2(title.right() + 10.0, title.center().y + 1.0), Align2::LEFT_CENTER, tf!("{len} 首", len = self.writer.drafts.len()), theme::sans(12.5), DIM).right();
        }
        // The model's name, linked to its site: always in view on this page.
        ace_music_link(ui, pos2(rect.right() - 4.0, title.center().y + 1.0), taken + 16.0);

        // The format "save as a work" writes, along the bottom.
        let chips_h = widgets::format_choice_height(&painter, rect.width(), &self.settings.export_format) + 14.0;
        let foot = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 22.0 - chips_h), rect.max);
        painter.text(foot.left_top(), Align2::LEFT_TOP, tr("存为作品时的格式"), theme::sans(13.0), DIM);
        let mut format_ui = child(ui, Rect::from_min_max(foot.left_top() + vec2(0.0, 22.0), foot.max), "write-format");
        if widgets::format_choice(&mut format_ui, "write-format", rect.width(), &mut self.settings.export_format) {
            self.settings.save(&self.env.library);
        }

        let list = Rect::from_min_max(pos2(rect.left(), rect.top() + 40.0), pos2(rect.right(), foot.top() - 12.0));
        if self.writer.drafts.is_empty() && self.writer.running.is_none() {
            painter.text(pos2(list.left(), list.top() + 18.0), Align2::LEFT_TOP, tr("暂无生成记录。"), theme::sans(14.0), DIM);
            return;
        }
        let busy = self.writer.running();
        let mut asked = Vec::new();
        let mut ui = child(ui, list, "write-drafts");
        egui::ScrollArea::vertical().id_salt("write-drafts-scroll").auto_shrink([false, false]).show(&mut ui, |ui| {
            self.writing_card(ui, pressed);
            let mut headed: Vec<&str> = Vec::new();
            for (index, draft) in self.writer.drafts.iter().enumerate() {
                // The versions of one request under one heading.
                if let Some(batch) = draft.version.as_ref().map(|v| v.batch.as_str()).filter(|b| !headed.contains(b)) {
                    headed.push(batch);
                    let count = self.writer.drafts.iter().filter(|d| d.version.as_ref().map_or(false, |v| v.batch == batch)).count();
                    if count > 1 || self.writer.writing_batch(batch) {
                        self.batch_header(ui, batch, count, &mut asked);
                    }
                }
                let picking = self.writer.pick.as_ref().map_or(false, |p| p.path == draft.path);
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, if picking { 104.0 + PICKER_HEIGHT } else { 104.0 }), Sense::hover());
                let painter = ui.painter().clone();
                let playing = self.player.as_ref().filter(|p| p.path == draft.path);
                // The song just written, still heard from its stream.
                let streaming = self.writer.listen.as_ref().filter(|l| l.path == draft.path && l.done);
                let exists = self.writer.staged || draft.path.exists();
                let row = if picking { Rect::from_min_size(row.min, vec2(row.width(), 104.0)) } else { row };
                let card = if picking { Rect::from_min_max(row.min + vec2(0.0, 4.0), pos2(row.right(), row.bottom() + PICKER_HEIGHT - 4.0)) } else { row.shrink2(vec2(0.0, 4.0)) };
                let lit = playing.is_some() || streaming.map_or(false, |l| l.player.is_playing());
                painter.rect_filled(card, 16.0, white(if ui.rect_contains_pointer(card) { 20 } else if lit { 16 } else { 9 }));
                let (y1, y2, y3) = (card.top() + 22.0, card.top() + 46.0, card.top() + 74.0);
                let icon = if lit { &icons::PAUSE } else { &icons::PLAY };
                if widgets::glyph(ui, ("draft-play", index), pos2(card.left() + 24.0, y1), 18.0, icon, true, exists, Color32::WHITE, if lit { tr("停止") } else { tr("试听") }).clicked() {
                    pressed.push(Pressed::Play(draft.path.clone()));
                }
                let mut meta = tf!("{length} · 种子 {seed}", length = clock(draft.secs), seed = draft.seed);
                if let Some(v) = &draft.version {
                    meta = format!("{} · {meta}", tf!("版本 {n}", n = v.number));
                } else if let Some(r) = &draft.retake {
                    meta = format!("{} · {meta}", tf!("{time} 起重写", time = fine_clock(r.at)));
                }
                let mut meta_right = card.right() - 14.0;
                // Versions: the mark that keeps one.
                if draft.version.is_some() {
                    let tip = if draft.keep { tr("已标记要留下；再点取消") } else { tr("标记要留下的版本") };
                    if widgets::glyph(ui, ("draft-keep", index), pos2(card.right() - 24.0, y1), 16.0, &icons::HEART, draft.keep, true, if draft.keep { PEACH } else { DIM }, tip).clicked() {
                        asked.push(Asked::Keep(index, !draft.keep));
                    }
                    meta_right -= 26.0;
                }
                let meta_width = widgets::text_width(&painter, &meta, theme::sans(12.0)) + (card.right() - 14.0 - meta_right);
                painter.text(pos2(meta_right, y1), Align2::RIGHT_CENTER, &meta, theme::sans(12.0), DIM);
                let name = widgets::elide(&painter, &draft.title, theme::bold(15.0), card.width() - 70.0 - meta_width);
                painter.text(pos2(card.left() + 46.0, y1), Align2::LEFT_CENTER, name, theme::bold(15.0), if exists { TEXT } else { FAINT });
                let position = match (playing, streaming) {
                    (Some(player), _) => Some((player.deck.position_secs(), player.deck.duration_secs().max(0.1), false)),
                    (None, Some(listen)) if listen.player.is_playing() || listen.player.position_secs() > 0.0 => Some((listen.player.position_secs(), listen.player.available_secs().max(0.1), true)),
                    _ => None,
                };
                match position {
                    Some((now, total, from_stream)) => {
                        let line = Rect::from_min_max(pos2(card.left() + 46.0, y2 - 2.0), pos2(card.right() - 100.0, y2 + 2.0));
                        if let Some(f) = widgets::scrub(ui, ("draft-scrub", index), line, (now / total) as f32, true) {
                            pressed.push(if from_stream { Pressed::SeekListen(f as f64 * total) } else { Pressed::Seek(f as f64 * total) });
                        }
                        painter.text(pos2(card.right() - 14.0, y2), Align2::RIGHT_CENTER, format!("{} / {}", clock(now), clock(total)), theme::sans(11.5), DIM);
                    }
                    None => {
                        let text = if !exists {
                            tr("文件已被移动或删除").to_string()
                        } else if let Some(r) = draft.retake.as_ref().filter(|r| !r.kept) {
                            tf!("从 {time} 起是重写的，和原版比一比", time = fine_clock(r.at))
                        } else if draft.model.ends_with(" + original vocal mix") {
                            tr("原唱混音").to_owned()
                        } else {
                            draft.plan.as_ref().map(plan_line).filter(|l| !l.is_empty()).unwrap_or_else(|| draft.request.caption.clone())
                        };
                        let shown = widgets::elide(&painter, &text, theme::sans(12.5), card.width() - 60.0);
                        let line = painter.text(pos2(card.left() + 46.0, y2), Align2::LEFT_CENTER, shown, theme::sans(12.5), if exists { FAINT } else { WARN });
                        if exists {
                            ui.interact(line, ui.id().with(("draft-caption", index)), Sense::hover()).on_hover_text(&draft.request.caption);
                        }
                    }
                }
                let mut x = card.left() + 46.0;
                if picking {
                    self.retake_picker(ui, Rect::from_min_max(pos2(card.left(), y3 + 18.0), card.max), index, draft, &mut asked);
                }
                if draft.retake.as_ref().map_or(false, |r| !r.kept) && self.writer.confirm_delete.as_ref() != Some(&draft.path) {
                    self.compare_row(ui, card, y3, index, draft, &mut asked);
                    continue;
                }
                if self.writer.confirm_delete.as_ref() == Some(&draft.path) {
                    painter.text(pos2(x, y3), Align2::LEFT_CENTER, tr("删除这首歌曲？文件将一并删除。"), theme::sans(12.5), WARN);
                    let mut right = card.right() - 12.0;
                    let w = widgets::pill_width(&painter, tr("取消"), false, 28.0);
                    right -= w;
                    if widgets::pill(ui, ("draft-del-no", index), pos2(right, y3), 28.0, None, tr("取消"), Pill::Frost, true).0.clicked() {
                        self.writer.confirm_delete = None;
                    }
                    let w = widgets::pill_width(&painter, tr("删除"), false, 28.0);
                    right -= w + 8.0;
                    if widgets::pill(ui, ("draft-del-yes", index), pos2(right, y3), 28.0, None, tr("删除"), Pill::Peach, true).0.clicked() {
                        pressed.push(Pressed::Delete(index));
                    }
                    continue;
                }
                let (save, w) = widgets::pill(ui, ("draft-save", index), pos2(x, y3), 28.0, Some(&icons::SHARE), tr("存为作品"), Pill::Frost, exists);
                if save.on_hover_text(tr("AI 写的歌可能和已有的作品相似；公开发布或商用前，请自行确认。")).clicked() {
                    pressed.push(Pressed::Save(index));
                }
                x += w + 8.0;
                let sing_text = tr("用于 K 歌");
                let sing_tip = tr("存进歌曲库，像导入的歌一样分出人声和伴奏，然后跟着唱。");
                let glyphs_left = card.right() - 12.0 - 4.0 * 30.0;
                let sing = if x + widgets::pill_width(&painter, sing_text, true, 28.0) <= glyphs_left - 8.0 {
                    widgets::pill(ui, ("draft-sing", index), pos2(x, y3), 28.0, Some(&icons::MIC), sing_text, Pill::Ghost, exists).0.on_hover_text(sing_tip)
                } else {
                    widgets::round(ui, ("draft-sing", index), pos2(x + 14.0, y3), 28.0, &icons::MIC, exists, &format!("{sing_text}\n{sing_tip}"))
                };
                if sing.clicked() {
                    pressed.push(Pressed::Sing(draft.path.clone()));
                }
                let mut gx = card.right() - 12.0 - 15.0;
                if widgets::glyph(ui, ("draft-del", index), pos2(gx, y3), 16.0, &icons::TRASH, false, true, DIM, tr("删除这首歌")).clicked() {
                    self.writer.confirm_delete = Some(draft.path.clone());
                }
                gx -= 30.0;
                if widgets::glyph(ui, ("draft-reveal", index), pos2(gx, y3), 16.0, &icons::FOLDER, false, exists, DIM, tr("在文件夹中显示")).clicked() {
                    pressed.push(Pressed::Reveal(draft.path.clone()));
                }
                gx -= 30.0;
                let works = Works::folder(&self.env.library);
                self.stems.key(ui, ("draft-stems", index), pos2(gx, y3), 16.0, exists, false, || crate::app::stems::Request::file(&draft.path, &draft.title, &works, draft.secs));
                gx -= 30.0;
                if widgets::glyph(ui, ("draft-reuse", index), pos2(gx, y3), 16.0, &icons::UNDO, false, !busy, DIM, tr("把这首的设置（含种子）填回左边")).clicked() {
                    pressed.push(Pressed::Reuse(index));
                }
                gx -= 30.0;
                let refusal = self.writer.retake_refusal(draft);
                let tip = refusal.map_or_else(|| tr("在波形上选择重写起点。保留起点前的音频，使用新种子重新生成后续部分。").to_string(), str::to_string);
                if widgets::glyph(ui, ("draft-retake", index), pos2(gx, y3), 16.0, &icons::CUT, picking, exists && !busy && refusal.is_none(), if picking { ICE } else { DIM }, &tip).clicked() {
                    asked.push(if picking { Asked::ClosePick } else { Asked::Pick(index) });
                }
            }
        });
        pressed.extend(asked.into_iter().map(Pressed::Take));
    }
}

/// The extra height of a draft's card while a retake point is picked.
const PICKER_HEIGHT: f32 = 124.0;

/// A multi-line text box drawn as a recessed well, `height` tall.
fn text_box(ui: &mut Ui, salt: &str, text: &mut String, hint: &str, height: f32, enabled: bool, id: Option<egui::Id>) {
    let width = ui.available_width() - 12.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    theme::well(ui.painter(), rect, 14.0);
    let mut inner = child(ui, rect.shrink2(vec2(12.0, 8.0)), salt);
    egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show(&mut inner, |ui| {
        let size = vec2(ui.available_width(), height - 16.0);
        let edit = egui::TextEdit::multiline(text)
            .font(theme::sans(14.5))
            .text_color(TEXT)
            .frame(false)
            .min_size(size)
            .desired_width(size.x)
            .hint_text(RichText::new(hint).color(FAINT))
            .interactive(enabled);
        ui.add(match id {
            Some(id) => edit.id(id),
            None => edit,
        });
    });
}

mod shown;
mod takes;
use takes::{fine_clock, lyrics_id, remove_draft_files, Asked, Batch, Pick, RetakeFrom, MOST_VERSIONS};
pub use takes::{RetakeOf, Version};

#[cfg(test)]
mod tests;
