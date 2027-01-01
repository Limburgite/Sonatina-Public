//! Stems export (分轨导出): from a song's card, split the song into vocals,
//! drums, bass and the rest (or vocals and the rest) with the separation
//! model, and save each part as a WAV file in a new folder beside the
//! song's other exports.
//!
//! It is one sheet over the window, in three steps: choose (how finely, in
//! which format, and where it will go), watch it run (real progress, a time
//! estimate from the measured pace, a stop key that leaves nothing behind),
//! then see where the files are. The model runs on the CPU, as it does when
//! a song is prepared, and a run starts only when no other separation is
//! under way (preparing a song, the 采音 page's music or vocals export): a
//! long song takes several gigabytes of memory. A library song whose parts
//! were separated already is exported from those, without the model.

use super::{clock, App, FORMATS};
use crate::icons::{self, Icon};
use crate::lang::tr;
use crate::theme::{self, alpha, white, DIM, FAINT, ICE, TEXT, WARN};
use crate::widgets::{self, Pill};
use ams_core::AudioBuffer;
use ams_infer::{Device, ModelPackage};
use ams_media::BitDepth;
use ams_project::{AssetKind, ProjectDir};
use ams_stems::export::{export, read_asset, safe_name, stored_parts, unused_folder, Exported, Parts, Split, Stage, WavFormat, TITLE_CHARS};
use eframe::egui::epaint::Shadow;
use eframe::egui::{self, pos2, vec2, Align2, Color32, Id, Key, Order, Pos2, Rect, Sense, Stroke, StrokeKind, Ui};
use serde::{Deserialize, Serialize};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Longest song that is split: the whole song and its parts are held in
/// memory at once, about 2.5 MB a second besides the model's own working
/// memory, so an hour-long recording could exhaust the computer.
const MAX_SECS: f64 = 30.0 * 60.0;

/// The formats offered, by their keys in `app::FORMATS`: the WAV choices of
/// the other exports, 24-bit at the projects' 48 kHz or 32-bit float at
/// 96 kHz. Looked up by key, so a change to that list cannot make a chip
/// write another format than it says.
const FORMAT_KEYS: [&str; 5] = ["wav", "wav441s", "wav441", "wav96", "wav192"];

/// The entry of `app::FORMATS` for `key`, when it is a WAV format: its label
/// and what it writes.
fn wav_format(key: &str) -> Option<(&'static str, WavFormat)> {
    FORMATS
        .iter()
        .find(|f| f.0 == key && f.2.format.extension() == "wav")
        .map(|f| (f.1, WavFormat { sample_rate: f.2.sample_rate.unwrap_or(48_000), depth: f.2.depth }))
}

/// The choices of the sheet, remembered in the settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StemsPrefs {
    /// `4` (vocals, drums, bass, other) or `2` (vocals, backing track).
    pub split: String,
    /// One of [`FORMAT_KEYS`].
    pub format: String,
}

impl Default for StemsPrefs {
    fn default() -> Self {
        StemsPrefs { split: "4".into(), format: "wav".into() }
    }
}

impl StemsPrefs {
    fn split(&self) -> Split {
        if self.split == "2" {
            Split::Two
        } else {
            Split::Four
        }
    }

    /// The chosen format's key and what it writes; the first choice when the
    /// settings name none of them.
    fn format(&self) -> (&'static str, WavFormat) {
        FORMAT_KEYS
            .iter()
            .find(|k| **k == self.format)
            .into_iter()
            .chain(FORMAT_KEYS.iter())
            .find_map(|k| wav_format(k).map(|(_, f)| (*k, f)))
            .unwrap_or(("wav", WavFormat { sample_rate: 48_000, depth: BitDepth::I24 }))
    }
}

/// What a card asks to split.
#[derive(Clone, Debug)]
pub(crate) enum Source {
    /// An audio file: a written song or an exported work.
    File(PathBuf),
    /// A song of the library: the original that was imported into it.
    Song(PathBuf),
}

#[derive(Clone, Debug)]
pub(crate) struct Request {
    source: Source,
    title: String,
    /// The folder the new folder of stems goes into.
    parent: PathBuf,
    secs: Option<f64>,
}

impl Request {
    pub(crate) fn file(path: &Path, title: &str, parent: &Path, secs: f64) -> Self {
        Request { source: Source::File(path.to_path_buf()), title: title.to_string(), parent: parent.to_path_buf(), secs: Some(secs) }
    }

    pub(crate) fn song(root: &Path, title: &str, parent: &Path) -> Self {
        Request { source: Source::Song(root.to_path_buf()), title: title.to_string(), parent: parent.to_path_buf(), secs: None }
    }
}

/// Where a run is.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Reading,
    Separating { done: usize, total: usize },
    Writing { done: usize, total: usize },
}

enum Event {
    Step(Step),
    Done(Box<Exported>, bool),
    Failed(String),
    Cancelled,
}

struct Setup {
    request: Request,
    /// The parts of a library song that are separated already, by split.
    stored_two: bool,
    stored_four: bool,
    /// Why this song cannot be split at all.
    problem: Option<String>,
}

struct Running {
    request: Request,
    rx: Receiver<Event>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    step: Step,
    separating_since: Option<Instant>,
    /// Self-check: a picture of a run, with nothing running.
    still: bool,
}

struct Finished {
    request: Request,
    exported: Exported,
    /// Made from parts stored in the project; the model did not run.
    reused: bool,
    took: f64,
}

enum State {
    Idle,
    Setup(Setup),
    Running(Running),
    Done(Finished),
}

pub(crate) struct Stems {
    state: State,
    /// Asked for by a card this frame; opened once drawing is over.
    pending: Option<Request>,
    model: Option<ModelPackage>,
    /// The self-check state was set up.
    checked: bool,
}

impl Stems {
    pub(crate) fn new(env: &crate::env::Env) -> Self {
        let model = if env.runtime.is_ok() { env.model.as_ref().ok().cloned() } else { None };
        Stems { state: State::Idle, pending: None, model, checked: false }
    }

    /// A separation is running.
    pub(crate) fn busy(&self) -> bool {
        matches!(&self.state, State::Running(r) if !r.still)
    }

    /// The key on a song's card that opens the sheet. `present`: the song's
    /// audio is there; `stored`: its vocals are separated already (a
    /// prepared library song), so a two-way split needs no model.
    pub(crate) fn key(&mut self, ui: &Ui, id: impl Hash, centre: Pos2, size: f32, present: bool, stored: bool, request: impl FnOnce() -> Request) {
        let can = present && (self.model.is_some() || stored);
        let tip = if !present {
            tr("文件已被移动或删除")
        } else if !can {
            tr("没有安装人声分离模型，不能分轨导出。")
        } else {
            tr("分轨导出：分成人声、鼓、贝斯和其他，各存一个 WAV 文件")
        };
        let free = matches!(self.state, State::Idle);
        if widgets::glyph(ui, id, centre, size, &icons::STEMS, false, can && free, DIM, tip).clicked() {
            self.pending = Some(request());
        }
    }

    /// Stop a run and wait a moment for it to tidy up (the program is
    /// closing). A run cut off later leaves at most a working folder, which
    /// the next export into the same place removes.
    pub(crate) fn shutdown(&mut self) {
        if let State::Running(run) = &self.state {
            run.cancel.store(true, Relaxed);
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                match run.rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(Event::Step(_)) => continue,
                    Ok(_) | Err(RecvTimeoutError::Disconnected) | Err(RecvTimeoutError::Timeout) => break,
                }
            }
        }
        self.state = State::Idle;
    }
}

/// What the parts are called in file names; the title comes first so the
/// files say which song they belong to wherever they are dropped.
fn file_name(part: &str, title: &str) -> String {
    match part {
        "vocals" => tf!("{title} - 人声", title = title),
        "drums" => tf!("{title} - 鼓", title = title),
        "bass" => tf!("{title} - 贝斯", title = title),
        "accompaniment" => tf!("{title} - 伴奏", title = title),
        _ => tf!("{title} - 其他", title = title),
    }
}

fn folder_name(title: &str) -> String {
    safe_name(&tf!("{title} - 分轨", title = title), TITLE_CHARS + 20, "Stems")
}

fn safe_title(title: &str) -> String {
    safe_name(title, TITLE_CHARS, tr("未命名"))
}

fn too_long(secs: f64) -> String {
    tf!("这首歌长 {length}，分轨导出最长 {limit}：整首歌和分出的音轨要一起放进内存。", length = clock(secs), limit = clock(MAX_SECS))
}

/// The song (decoded) and, for a library song, the parts already stored.
fn read_source(source: &Source, split: Split) -> ams_core::Result<(AudioBuffer, Option<Vec<(String, AudioBuffer)>>)> {
    match source {
        Source::File(path) => Ok((ams_media::decode_all(path)?, None)),
        Source::Song(root) => {
            let (dir, _) = ProjectDir::open(root)?;
            let song = dir
                .project
                .assets
                .iter()
                .find(|a| a.kind == AssetKind::Imported)
                .cloned()
                .ok_or_else(|| ams_core::Error::Invalid(tr("找不到这首歌的音频文件。").into()))?;
            let stored = match stored_parts(&dir, &song.id, split) {
                Some(assets) => Some(
                    assets
                        .iter()
                        .map(|a| Ok((a.derived.as_ref().map(|d| d.output.clone()).unwrap_or_default(), read_asset(&dir, a)?)))
                        .collect::<ams_core::Result<Vec<_>>>()?,
                ),
                None => None,
            };
            Ok((read_asset(&dir, &song)?, stored))
        }
    }
}

/// Start a run in the background.
fn start(request: Request, split: Split, format: WavFormat, model: Option<ModelPackage>, ctx: egui::Context) -> Running {
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let title = safe_title(&request.title);
    let folder = folder_name(&title);
    let names: Vec<(String, String)> = split.parts().iter().map(|p| (p.to_string(), file_name(p, &title))).collect();
    let job = request.clone();
    // Counted from now to the end, so no other separation starts meanwhile.
    let separating = ams_stems::Separating::begin();
    std::thread::spawn(move || {
        let _separating = separating;
        let send = |event: Event| {
            let _ = tx.send(event);
            ctx.request_repaint();
        };
        let Some(_slot) = crate::model_queue::ticket().acquire(Some(&stop)) else {
            send(Event::Cancelled);
            return;
        };
        send(Event::Step(Step::Reading));
        let result = (|| -> ams_core::Result<(Exported, bool)> {
            let (song, stored) = read_source(&job.source, split)?;
            if song.duration_secs() > MAX_SECS {
                return Err(ams_core::Error::Invalid(too_long(song.duration_secs())));
            }
            if stop.load(Relaxed) {
                return Err(ams_core::Error::Invalid("cancelled".into()));
            }
            let reused = stored.is_some();
            let parts = match stored {
                Some(parts) => Parts::Stored(parts),
                None => match model.as_ref() {
                    Some(package) => Parts::Model { package, device: Device::Cpu, threads: 0 },
                    None => return Err(ams_core::Error::Invalid(tr("没有安装人声分离模型，不能分轨导出。").into())),
                },
            };
            let name_of = |part: &str| names.iter().find(|(p, _)| p == part).map(|(_, n)| n.clone()).unwrap_or_else(|| part.to_string());
            let exported = export(&song, parts, split, format, &job.parent, &folder, name_of, |stage| {
                send(Event::Step(match stage {
                    Stage::Separating { done, total } => Step::Separating { done, total },
                    Stage::Writing { done, total } => Step::Writing { done, total },
                }));
                !stop.load(Relaxed)
            })?;
            Ok((exported, reused))
        })();
        send(match result {
            Ok((exported, reused)) => Event::Done(Box::new(exported), reused),
            Err(_) if stop.load(Relaxed) => Event::Cancelled,
            Err(e) => Event::Failed(crate::jobs::plain(&e)),
        });
    });
    Running { request, rx, cancel, started: Instant::now(), step: Step::Reading, separating_since: None, still: false }
}

/// What the sheet asked for this frame.
enum Press {
    None,
    Close,
    Start,
    Stop,
    Reveal(PathBuf),
    Copy(PathBuf),
}

const WIDTH: f32 = 520.0;
const PAD: f32 = 26.0;
const KEY: f32 = 36.0;

impl App {
    /// Open the sheet for a song (asked for from a card).
    fn open_stems(&mut self, request: Request) {
        let mut setup = Setup { request, stored_two: false, stored_four: false, problem: None };
        match &setup.request.source {
            Source::File(path) => {
                if !path.is_file() {
                    setup.problem = Some(tr("找不到这首歌的音频文件。").into());
                }
            }
            Source::Song(root) => match ProjectDir::open(root) {
                Ok((dir, _)) => match dir.project.assets.iter().find(|a| a.kind == AssetKind::Imported) {
                    Some(song) if dir.asset_path(song).exists() => {
                        setup.stored_two = stored_parts(&dir, &song.id, Split::Two).is_some();
                        setup.stored_four = stored_parts(&dir, &song.id, Split::Four).is_some();
                        setup.request.secs = song.media.declared_frames.map(|f| f as f64 / song.media.sample_rate.max(1) as f64);
                    }
                    _ => setup.problem = Some(tr("找不到这首歌的音频文件。").into()),
                },
                Err(e) => setup.problem = Some(e.to_string()),
            },
        }
        if setup.problem.is_none() && setup.request.secs.map_or(false, |s| s > MAX_SECS) {
            setup.problem = Some(too_long(setup.request.secs.unwrap_or_default()));
        }
        self.stems.state = State::Setup(setup);
    }

    /// Self-checks (`--screen stems`, `stems-run`, `stems-done`): the sheet
    /// for the first song of the library.
    fn stems_selfcheck(&mut self, ctx: &egui::Context) {
        if self.stems.checked {
            return;
        }
        self.stems.checked = true;
        let screen = self.launch.screen.clone().unwrap_or_default();
        if !screen.starts_with("stems") {
            return;
        }
        let Some(item) = self.library.first() else {
            self.notes.push("stems: the library has no song".into());
            return;
        };
        let request = Request::song(&item.root, &item.name, &crate::works::Works::folder(&self.env.library));
        self.open_stems(request.clone());
        match screen.as_str() {
            "stems-run" => {
                // Nothing will ever arrive: the picture of a run in progress,
                // of the song as the sheet found it (with its length).
                let request = match &self.stems.state {
                    State::Setup(setup) => setup.request.clone(),
                    _ => request,
                };
                let (_, rx) = channel::<Event>();
                let now = Instant::now();
                self.stems.state = State::Running(Running {
                    request,
                    rx,
                    cancel: Arc::new(AtomicBool::new(false)),
                    started: now - Duration::from_secs(14),
                    step: Step::Separating { done: 3, total: 5 },
                    separating_since: Some(now - Duration::from_secs(9)),
                    still: true,
                });
            }
            "stems-done" => self.start_stems(ctx),
            _ => {}
        }
    }

    fn start_stems(&mut self, ctx: &egui::Context) {
        let State::Setup(setup) = &self.stems.state else { return };
        if self.song.as_ref().map_or(false, |s| s.is_recording()) {
            self.error(tr("录音时不能分轨导出。"));
            return;
        }
        if self.job.is_some() {
            self.error(tr("正在准备另一首歌，等它完成或取消后再分轨导出。"));
            return;
        }
        if ams_stems::separating() {
            self.error(tr("另一个分离正在进行，等它完成后再分轨导出。"));
            return;
        }
        let prefs = &self.settings.stems;
        let run = start(setup.request.clone(), prefs.split(), prefs.format().1, self.stems.model.clone(), ctx.clone());
        self.stems.state = State::Running(run);
    }

    /// Take in what the run has said.
    fn pump_stems(&mut self, ctx: &egui::Context) {
        let State::Running(run) = &mut self.stems.state else { return };
        if run.still {
            return;
        }
        let mut end = None;
        loop {
            match run.rx.try_recv() {
                Ok(Event::Step(step)) => {
                    if matches!(step, Step::Separating { .. }) && run.separating_since.is_none() {
                        run.separating_since = Some(Instant::now());
                    }
                    run.step = step;
                }
                Ok(event) => {
                    end = Some(event);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    end = Some(Event::Failed(tr("分轨导出意外中断了。").into()));
                    break;
                }
            }
        }
        let Some(end) = end else {
            // The elapsed time and the estimate move every second.
            ctx.request_repaint_after(Duration::from_millis(250));
            return;
        };
        let State::Running(run) = std::mem::replace(&mut self.stems.state, State::Idle) else { return };
        match end {
            Event::Done(exported, reused) => {
                let took = run.started.elapsed().as_secs_f64();
                if self.launch.screenshot.is_some() {
                    self.notes.push(format!("stems: {} in {:.1} s (reused stored parts: {reused}); model {:?}; unassigned by the model {:?} dB", exported.folder.display(), took, exported.report, exported.unassigned_db.map(|d| (d * 10.0).round() / 10.0)));
                    for file in &exported.files {
                        self.notes.push(format!("stems: {} peak {:?} dBFS float {}", file.path.display(), file.peak_dbfs.map(|p| (p * 10.0).round() / 10.0), file.float));
                    }
                }
                self.stems.state = State::Done(Finished { request: run.request, exported: *exported, reused, took });
            }
            Event::Cancelled => self.info(tr("已停止分轨导出，没有留下文件。")),
            Event::Failed(e) => self.error(tf!("分轨导出失败：{e}", e = e)),
            Event::Step(_) => {}
        }
    }

    pub(super) fn stems_window(&mut self, ctx: &egui::Context) {
        if let Some(request) = self.stems.pending.take() {
            self.open_stems(request);
        }
        self.stems_selfcheck(ctx);
        self.pump_stems(ctx);
        let open = !matches!(self.stems.state, State::Idle);
        let appear = ctx.animate_bool_with_time(Id::new("stems-appear"), open, 0.18);
        if !open {
            return;
        }
        let press = self.stems_sheet(ctx, appear);
        match press {
            Press::None => {}
            Press::Close => self.stems.state = State::Idle,
            Press::Start => self.start_stems(ctx),
            Press::Stop => {
                if let State::Running(run) = &self.stems.state {
                    run.cancel.store(true, Relaxed);
                }
            }
            Press::Reveal(folder) => crate::works::reveal(&folder),
            Press::Copy(folder) => {
                ctx.copy_text(folder.display().to_string());
                self.info(tr("已复制文件夹路径。"));
            }
        }
    }

    fn stems_sheet(&mut self, ctx: &egui::Context, appear: f32) -> Press {
        let screen = ctx.screen_rect();
        let ease = 1.0 - (1.0 - appear).powi(3);
        let measure = ctx.layer_painter(egui::LayerId::background());
        let inner = WIDTH - PAD * 2.0;
        let mut press = Press::None;
        let prefs_before = self.settings.stems.clone();

        // Lay out first (the height depends on the texts), then draw.
        let sheet = Sheet::new(&measure, inner);
        let body = match &self.stems.state {
            State::Idle => return Press::None,
            State::Setup(setup) => sheet.setup(setup, &self.settings.stems, self.stems.model.is_some()),
            State::Running(run) => sheet.running(run),
            State::Done(done) => sheet.done(done),
        };
        let height = PAD + 46.0 + 18.0 + body.height + 24.0 + KEY + 22.0;
        let rect = Rect::from_center_size(screen.center() + vec2(0.0, 12.0 * (1.0 - ease)), vec2(WIDTH, height.min(screen.height() - 24.0)));
        egui::Area::new(Id::new("stems-sheet")).order(Order::Foreground).fixed_pos(screen.min).constrain(false).show(ctx, |ui| {
            ui.set_opacity(ease);
            ui.allocate_rect(screen, Sense::hover());
            let veil = ui.interact(screen, ui.id().with("veil"), Sense::click());
            let painter = ui.painter().clone();
            painter.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(4, 9, 24, 150));
            crate::chrome::title_area(ui, Rect::from_min_size(screen.min, vec2(screen.width(), crate::chrome::TITLE_HEIGHT)));
            ui.interact(rect, ui.id().with("card"), Sense::click());
            painter.add(Shadow { offset: [0, 26], blur: 70, spread: 0, color: Color32::from_black_alpha(160) }.as_shape(rect, 16.0));
            theme::slab(&painter, rect, 16.0, Color32::from_rgb(31, 47, 92), Color32::from_rgb(17, 27, 58));
            painter.rect_stroke(rect, 16.0, Stroke::new(1.0_f32, white(28)), StrokeKind::Inside);
            painter.with_clip_rect(Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 3.0))).rect_filled(rect, 16.0, ICE);
            painter.with_clip_rect(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 3.0), rect.max)).rect_filled(rect, 16.0, Color32::from_black_alpha(90));

            // Badge, title and the song.
            let top = rect.top() + PAD;
            let badge = pos2(rect.left() + PAD + 23.0, top + 23.0);
            painter.circle_filled(badge, 23.0, alpha(ICE, 0.14));
            painter.circle_stroke(badge, 22.5, Stroke::new(1.0_f32, alpha(ICE, 0.4)));
            let done = matches!(self.stems.state, State::Done(_));
            let icon: &Icon = if done { &icons::CHECK } else { &icons::STEMS };
            icon.stroke(&painter, badge, 22.0, ICE, 1.7);
            let text_left = rect.left() + PAD + 62.0;
            let room = rect.right() - PAD - text_left;
            painter.text(pos2(text_left, top + 2.0), Align2::LEFT_TOP, body.title, theme::bold(18.0), TEXT);
            let request = match &self.stems.state {
                State::Setup(s) => &s.request,
                State::Running(r) => &r.request,
                State::Done(d) => &d.request,
                State::Idle => return,
            };
            let length = request.secs.map(|s| format!(" · {}", clock(s))).unwrap_or_default();
            let length_width = widgets::text_width(&painter, &length, theme::sans(13.5));
            // The song's title is a name from outside: cut short only as a
            // last resort, with the whole of it on hover.
            let name = widgets::elide(&painter, &request.title, theme::sans(13.5), room - length_width);
            let shown = painter.text(pos2(text_left, top + 30.0), Align2::LEFT_TOP, &name, theme::sans(13.5), DIM);
            painter.text(pos2(shown.right(), top + 30.0), Align2::LEFT_TOP, &length, theme::sans(13.5), FAINT);
            if name != request.title {
                ui.interact(shown, ui.id().with("song-name"), Sense::hover()).on_hover_text(&request.title);
            }

            let mut y = top + 46.0 + 18.0;
            let left = rect.left() + PAD;
            let keys = rect.bottom() - 22.0 - KEY / 2.0;
            let escape = ui.input(|i| i.key_pressed(Key::Escape));
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            match &mut self.stems.state {
                State::Setup(_) => {
                    let prefs = &mut self.settings.stems;
                    for block in &body.blocks {
                        y = block.draw(ui, &painter, left, y, inner, prefs);
                    }
                    let can_start = body.can_start;
                    let mut right = rect.right() - PAD;
                    let (start, width) = key_pill(ui, "stems-start", pos2(right, keys), tr("开始分轨"), "Enter", true, can_start);
                    if (start.clicked() || enter) && can_start {
                        press = Press::Start;
                    }
                    right -= width + 10.0;
                    if key_pill(ui, "stems-cancel", pos2(right, keys), tr("取消"), "Esc", false, true).0.clicked() || escape || veil.clicked() {
                        press = Press::Close;
                    }
                }
                State::Running(run) => {
                    for block in &body.blocks {
                        y = block.draw(ui, &painter, left, y, inner, &mut self.settings.stems);
                    }
                    // The bar: segments finished, files written, or (while
                    // reading) a moving mark rather than a made-up share.
                    let bar = Rect::from_min_size(pos2(left, body.bar_y.map_or(y, |b| rect.top() + PAD + 46.0 + 18.0 + b)), vec2(inner, 6.0));
                    painter.rect_filled(bar, 3.0, white(24));
                    match run.step {
                        Step::Separating { done, total } | Step::Writing { done, total } if total > 0 => {
                            let share = done as f32 / total as f32;
                            painter.rect_filled(Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * share, bar.bottom())), 3.0, ICE);
                        }
                        _ => {
                            let t = (ui.ctx().input(|i| i.time) * 0.6).fract() as f32;
                            let x = bar.left() + (bar.width() - 70.0) * t;
                            painter.rect_filled(Rect::from_min_max(pos2(x, bar.top()), pos2(x + 70.0, bar.bottom())), 3.0, alpha(ICE, 0.7));
                            crate::frame::animate(ui.ctx());
                        }
                    }
                    let stopping = run.cancel.load(Relaxed);
                    let text = if stopping { tr("正在停止…") } else { tr("停止") };
                    let width = widgets::pill_width(&painter, text, false, KEY);
                    if widgets::pill(ui, "stems-stop", pos2(rect.right() - PAD - width, keys), KEY, None, text, Pill::Frost, !stopping).0.clicked() {
                        press = Press::Stop;
                    }
                }
                State::Done(done) => {
                    for block in &body.blocks {
                        y = block.draw(ui, &painter, left, y, inner, &mut self.settings.stems);
                    }
                    let folder = done.exported.folder.clone();
                    let mut right = rect.right() - PAD;
                    let (ok, width) = key_pill(ui, "stems-ok", pos2(right, keys), tr("好"), "Enter", true, true);
                    if ok.clicked() || enter || escape || veil.clicked() {
                        press = Press::Close;
                    }
                    right -= width + 10.0;
                    let text = tr("复制路径");
                    let w = widgets::pill_width(&painter, text, false, KEY);
                    right -= w;
                    if widgets::pill(ui, "stems-copy", pos2(right, keys), KEY, None, text, Pill::Frost, true).0.clicked() {
                        press = Press::Copy(folder.clone());
                    }
                    let text = tr("在文件夹中显示");
                    let w = widgets::pill_width(&painter, text, true, KEY);
                    right -= w + 10.0;
                    if widgets::pill(ui, "stems-reveal", pos2(right, keys), KEY, Some(&icons::FOLDER), text, Pill::Frost, true).0.clicked() {
                        press = Press::Reveal(folder);
                    }
                }
                State::Idle => {}
            }
            crate::chrome::window_buttons(ui, screen);
        });
        if self.settings.stems != prefs_before {
            self.settings.save(&self.env.library);
        }
        press
    }
}

/// One piece of the sheet's body, laid out before it is drawn.
enum Block {
    /// A small heading above a choice.
    Label(String),
    /// How finely to split, or the format: chips, and the setting each one
    /// stands for.
    Choice { id: &'static str, labels: Vec<String>, keys: Vec<&'static str>, selected: usize, height: f32 },
    /// A paragraph, already wrapped.
    Text(Arc<egui::Galley>, Color32),
    /// A written file: name (cut on the left only if it must) and its peak.
    File { name: String, peak: String, loud: bool },
    Gap(f32),
}

impl Block {
    fn height(&self) -> f32 {
        match self {
            Block::Label(_) => 20.0,
            Block::Choice { height, .. } => *height,
            Block::Text(galley, _) => galley.size().y,
            Block::File { .. } => 24.0,
            Block::Gap(h) => *h,
        }
    }

    /// Draw at `y`; returns where the next block starts.
    fn draw(&self, ui: &Ui, painter: &egui::Painter, left: f32, y: f32, width: f32, prefs: &mut StemsPrefs) -> f32 {
        match self {
            Block::Label(text) => {
                painter.text(pos2(left, y + 2.0), Align2::LEFT_TOP, text, theme::sans(12.5), DIM);
            }
            Block::Choice { id, labels, keys, selected, .. } => {
                let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                let (clicked, _) = widgets::chips(ui, *id, pos2(left, y), width, &refs, *selected);
                if let Some(key) = clicked.and_then(|i| keys.get(i)) {
                    match *id {
                        "stems-split" => prefs.split = key.to_string(),
                        _ => prefs.format = key.to_string(),
                    }
                }
            }
            Block::Text(galley, colour) => {
                painter.galley(pos2(left, y), galley.clone(), *colour);
            }
            Block::File { name, peak, loud } => {
                let peak_width = widgets::text_width(painter, peak, theme::sans(12.5));
                painter.text(pos2(left + width, y + 11.0), Align2::RIGHT_CENTER, peak, theme::sans(12.5), if *loud { WARN } else { DIM });
                icons::STEMS.stroke(painter, pos2(left + 8.0, y + 11.0), 14.0, alpha(ICE, 0.8), 1.3);
                let room = width - peak_width - 40.0;
                let shown = widgets::elide(painter, name, theme::sans(13.0), room);
                let rect = painter.text(pos2(left + 24.0, y + 11.0), Align2::LEFT_CENTER, &shown, theme::sans(13.0), TEXT);
                if shown != *name {
                    ui.interact(rect, ui.id().with(("stems-file", name)), Sense::hover()).on_hover_text(name);
                }
            }
            Block::Gap(_) => {}
        }
        y + self.height()
    }
}

struct Body {
    title: &'static str,
    blocks: Vec<Block>,
    height: f32,
    can_start: bool,
    /// Where the progress bar goes, from the top of the body.
    bar_y: Option<f32>,
}

/// Lays out the sheet's body for each step.
struct Sheet<'a> {
    painter: &'a egui::Painter,
    width: f32,
}

impl<'a> Sheet<'a> {
    fn new(painter: &'a egui::Painter, width: f32) -> Self {
        Sheet { painter, width }
    }

    fn text(&self, text: &str, size: f32, colour: Color32) -> Block {
        Block::Text(widgets::wrap(self.painter, text, theme::sans(size), colour, self.width), colour)
    }

    fn finish(title: &'static str, blocks: Vec<Block>, can_start: bool, bar_y: Option<f32>) -> Body {
        let height = blocks.iter().map(Block::height).sum();
        Body { title, blocks, height, can_start, bar_y }
    }

    /// Chips for `choices` (setting, label); `current` is the setting now.
    fn choice(&self, id: &'static str, choices: Vec<(&'static str, String)>, current: &str) -> Block {
        let selected = choices.iter().position(|(key, _)| *key == current).unwrap_or(0);
        let (keys, labels): (Vec<&'static str>, Vec<String>) = choices.into_iter().unzip();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let height = widgets::chips_height(self.painter, self.width, &refs);
        Block::Choice { id, labels, keys, selected, height }
    }

    fn setup(&self, setup: &Setup, prefs: &StemsPrefs, model: bool) -> Body {
        let split = prefs.split();
        let (format_key, format) = prefs.format();
        let mut blocks = vec![
            Block::Label(tr("分成").into()),
            self.choice("stems-split", vec![("4", tr("四轨：人声、鼓、贝斯、其他").into()), ("2", tr("两轨：人声、伴奏").into())], if split == Split::Two { "2" } else { "4" }),
            Block::Gap(14.0),
            Block::Label(tr("格式").into()),
            self.choice("stems-format", FORMAT_KEYS.iter().filter_map(|k| wav_format(k).map(|(label, _)| (*k, label.to_string()))).collect(), format_key),
            Block::Gap(14.0),
            Block::Label(tr("存到").into()),
        ];
        let folder = unused_folder(&setup.request.parent, &folder_name(&safe_title(&setup.request.title)));
        blocks.push(self.text(&folder.display().to_string(), 13.0, TEXT));
        blocks.push(Block::Gap(14.0));

        let stored = if split == Split::Two { setup.stored_two } else { setup.stored_four };
        let mut can_start = true;
        let mut notes: Vec<(String, Color32)> = Vec::new();
        if let Some(problem) = &setup.problem {
            notes.push((problem.clone(), WARN));
            can_start = false;
        } else if stored {
            notes.push((
                if split == Split::Two { tr("这首歌的人声在准备时已经分离好，直接导出，不用再运行分离模型。") } else { tr("这首歌的四轨已经分离过，直接导出，不用再运行分离模型。") }.into(),
                ICE,
            ));
        } else if !model {
            notes.push((tr("没有安装人声分离模型，不能分轨导出。").into(), WARN));
            if setup.stored_two {
                notes.push((tr("人声与伴奏已分离，可直接导出两轨。").into(), DIM));
            }
            can_start = false;
        } else {
            notes.push((tr("要用分离模型处理整首歌，开始后显示预计用时；可以中途停止，不留文件。").into(), DIM));
            if split == Split::Four && setup.stored_two {
                notes.push((tr("人声与伴奏已分离，可直接导出两轨。").into(), ICE));
            }
        }
        if can_start {
            notes.push((if split == Split::Two { tr("「伴奏」是人声以外的全部声音，两条合在一起就是原曲。") } else { tr("「其他」是人声、鼓、贝斯以外的全部声音，四条合在一起就是原曲。") }.into(), DIM));
            if format.sample_rate >= 96_000 {
                notes.push((tf!("从 {from} kHz 重采样至 {to} kHz，不增加源音频细节。",from="44.1",to=format.sample_rate/1000), DIM));
            }
        }
        for (i, (text, colour)) in notes.iter().enumerate() {
            if i > 0 {
                blocks.push(Block::Gap(8.0));
            }
            blocks.push(self.text(text, 12.5, *colour));
        }
        Self::finish(tr("分轨导出"), blocks, can_start, None)
    }

    fn running(&self, run: &Running) -> Body {
        let stage = match run.step {
            Step::Reading => tr("正在读取歌曲…").to_string(),
            Step::Separating { done, total } => tf!("正在分离 · 第 {done} / {total} 段", done = done, total = total),
            Step::Writing { done, total } => tf!("正在写入文件 · {done} / {total}", done = done.min(total), total = total),
        };
        let mut detail = tf!("已用时 {n} 秒", n = run.started.elapsed().as_secs());
        // Estimate from the measured pace of the segments so far.
        if let (Step::Separating { done, total }, Some(since)) = (run.step, run.separating_since) {
            if done >= 2 && done < total {
                let per_segment = since.elapsed().as_secs_f64() / (done - 1) as f64;
                detail = tf!("{detail} · 预计还需约 {n} 秒", detail = detail, n = format!("{:.0}", per_segment * (total - done) as f64));
            }
        }
        let blocks = vec![
            self.text(&stage, 14.0, TEXT),
            Block::Gap(14.0 + 6.0 + 12.0),
            self.text(&detail, 12.5, DIM),
            Block::Gap(14.0),
            self.text(tr("停止后不会留下任何文件。"), 12.0, FAINT),
        ];
        let bar_y = blocks[0].height() + 14.0;
        Self::finish(tr("正在分轨导出"), blocks, false, Some(bar_y))
    }

    fn done(&self, done: &Finished) -> Body {
        let exported = &done.exported;
        let mut blocks = vec![
            self.text(&tf!("已把 {count} 条音轨存到：", count = exported.files.len()), 13.0, DIM),
            Block::Gap(4.0),
            self.text(&exported.folder.display().to_string(), 13.0, TEXT),
            Block::Gap(10.0),
        ];
        for file in &exported.files {
            let name = file.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let peak = match file.peak_dbfs {
                Some(db) => format!("{db:+.1} dBFS"),
                None => tr("静音").to_string(),
            };
            blocks.push(Block::File { name, peak, loud: file.float && exported.format.depth != BitDepth::F32 });
        }
        blocks.push(Block::Gap(10.0));
        let format = FORMAT_KEYS.iter().filter_map(|k| wav_format(k)).find(|(_, f)| *f == exported.format).map_or("WAV", |(label, _)| label);
        let how = if done.reused {
            tr("用的是准备这首歌时分离好的音轨，没有再运行分离模型。").to_string()
        } else {
            tf!("用时 {n} 秒。", n = format!("{:.0}", done.took))
        };
        blocks.push(self.text(&format!("{format} · {how}"), 12.5, DIM));
        let over = exported.files.iter().filter(|f| f.float).count();
        if over > 0 && exported.format.depth != BitDepth::F32 {
            blocks.push(Block::Gap(6.0));
            blocks.push(self.text(&tf!("{count} 条音轨峰值超过满幅，已采用 32 位浮点格式以避免削波。", count = over), 12.5, WARN));
        }
        Self::finish(tr("分轨导出完成"), blocks, false, None)
    }
}

/// A key with the keyboard key that does the same written on it, as the
/// other questions draw them. `right` is the middle of its right edge.
fn key_pill(ui: &Ui, id: &str, right: Pos2, text: &str, key: &str, solid: bool, enabled: bool) -> (egui::Response, f32) {
    let painter = ui.painter().clone();
    let (font, small) = (theme::sans(14.0), theme::sans(11.0));
    let key_width = widgets::text_width(&painter, key, small.clone()) + 12.0;
    let width = 16.0 + widgets::text_width(&painter, text, font.clone()) + 9.0 + key_width + 10.0;
    let rect = Rect::from_min_max(pos2(right.x - width, right.y - KEY / 2.0), pos2(right.x, right.y + KEY / 2.0));
    let response = widgets::click(ui, rect, id, enabled);
    let hot = ui.ctx().animate_bool_with_time(response.id.with("hot"), response.hovered() && enabled, 0.12);
    let rect = if response.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
    let fade = if enabled { 1.0 } else { 0.4 };
    let ink = Color32::from_rgb(10, 24, 48);
    let (fill, text_colour, chip) = if solid {
        (white(theme::lerp(232.0, 255.0, hot) as u8), ink, Color32::from_black_alpha(36))
    } else {
        (white(theme::lerp(20.0, 40.0, hot) as u8), TEXT, Color32::from_black_alpha(80))
    };
    painter.rect_filled(rect, KEY / 2.0, alpha(fill, fade));
    if !solid {
        painter.rect_stroke(rect, KEY / 2.0, Stroke::new(1.0_f32, white(theme::lerp(28.0, 50.0, hot) as u8)), StrokeKind::Inside);
    }
    painter.text(pos2(rect.left() + 16.0, right.y), Align2::LEFT_CENTER, text, font, alpha(text_colour, fade));
    let cap = Rect::from_min_max(pos2(rect.right() - 10.0 - key_width, right.y - 9.0), pos2(rect.right() - 10.0, right.y + 9.0));
    painter.rect_filled(cap, 5.0, chip);
    painter.text(cap.center(), Align2::CENTER_CENTER, key, small, alpha(text_colour, 0.7 * fade));
    (response, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_format_chips_write_what_they_say() {
        // The WAV formats of the other exports, found by key wherever
        // they sit in that list.
        assert_eq!(wav_format("wav"), Some(("WAV · 24-bit / 48 kHz", WavFormat { sample_rate: 48_000, depth: BitDepth::I24 })));
        assert_eq!(wav_format("wav96"), Some(("WAV · 32-bit float / 96 kHz", WavFormat { sample_rate: 96_000, depth: BitDepth::F32 })));
        assert_eq!(wav_format("flac"), None, "only WAV is offered");
        let chosen = |format: &str| StemsPrefs { split: "4".into(), format: format.into() }.format();
        assert_eq!(chosen("wav96").0, "wav96");
        assert_eq!(chosen("wav").0, "wav");
        for (code,rate,depth) in [("wav441s",44100,BitDepth::I16),("wav441",44100,BitDepth::I24),("wav192",192000,BitDepth::I24)] {
            assert_eq!(chosen(code).0, code);
            assert_eq!(wav_format(code).unwrap().1,WavFormat{sample_rate:rate,depth});
        }
        // Settings from elsewhere or older versions fall back to the first.
        assert_eq!(chosen("flac").0, "wav");
        assert_eq!(chosen("").0, "wav");
    }
}
