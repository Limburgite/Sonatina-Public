//! The window: state, the frame around every screen, and the screens that
//! are not about singing (library, clip, song writing, settings).

use crate::lang::{self, tr, Lang};
use crate::clip_view::{ClipAction, ClipView};
use crate::env::{project_root_for, scan_library, Env, LibraryItem, Settings};
use crate::icons;
use crate::jobs::{start_prepare, Job, JobEvent};
use crate::lyrics_edit::LyricsEditor;
use crate::song::{Song, KEY_RANGE};
use crate::stats::{self, Stats};
use crate::theme::{self, alpha, white, Backdrop, DIM, FAINT, ICE, PEACH, TEXT, WARN};
use crate::update::{self, Updater};
use crate::widgets::{self, Pill};
use crate::works::{self, Player, Work, Works};
use crate::write::Writer;
use ams_media::BitDepth;
use ams_sing::session::{ExportFormat, ExportSpec};
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Layout, Rect, RichText, Stroke, StrokeKind, Ui, UiBuilder};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

mod closing;
mod console;
mod dialog;
pub(crate) mod monitor;
mod range_view;
mod share;
pub(crate) mod stems;
mod repair;
pub(crate) use dialog::Ask;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Sing,
    Tune,
    Write,
    Clip,
    Library,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Favourites,
    Recorded,
    /// Songs that suit the singer's range, the best first.
    Suits,
    /// Not songs: the finished files the app has written.
    Works,
}

/// Something the user asked for while a screen was being drawn; carried
/// out afterwards, when nothing is borrowed.
pub enum Act {
    TogglePlay,
    Record,
    PrevLine,
    NextLine,
    Restart,
    Seek(f64),
    Key(i32),
    Mic,
    /// Ear monitoring on or off.
    Monitor,
    ToggleGuide,
    /// Show (true) or hide the pronunciation line under the lyrics.
    Reading(bool),
    Lyrics,
    ImportTake,
    Tune(&'static str),
    Preview,
    /// A professional setting of the finished song changed: build it again
    /// and remember the settings.
    Studio,
    /// Open (true) or close the professional console of the tuning page.
    Pro(bool),
    /// Open (true) or close the note editor of the console.
    Notes(bool),
    /// Listen to the finished song from here, or stop listening.
    PreviewAt(f64),
    Go(Tab),
    Stage(bool),
    PickSong,
    PickPair,
    PickClip,
    Open(PathBuf),
    Settings,
    /// Import this file as a song and get it ready to sing.
    Sing(PathBuf),
    /// Open the range test.
    Range,
    /// Open nearby sharing, with this song (or the open one) ready to send.
    Share(Option<PathBuf>),
    /// Loop, practice singing, singing a line again, practice tempo.
    Practice(crate::sing::Do),
}

/// Start-up instructions from the command line (used for automated checks
/// and for opening a song directly).
#[derive(Default)]
pub struct Launch {
    pub open: Option<PathBuf>,
    /// A song file to import on start.
    pub import: Option<PathBuf>,
    pub take: Option<PathBuf>,
    pub lyrics: Option<PathBuf>,
    /// Self-check: load this file into the lyrics editor.
    pub edit_lyrics: Option<PathBuf>,
    /// Self-check: give the lines in the lyrics editor times from the melody.
    pub auto_place: bool,
    /// Self-check: show the pronunciation line under the lyrics (not
    /// remembered with the song).
    pub reading: bool,
    /// Screen to show: stage, tune (or result), library, write, clip,
    /// settings, lyrics (the editor), lyrics-tap (the editor, tapping).
    pub screen: Option<String>,
    /// Self-check: the stage of the vocal chain the console shows (0 =
    /// low cut … 6 = delay), with `--screen tune-pro`.
    pub pro_stage: Option<usize>,
    /// Self-check, with `--screen tune-notes`: put the note chosen with
    /// `--pro-stage` this many semitones from where it is.
    pub note_move: Option<f32>,
    pub at_secs: Option<f64>,
    /// Self-check: set the alignment correction and re-place the take.
    pub trim_ms: Option<f32>,
    /// Self-check: play the song this many semitones away from the original.
    pub key: Option<i32>,
    /// Self-check: take this as the singer's range (MIDI, low and high)
    /// instead of the one kept, without keeping it (`--range 48-67`).
    pub range: Option<(f32, f32)>,
    /// Self-check: export the finished song here (format from the extension,
    /// or the preset named by `format`).
    pub export: Option<PathBuf>,
    pub format: Option<String>,
    /// Self-check: play this file in the works player.
    pub play: Option<PathBuf>,
    /// Self-check: show the interface in this language, whatever is set.
    pub lang: Option<String>,
    /// Self-check: play this many seconds at zero volume and report.
    pub selftest_play: Option<f64>,
    /// Self-check: start the song at zero volume and leave it playing (to
    /// measure what drawing costs while a song plays).
    pub play_muted: bool,
    /// Open the clip screen on this file.
    pub clip: Option<PathBuf>,
    /// Self-check: fill in the song-writing page.
    pub write_caption: Option<String>,
    pub write_lyrics: Option<PathBuf>,
    /// Self-check: write one song as soon as the program is ready.
    pub write_generate: bool,
    /// Self-check: select this range (seconds) on the clip screen.
    pub clip_range: Option<(f64, f64)>,
    pub screenshot: Option<PathBuf>,
    /// Started by the new version after an in-app update.
    pub updated: bool,
    /// Started again after an in-app update that did not finish.
    pub update_failed: Option<String>,
    /// Look for a newer version on start.
    pub check_update: bool,
    /// Also download and install it (`--update`).
    pub auto_update: bool,
}

pub struct App {
    pub(crate) env: Env,
    pub(crate) settings: Settings,
    pub(crate) stats: Stats,
    pub(crate) works: Works,
    pub(crate) player: Option<Player>,
    pub(crate) today: i64,
    pub(crate) tab: Tab,
    pub(crate) stage: bool,
    pub(crate) library: Vec<LibraryItem>,
    pub(crate) job: Option<Job>,
    pub(crate) song: Option<Song>,
    pending_route: Option<console::PendingRoute>,
    pub(crate) export_job: Option<crate::song::exporting::ExportJob>,
    /// The lyrics editor, over everything else while it is open.
    pub(crate) lyrics: Option<LyricsEditor>,
    pub(crate) message: Option<(bool, String)>,
    pub(crate) launch: Launch,
    shot_frames: u32,
    pub(crate) mic_level: f32,
    /// A question on screen that has to be answered first.
    pub(crate) ask: Option<Ask>,
    /// The message that offers to take back a change to the notes.
    pub(crate) undo_toast: Option<String>,
    /// What a reset of the console replaced, while its message offers it.
    pub(crate) before_reset: Option<Box<crate::pro::Console>>,
    /// The settings' level meters: backing, guide, monitored voice.
    meters: [f32; 3],
    clip: Option<ClipView>,
    /// The song-writing page and the program that writes the songs.
    pub(crate) writer: Writer,
    backdrop: Backdrop,
    search: String,
    filter: Filter,
    show_settings: bool,
    tuning_detail:bool,
    audio_tab:console::AudioTab,
    /// How often feedback was stopped in this song, and when last.
    howls: u64,
    howled: Option<f64>,
    closing: closing::CloseState,
    /// Audio devices present, read when the settings open: (outputs,
    /// inputs, default output, default input).
    devices: Option<(Vec<String>, Vec<String>, Option<String>, Option<String>)>,
    pub(crate) notes: Vec<String>,
    /// Self-check: the rest of the start-up instructions wait for the key
    /// change asked for on the command line.
    wait_key: bool,
    /// The tuning page shows the professional console instead of the
    /// overview.
    pub(crate) pro: bool,
    /// Stage of the vocal chain whose controls the console shows.
    pub(crate) pro_stage: usize,
    /// The note editor of the console.
    pub(crate) note_view: crate::notes_edit::NoteView,
    /// Checking for, downloading and installing a newer version.
    updater: Updater,
    /// The free monthly allowance of new songs.
    /// Self-check (`--screen settings-update`): keep the settings scrolled
    /// to the update section.
    scroll_to_update: bool,
    /// The range test, over everything else while it is open.
    range_view: Option<range_view::RangeView>,
    /// The melody ranges of the songs of the library.
    ranges: crate::range::Index,
    /// The notes held in the takes recorded so far.
    sung: crate::range::Sung,
    /// The message saying a song was opened in the key advised for the
    /// singer (it offers the original key back).
    key_offer: Option<String>,
    /// Splitting a song into stems, from its card.
    pub(crate) stems: stems::Stems,
    /// Nearby sharing, over everything else while it is open.
    sharing: Option<share::Sharing>,
    /// A repair of the program from its download, while it runs.
    repairing: Option<repair::Repairing>,
}

pub const SONG_FILES: &[&str] = &[
    "mp3", "wav", "flac", "m4a", "aac", "ogg", "opus", "wma", "aiff", "aif", "caf", "ac3", "wv", "mp4", "mov", "mkv", "webm", "m4v", "avi",
];
const LYRIC_FILES: &[&str] = &["lrc", "srt", "txt"];

/// What to say after lyrics were read.
fn lyrics_imported(lines: usize, moved: Option<f64>) -> String {
    match moved {
        Some(secs) if secs > 0.0 => tf!("已导入 {lines} 句歌词。文件里的时间整体早了 {secs} 秒，已对齐到这首歌的旋律；在「修音」页的逐句表现里可以微调。", lines = lines, secs = format!("{:.2}", secs)),
        Some(secs) => tf!("已导入 {lines} 句歌词。文件里的时间整体晚了 {secs} 秒，已对齐到这首歌的旋律；在「修音」页的逐句表现里可以微调。", lines = lines, secs = format!("{:.2}", -secs)),
        None => tf!("已导入 {lines} 句歌词。", lines = lines),
    }
}

const fn spec(format: ExportFormat, depth: BitDepth, sample_rate: Option<u32>) -> ExportSpec {
    ExportSpec { format, depth, sample_rate }
}

/// What can be written: (settings key, name, exact file specification).
/// Projects run at 48 kHz, so the plain lossless formats are 24-bit/48 kHz;
/// the other rates are resampled from the project mix.
pub const FORMATS: [(&str, &str, ExportSpec); 17] = [
    ("mp3", "MP3 · 320 kbps", spec(ExportFormat::Mp3, BitDepth::I24, None)),
    ("m4a", "M4A (AAC) · 256 kbps", spec(ExportFormat::M4a, BitDepth::I24, None)),
    ("flac", "FLAC · 24-bit / 48 kHz", spec(ExportFormat::Flac, BitDepth::I24, Some(48_000))),
    ("flac96", "FLAC · 24-bit / 96 kHz", spec(ExportFormat::Flac, BitDepth::I24, Some(96_000))),
    ("wav", "WAV · 24-bit / 48 kHz", spec(ExportFormat::Wav, BitDepth::I24, Some(48_000))),
    ("wav96", "WAV · 32-bit float / 96 kHz", spec(ExportFormat::Wav, BitDepth::F32, Some(96_000))),
    ("wav441s", "WAV · 16-bit / 44.1 kHz", spec(ExportFormat::Wav, BitDepth::I16, Some(44100))),
    ("wav441", "WAV · 24-bit / 44.1 kHz", spec(ExportFormat::Wav, BitDepth::I24, Some(44100))),
    ("wav192", "WAV · 24-bit / 192 kHz", spec(ExportFormat::Wav, BitDepth::I24, Some(192000))),
    ("flac441s", "FLAC · 16-bit / 44.1 kHz", spec(ExportFormat::Flac, BitDepth::I16, Some(44100))),
    ("flac441", "FLAC · 24-bit / 44.1 kHz", spec(ExportFormat::Flac, BitDepth::I24, Some(44100))),
    ("flac192", "FLAC · 24-bit / 192 kHz", spec(ExportFormat::Flac, BitDepth::I24, Some(192000))),
    ("alac441s", "ALAC · 16-bit / 44.1 kHz", spec(ExportFormat::Alac, BitDepth::I16, Some(44100))),
    ("alac441", "ALAC · 24-bit / 44.1 kHz", spec(ExportFormat::Alac, BitDepth::I24, Some(44100))),
    ("alac", "ALAC · 24-bit / 48 kHz", spec(ExportFormat::Alac, BitDepth::I24, Some(48000))),
    ("alac96", "ALAC · 24-bit / 96 kHz", spec(ExportFormat::Alac, BitDepth::I24, Some(96000))),
    ("alac192", "ALAC · 24-bit / 192 kHz", spec(ExportFormat::Alac, BitDepth::I24, Some(192000))),
];

pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn key_label(key: i32) -> String {
    match key {
        0 => tr("原调").to_string(),
        k if k > 0 => tf!("升 {k}", k = k),
        k => tf!("降 {n}", n = -k),
    }
}

/// A child area for stock widgets inside a hand-placed rectangle.
pub fn child(ui: &mut Ui, rect: Rect, salt: &str) -> Ui {
    ui.new_child(UiBuilder::new().id_salt(salt).max_rect(rect).layout(Layout::top_down(Align::Min)))
}

fn extension(path: &std::path::Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

impl App {
    pub fn new(launch: Launch) -> Self {
        let mut env = Env::detect();
        // Self-check (`--screen settings-damaged`): the runtime as damaged.
        if launch.screen.as_deref() == Some("settings-damaged") {
            env.damaged = vec!["onnxruntime/onnxruntime.dll".into()];
        }
        let settings = Settings::load(&env.library);
        lang::set(Lang::resolve(launch.lang.as_deref().unwrap_or(&settings.language)));
        ams_engine::choose_audio(settings.audio_config());
        ams_engine::choose_devices(Some(settings.output_device.clone()), Some(settings.input_device.clone()));
        ams_engine::choose_monitor_preset(&settings.monitor_preset);
        let stats = Stats::load(&env.library);
        let works = Works::load(&env.library);
        let library = scan_library(&env.library);
        let mut writer = Writer::new(&env.library);
        if let Some(caption) = &launch.write_caption {
            writer.caption = caption.clone();
        }
        if let Some(text) = launch.write_lyrics.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            writer.ai_words = text.trim().is_empty();
            writer.lyrics = text;
        }
        writer.show(launch.screen.as_deref());
        let (tab, show_settings) = match launch.screen.as_deref() {
            Some("library") | Some("library-suits") | Some("delete") | Some("works") => (Tab::Library, false),
            Some(screen) if screen.starts_with("stems") || screen.starts_with("share") => (Tab::Library, false),
            Some(screen) if screen.starts_with("write") => (Tab::Write, false),
            Some("clip") => (Tab::Clip, false),
            Some("tune") | Some("result") | Some("tune-pro") | Some("tune-notes") | Some("tune-midi") | Some("tune-pro-voices") | Some("tune-pro-double" | "tune-pro-vocal" | "tune-pro-backing") => (Tab::Tune, false),
            Some("tune-pro-pitch" | "tune-arrange" | "tune-versions" | "tune-inserts" | "tune-send" | "tune-tracks" | "tune-selection") | Some("tune-notes-range") | Some("tune-notes-split") | Some("tune-notes-merge") | Some("tune-notes-end") => (Tab::Tune, false),
            Some("tune-notes-time") | Some("tune-notes-align") => (Tab::Tune, false),
            Some(screen) if screen.starts_with("settings-check") || screen.starts_with("settings-audio-") => (Tab::Sing, true),
            Some("settings-audio") | Some("settings-live") | Some("settings") | Some("settings-update") | Some("settings-update-refused") | Some("settings-update-unsigned") | Some("settings-damaged") | Some("about") => (Tab::Sing, true),
            _ => (Tab::Sing, false),
        };
        let audio_tab = {
            let screen = launch.screen.as_deref().unwrap_or_default();
            let mut tab = console::AudioTab::new(screen.starts_with("settings-audio"));
            if launch.screenshot.is_some() && screen.starts_with("settings-check") {
                tab.pose(screen, env.library.join("Sonatina audio check.txt"));
            }
            tab
        };
        let range_view = launch.screen.as_deref().and_then(range_view::RangeView::for_screen);
        let sharing = launch.screen.as_deref().and_then(|screen| share::Sharing::for_screen(screen, &library));
        let sung = crate::range::Sung::load(&env.library);
        let message = match (&launch.update_failed, launch.updated) {
            (Some(e), _) if e == update::INTERRUPTED => Some((true, tr("上次更新被中断，已恢复旧版本。").to_string())),
            (Some(e), _) => Some((true, tf!("更新没有完成，旧版本照常可用：{e}", e = e))),
            (None, true) => Some((false, tf!("已更新到 Sonatina {ver}。", ver = update::Version::current()))),
            (None, false) => None,
        };
        let updater = Updater::for_show(launch.screen.as_deref().unwrap_or_default());
        let scroll_to_update = matches!(launch.screen.as_deref(), Some("settings-update" | "settings-update-refused" | "settings-update-unsigned" | "settings-damaged"));
        let stems = stems::Stems::new(&env);
        let filter = match launch.screen.as_deref() {
            Some("library-suits") => Filter::Suits,
            Some("works") => Filter::Works,
            _ => Filter::All,
        };
        // Self-checks of the two questions the program asks.
        let ask = match launch.screen.as_deref() {
            Some("delete") => library.first().map(|item| Ask::DeleteSong { root: item.root.clone(), key: item.key.clone(), name: item.name.clone() }),
            Some("about") => Some(Ask::About),
            Some("write-terms") => Some(Ask::FlashTerms),
            _ => None,
        };
        App {
            env,
            settings,
            stats,
            works,
            player: None,
            today: stats::today(),
            tab,
            stage: false,
            library,
            job: None,
            song: None,
            pending_route: None,
            export_job: None,
            lyrics: None,
            message,
            closing: closing::CloseState {
                prompt: launch.screenshot.is_some() && launch.screen.as_deref() == Some("close-dialog"),
                ..Default::default()
            },
            tuning_detail:launch.screen.as_deref()==Some("settings-live"),
            audio_tab,
            howls: 0,
            howled: None,
            launch,
            shot_frames: 0,
            mic_level: 0.0,
            ask,
            undo_toast: None,
            before_reset: None,
            meters: [0.0; 3],
            clip: None,
            writer,
            backdrop: Backdrop::default(),
            search: String::new(),
            filter,
            show_settings,
            devices: None,
            notes: Vec::new(),
            wait_key: false,
            pro: false,
            pro_stage: 0,
            note_view: Default::default(),
            scroll_to_update,
            updater,
            range_view,
            ranges: Default::default(),
            sung,
            key_offer: None,
            stems,
            sharing,
            repairing: None,
        }
    }

    /// What the settings show about an update that was found: its notes,
    /// the download, the restart. True when the user asked to restart into
    /// the version that was downloaded.
    fn update_detail(&mut self, ui: &mut Ui, width: f32, recording: bool) -> bool {
        let mut restart = false;
        let mb = |bytes: u64| format!("{:.0} MB", bytes as f64 / 1_048_576.0);
        let (mut download, mut cancel) = (false, false);
        match &self.updater.state {
            update::State::Idle => {}
            update::State::Checking => {
                ui.label(RichText::new(tr("正在检查…")).color(DIM));
            }
            update::State::Latest => {
                ui.label(RichText::new(tr("已是最新版本。")).color(ICE));
            }
            update::State::Newer(release) => {
                ui.label(RichText::new(tf!("有新版本 {ver}（{date} 发布）。", ver = release.version, date = release.date)).color(PEACH));
                if !release.notes().is_empty() {
                    ui.label(RichText::new(release.notes()).color(DIM).small());
                }
                ui.horizontal_wrapped(|ui| {
                    match (&self.updater.problem, &release.asset) {
                        (Some(problem), _) => {
                            ui.label(RichText::new(problem).color(WARN).small());
                        }
                        (None, Some(asset)) if asset.installable() => {
                            if ui.button(tf!("下载并安装（{size}）", size = mb(asset.size))).clicked() {
                                download = true;
                            }
                        }
                        (None, Some(_)) => {
                            ui.label(RichText::new(tr("官网上的版本信息没有签名。为确保安全，不在程序内安装，请前往发布页下载。")).color(WARN).small());
                        }
                        (None, None) => {
                            ui.label(RichText::new(tr("这个版本没有 Windows 安装包，请到发布页查看。")).color(WARN).small());
                        }
                    }
                    if let Some(page) = release.page_on_site() {
                        if ui.button(tr("查看发布页")).clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(page));
                        }
                    }
                });
            }
            update::State::Downloading { done, total } => {
                ui.label(RichText::new(tf!("正在下载：{done} / {total}", done = mb(*done), total = mb(*total))).color(DIM));
                let fraction = if *total > 0 { (*done as f32 / *total as f32).min(1.0) } else { 0.0 };
                ui.horizontal(|ui| {
                    ui.add(egui::ProgressBar::new(fraction).desired_width(width - 90.0));
                    if ui.button(tr("取消")).clicked() {
                        cancel = true;
                    }
                });
            }
            update::State::Ready { version, .. } => {
                ui.label(RichText::new(tf!("新版本 {ver} 已下载并通过校验，重启后完成更新。", ver = version)).color(ICE));
                ui.horizontal(|ui| {
                    if ui.add_enabled(!recording, egui::Button::new(tr("重启并更新"))).clicked() {
                        restart = true;
                    }
                    if recording {
                        ui.label(RichText::new(tr("录音时不能重启。")).color(DIM).small());
                    }
                });
            }
            update::State::Failed(e) => {
                ui.label(RichText::new(e).color(WARN));
            }
        }
        if download {
            self.updater.download(ui.ctx());
        }
        if cancel {
            self.updater.cancel();
        }
        restart
    }

    /// `--update`: check, download and install without being asked twice.
    fn auto_update(&mut self, ctx: &egui::Context) {
        let report = |text: &str| eprintln!("update: {text}");
        match &self.updater.state {
            update::State::Idle | update::State::Checking | update::State::Downloading { .. } => {}
            update::State::Newer(release) => match &self.updater.problem {
                None if release.asset.as_ref().is_some_and(update::Asset::installable) => {
                    report(&format!("downloading {}", release.version));
                    self.updater.download(ctx);
                }
                problem => {
                    report(&format!("{} found but not installed: {}", release.version, problem.clone().unwrap_or_else(|| "no Windows package".into())));
                    self.launch.auto_update = false;
                }
            },
            update::State::Ready { version, .. } => {
                report(&format!("{version} is ready; restarting"));
                self.launch.auto_update = false;
                match self.updater.restart() {
                    Ok(()) => self.exit_now(ctx),
                    Err(e) => {
                        report(&e);
                        self.updater.state = update::State::Failed(e);
                    }
                }
            }
            update::State::Latest => {
                report(&format!("{} is the newest", update::Version::current()));
                self.launch.auto_update = false;
            }
            update::State::Failed(e) => {
                report(e);
                self.launch.auto_update = false;
            }
        }
    }

    pub(crate) fn info(&mut self, text: impl Into<String>) {
        self.message = Some((false, text.into()));
    }

    pub(crate) fn error(&mut self, text: impl std::fmt::Display) {
        // "invalid argument" is how the core labels its errors; it means
        // nothing to the person reading the message.
        self.message = Some((true, text.to_string().replace("invalid argument: ", "")));
    }

    /// Open a song, preparing it first if it is not ready.
    fn open_song(&mut self, root: PathBuf, file: Option<PathBuf>, ctx: &egui::Context) {
        self.open_sources(root,file,None,ctx);
    }

    fn open_sources(&mut self, root: PathBuf, file: Option<PathBuf>, accompaniment: Option<PathBuf>, ctx: &egui::Context) {
        // One separation at a time: each can take gigabytes of memory.
        if self.stems.busy() {
            self.error(tr("正在分轨导出，请在完成或停止后再打开其他歌曲。"));
            return;
        }
        if let Some(why) = self.song_unsaved() {
            self.error(why);
            return;
        }
        if !self.close_song() { return; }
        self.tab = Tab::Sing;
        let words = file.as_ref().and_then(|path| self.writer.drafts.iter().find(|d| d.path == *path && !d.request.instrumental))
            .map(|d| d.request.lyrics.clone()).filter(|t| !t.trim().is_empty());
        // Untimed TXT is only read on explicit drop (a sibling text file
        // might have nothing to do with the song).
        let sidecar = file.as_ref().and_then(|p| ["lrc","srt"].into_iter().map(|ext| p.with_extension(ext))
            .find(|f| f.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() <= 2_000_000)));
        let mut job = if accompaniment.is_some() {
            crate::jobs::start_import(root,file,accompaniment,None,ctx.clone())
        } else {
            start_prepare(root,file,self.env.model.as_ref().ok().cloned(),ctx.clone())
        };
        job.sidecar = sidecar;
        job.words = words;
        self.job = Some(job);
    }

    fn import_song(&mut self, file: PathBuf, ctx: &egui::Context) {
        if ams_core::channel::is_stable() {
            self.error(tr("分别选择同一起点的独立人声和伴奏，无需分离模型。"));
            return;
        }
        match self.env.blocking_problem() {
            // The sentence only: which folders were searched is in the console's status lights.
            Some(problem) => self.error(problem),
            None => {
                let root = project_root_for(&self.env.library, &file);
                self.open_song(root, Some(file), ctx);
            }
        }
    }

    /// Why the open song cannot be put away now without losing something.
    /// What could not be stored before is tried once more first.
    pub(crate) fn song_unsaved(&mut self) -> Option<&'static str> {
        let song = self.song.as_mut()?;
        // Unlike a whole take, a line being sung again is not kept without
        // being asked: it is listened to first.
        if song.punch_recording() {
            return Some(tr("请先停止录音。"));
        }
        if song.keep_trying(&self.settings, true) {
            self.take_finished();
        }
        self.song.as_ref()?.closing_loses()
    }

    /// Put the open song away: keep a take that is being recorded, release
    /// the audio devices, remember the settings.
    fn close_song(&mut self) -> bool {
        if let Some(song) = self.song.as_mut().filter(|s| s.is_recording()) {
            match song.finish_recording(&self.settings) {
                Ok(true) => self.take_finished(),
                Ok(false) => {}
                Err(e) => {
                    self.error(tf!("保存录音失败：{e}", e = e));
                    return false;
                }
            }
        }
        self.song = None;
        self.settle_route(false);
        self.lyrics = None;
        self.stage = false;
        self.note_view.forget();
        self.library = scan_library(&self.env.library);
        self.settings.save(&self.env.library);
        true
    }

    /// Remember a finished file that was just written.
    pub(crate) fn add_work(&mut self, path: PathBuf, format: &str, secs: f64) {
        self.works.add(Work { path, format: format.to_string(), made: works::today_text(), secs, ai: false });
        self.works.save(&self.env.library);
    }

    /// Play a finished file here, or stop it if it is the one playing.
    pub(crate) fn toggle_work(&mut self, path: &std::path::Path) {
        self.writer.pause_listening();
        if self.player.as_ref().map_or(false, |p| p.path == path) {
            self.player = None;
            return;
        }
        self.player = None;
        if let Some(song) = self.song.as_mut() {
            if !song.is_recording() {
                song.deck.pause();
            }
            song.stop_preview();
        }
        match Player::open(path) {
            Ok(player) => self.player = Some(player),
            Err(e) => self.error(tf!("无法播放这个文件：{e}", e = e)),
        }
    }

    /// A take was just recorded: count it in the singing statistics.
    pub(crate) fn take_finished(&mut self) {
        let Some(raw) = self.song.as_ref().and_then(|s| s.raw_take.as_ref()) else { return };
        // A new take: the steps back of the note editor were the old one's.
        self.note_view.forget();
        self.today = stats::today();
        self.stats.add_take(self.today, raw.samples.len() as f64 / raw.rate.max(1) as f64);
        self.stats.save(&self.env.library);
        self.settings.save(&self.env.library);
        self.remember_take();
        if let Some(bleed) = self.song.as_ref().and_then(|s| s.bleed) {
            self.info(tf!("录音里混进了伴奏（比其余声音低约 {n} dB），评分前已经把它减掉。戴耳机唱，成品会更干净。", n = format!("{:.0}", -bleed.level_db())));
        }
    }

    fn pump_job(&mut self, ctx: &egui::Context) {
        let Some(job) = self.job.as_mut() else { return };
        let mut finished = None;
        for event in job.rx.try_iter() {
            match event {
                JobEvent::Stage { text, progress } => {
                    if progress.is_some() && job.separating_since.is_none() {
                        job.separating_since = Some(Instant::now());
                    }
                    job.stage = text;
                    job.progress = progress;
                }
                JobEvent::Done(loaded) => finished = Some(Ok(loaded)),
                JobEvent::Failed(e) => finished = Some(Err(e)),
            }
        }
        match finished {
            Some(Ok(loaded)) => {
                let (sidecar, words) = (job.sidecar.take(),job.words.take());
                self.job = None;
                match Song::from_loaded(*loaded, &self.settings, ctx) {
                    Ok(mut song) => {
                        if self.launch.lyrics.is_none() && !song.has_lyrics() {
                            let loaded = if let Some(path) = sidecar {
                                Some(song.import_lyrics(&path))
                            } else { words.map(|w| song.place_words(&w,"Flash")) };
                            match loaded {
                                Some(Ok((n, moved))) => {
                                    self.notes.push(format!("auto lyrics: {n} lines"));
                                    if song.dir.project.lyrics.as_ref().is_some_and(|l| matches!(l.provenance,ams_core::Provenance::Estimated)) {
                                        self.info(tr("歌词已按旋律估算时间，请在歌词编辑器里核对。"));
                                    } else { self.info(lyrics_imported(n,moved)); }
                                }
                                Some(Err(e)) => self.error(tf!("歌词导入失败：{e}", e = e)),
                                None => {}
                            }
                        }
                        self.offer_key(&mut song, ctx);
                        if let Some(key) = self.launch.key.take() {
                            song.set_key(key, ctx);
                            self.wait_key = true;
                        }
                        self.song = Some(song);
                        self.library = scan_library(&self.env.library);
                        if !self.wait_key {
                            self.after_load();
                        }
                    }
                    Err(e) => self.error(tf!("无法打开音频输出设备：{e}", e = e)),
                }
            }
            Some(Err(e)) => {
                self.job = None;
                self.library = scan_library(&self.env.library);
                if self.env.note_damage(&e) {
                    // Which part, and that the settings can repair it.
                    self.error(self.env.blocking_problem().unwrap_or_else(|| tr("Sonatina 的程序文件已损坏。").to_string()));
                } else if e != "invalid argument: cancelled" && !e.contains("separation cancelled") {
                    self.error(tf!("准备歌曲失败：{e}", e = e));
                }
            }
            None => ctx.request_repaint_after(std::time::Duration::from_millis(200)),
        }
    }

    /// Apply command-line instructions once the song is open.
    fn after_load(&mut self) {
        let Some(song) = self.song.as_mut() else { return };
        if let Some(lyrics) = self.launch.lyrics.take() {
            match song.import_lyrics(&lyrics) {
                Ok((n, moved)) => self.notes.push(format!("lyrics: {n} lines, moved onto the melody by {moved:?} s")),
                Err(e) => self.message = Some((true, tf!("歌词导入失败：{e}", e = e))),
            }
        }
        if let Some(take) = self.launch.take.take() {
            if let Err(e) = song.import_take_file(&take, &self.settings) {
                // A failed replacement must never export an earlier take under the new name.
                self.launch.export = None;
                self.notes.push(format!("take import failed: {e}"));
                self.message = Some((true, tf!("人声文件导入失败：{e}", e = crate::jobs::plain(&e))));
            } else if let Some(take) = &song.take {
                self.sung.mark_imported(&take.asset.id);
                self.sung.save(&self.env.library);
            }
        }
        let notes = &mut self.notes;
        if let Some(ms) = self.launch.trim_ms.take() {
            self.settings.latency_trim_ms = ms;
            if let Err(e) = song.realign(&self.settings) {
                notes.push(format!("realign failed: {e}"));
            }
            if let Some(score) = &song.score {
                let timing: Vec<String> = score.lines.iter().map(|l| format!("{:?}", l.timing_ms.map(|t| t.round()))).collect();
                notes.push(format!("after trim {ms} ms: line timing {}", timing.join(" ")));
            }
        }
        // The self-check view and its optional export must use the same routing.
        // Set this up before ensure_mix(), not after writing the file.
        match self.launch.screen.as_deref() {
            Some(screen @ ("tune-pro-voices" | "tune-pro-double")) => {
                (song.voices.harmony, song.voices.double) = (screen == "tune-pro-voices", true);
                song.voices.root = self.launch.pro_stage.map_or(-1, |r| r.min(11) as i32);
                song.refresh(&self.settings);
            }
            Some(screen @ ("tune-pro-vocal" | "tune-pro-backing")) => {
                song.solo_vocal = Some(screen == "tune-pro-vocal");
                song.refresh(&self.settings);
            }
            _ => {}
        }
        // A .mid path: the melody as MIDI (`--format original` adds the
        // original melody).
        if let Some(path) = self.launch.export.take_if(|p| p.extension().is_some_and(|e| e == "mid")) {
            match song.export_midi(&path, self.launch.format.as_deref() == Some("original"), &self.env.library, &self.settings) {
                Ok(r) => notes.push(format!("MIDI exported to {}: {} notes of the sung melody, {} lyric lines", path.display(), r.notes, r.lyric_lines)),
                Err(e) => notes.push(format!("MIDI export failed: {e}")),
            }
        }
        if let Some(path) = self.launch.export.take() {
            let preset = match &self.launch.format {
                Some(key) => FORMATS.iter().find(|f| f.0 == key),
                None => FORMATS.iter().find(|f| Some(f.2.format.extension()) == path.extension().and_then(|e| e.to_str())),
            };
            let (label, spec) = preset.map_or(("WAV", ExportSpec::of(ExportFormat::Wav)), |f| (f.1, f.2));
            let exported = song.export(&path, spec, &self.settings);
            if let Ok((report, sidecar)) = &exported {
                self.works.add(Work { path: path.clone(), format: label.to_string(), made: works::today_text(), secs: report.duration_secs, ai: false });
                self.works.save(&self.env.library);
                if let Some(result) = sidecar {
                    notes.push(format!("lyrics written to {}: {:?}", path.with_extension("lrc").display(), result));
                }
            }
            match exported {
                Ok((r, _)) => notes.push(format!(
                    "exported {} (take key {:+}): vocal gain {:+.1} dB, {:?} LUFS, {:?} dBTP, limited_by_peak={}",
                    path.display(),
                    song.take_key,
                    r.vocal_gain_db,
                    r.loudness.lufs_after.map(|v| (v * 10.0).round() / 10.0),
                    r.loudness.true_peak_after_dbtp.map(|v| (v * 10.0).round() / 10.0),
                    r.loudness.limited_by_peak
                )),
                Err(e) => notes.push(format!("export failed: {e}")),
            }
        }
        if let Some(secs) = self.launch.selftest_play.take() {
            // Inaudible: both tracks at zero gain. Checks that the output
            // device really pulls audio and the position advances.
            song.deck.set_gain(0, 0.0);
            song.deck.set_gain(1, 0.0);
            song.deck.seek(0.0);
            song.deck.play();
            let started = Instant::now();
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
            song.deck.pause();
            notes.push(format!(
                "silent playback on \"{}\" at {} Hz: position {:.2} s after {:.2} s, reported output latency {:.0} ms",
                song.deck.output_device(),
                song.deck.sample_rate(),
                song.deck.position_secs(),
                started.elapsed().as_secs_f64(),
                song.deck.latency_secs() * 1000.0
            ));
            song.apply_gains(&self.settings);
        }
        if std::mem::take(&mut self.launch.play_muted) {
            song.deck.set_gain(0, 0.0);
            song.deck.set_gain(1, 0.0);
            song.deck.seek(0.0);
            song.deck.play();
        }
        if self.launch.screenshot.is_some() {
            notes.push(format!(
                "melody: {:.1} s voiced in {} notes, confidence {:?}; {} judged lines; take: {}; score total {:?}",
                song.melody.voiced_frames() as f64 * song.melody.hop_secs,
                song.notes.len(),
                song.melody_confidence,
                song.spans.len(),
                song.take.is_some(),
                song.score.as_ref().and_then(|s| s.total)
            ));
            if let Some(score) = &song.score {
                notes.push(format!(
                    "five dimensions: pitch {:.0} rhythm {:.0} stability {:.0} breath {:?} coverage {:.0}; previous take total {:?}",
                    score.pitch,
                    score.rhythm,
                    score.stability,
                    score.breath.map(|b| b.round()),
                    score.coverage,
                    song.previous.as_ref().and_then(|p| p.total)
                ));
            }
        }
        if let Some(at) = self.launch.at_secs {
            song.deck.seek(at);
        }
        if self.launch.reading {
            song.lyric_view.show_reading_for_check(&song.dir, &song.parts.vocals);
        }
        match self.launch.screen.as_deref() {
            Some("stage" | "stage-monitor" | "stage-mic-faint" | "stage-mic-nothing") => self.stage = true,
            // The grade that rises after a line while recording, for the
            // line that ended last before `--at` (from the stored take).
            Some(screen @ ("pop" | "stage-pop")) => {
                self.stage = screen == "stage-pop";
                let at = song.deck.position_secs();
                let line = song.spans.iter().rposition(|s| s.1 <= at);
                let score = line.and_then(|i| song.score.as_ref()?.lines.iter().find(|l| (l.start - song.spans[i].0).abs() < 1e-6)?.score);
                song.lyric_view.shown_pop = line.zip(score);
                notes.push(format!("grade pop: line {line:?}, score {score:?}"));
            }
            Some("tune") | Some("result") | Some("tune-midi") => self.tab = Tab::Tune,
            Some("tune-pro-voices" | "tune-pro-double" | "tune-pro-vocal" | "tune-pro-backing") => {
                (self.tab, self.pro) = (Tab::Tune, true);
            }
            Some(screen @ ("tune-arrange" | "tune-versions" | "tune-inserts" | "tune-send" | "tune-tracks" | "tune-selection")) => {
                self.tab = Tab::Tune;
                self.pro = true;
                song.work.tab = if screen=="tune-versions"{2}else{1};
                song.work.inspector=match screen {"tune-inserts"=>1,"tune-send"=>2,_=>0};
                if matches!(screen,"tune-tracks"|"tune-selection") && !song.work.arrangement.layers.is_empty(){song.work.row=2;}
                if screen=="tune-selection" {song.work.selection=Some((song.work.row,5.,7.));}
            }
            Some("tune-pro") | Some("tune-pro-pitch") => {
                self.tab = Tab::Tune;
                self.pro = true;
                self.pro_stage = self.launch.pro_stage.unwrap_or(0).min(7);
            }
            Some(screen @ ("tune-notes" | "tune-notes-range" | "tune-notes-split" | "tune-notes-merge" | "tune-notes-end" | "tune-notes-time" | "tune-notes-align")) => {
                // range: the chosen note and the next two; split: the chosen
                // note split in the middle; merge: it joined with the next;
                // end: the last of its controls; time: it moved later and
                // made longer; align: every note aligned to the original.
                let (more, then) = match screen {
                    "tune-notes-range" => (2, None),
                    "tune-notes-split" => (0, Some("split")),
                    "tune-notes-merge" => (1, Some("merge")),
                    "tune-notes-time" => (0, Some("time")),
                    "tune-notes-align" => (0, Some("align")),
                    _ => (0, None),
                };
                (self.tab, self.pro) = (Tab::Tune, true);
                self.note_view.set_open(true);
                self.note_view.pick = self.launch.pro_stage;
                self.note_view.pick_move = self.launch.note_move;
                (self.note_view.pick_more, self.note_view.pick_then) = (more, then);
            }
            Some(screen) if screen.starts_with("practice") => {
                let screen = screen.to_string();
                self.practice_selfcheck(&screen);
            }
            Some(screen @ ("lyrics" | "lyrics-tap" | "lyrics-language" | "lyrics-busy" | "lyrics-ready" | "lyrics-no-runtime" | "lyrics-no-model")) => {
                let tap = screen == "lyrics-tap";
                self.open_lyrics_editor();
                let file = self.launch.edit_lyrics.take();
                let notes = self.lyrics_selfcheck(file.as_deref(), self.launch.auto_place, tap);
                self.notes.extend(notes);
            }
            _ => {}
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(path) = self.launch.screenshot.clone() else { return };
        let ready = self.job.is_none()
            && (self.launch.open.is_none() || self.song.is_some() || self.message.is_some())
            && !self.wait_key
            && self.song.as_ref().map_or(true, |s| !s.key_busy() && !s.building())
            && self.clip.as_ref().map_or(true, |c| c.ready() && self.launch.clip_range.is_none())
            && self.writer.settled()
            && !self.launch.write_generate
            && !self.launch.check_update
            && !self.updater.busy()
            && self.song.as_ref().map_or(true, |s| !s.lyric_view.busy())
            && !self.ranges.busy()
            && !self.stems.busy();
        // A minimized window has no pixels to read (egui_glow panics on a
        // zero-sized read): bring it back and wait until it has a size.
        let (minimized, size) = ctx.input(|i| (i.viewport().minimized == Some(true), i.screen_rect.size()));
        if minimized {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }
        let visible = !minimized && size.x >= 1.0 && size.y >= 1.0;
        if !visible {
            self.shot_frames = self.shot_frames.min(11);
            ctx.request_repaint();
        }
        if ready && visible {
            self.shot_frames += 1;
        }
        if self.shot_frames == 12 {
            if let Some(song) = &self.song {
                self.notes.push(format!("key heard {:+}, key of the take {:+}", song.key, song.take_key));
                self.notes.push(song.lyric_view.describe());
                if let Some(score) = &song.score {
                    let grades: Vec<String> = score.lines.iter().map(|l| l.score.map_or("-".to_string(), |s| format!("{} {s:.0}", ams_sing::Grade::of(s).label()))).collect();
                    self.notes.push(format!("grades: take {:?}; lines {}", score.total.map(|t| ams_sing::Grade::of(t).label()), grades.join(", ")));
                }
                self.notes.push(song.practice_report());
                self.notes.push(match song.bleed {
                    Some(b) => format!("backing found in the take: {:.1} dB, arriving {:?} s late; taken out before judging", b.level_db(), b.delay_secs),
                    None => "no backing found in the take".to_string(),
                });
                // The finished song is built in the background: reported
                // once it is done (the screenshot waits for it).
                if let Some(tuned) = &song.tuned {
                    self.notes.push(format!(
                        "tune [{}]: followed_melody={} scale={:?} report={:?}; matched cents={:?}; pitch score {:?} -> {:?}",
                        self.settings.tune_mode,
                        tuned.followed_melody,
                        tuned.scale,
                        tuned.report,
                        tuned.error_cents,
                        song.score.as_ref().map(|s| s.pitch.round()),
                        song.tuned_pitch_score.map(|p| p.round())
                    ));
                    let secs = tuned.unvoiced.iter().fold(0.0, |sum, (a, b)| sum + b - a);
                    self.notes.push(format!("unvoiced left alone: {} spans, {:.2} s", tuned.unvoiced.len(), secs));
                }
                if !song.sung_notes.is_empty() {
                    let chosen = self.note_view.selected.and_then(|s| song.sung_notes.iter().find(|n| (n.start_secs - s).abs() < 1e-6));
                    self.notes.push(format!("notes of the take: {}; changed by hand: {:?}; chosen: {:?}", song.sung_notes.len(), song.edits, chosen));
                    let moved: Vec<String> = song.sung_notes.iter().zip(song.heard()).filter(|(n, h)| (h.0 - n.start_secs).abs() > 5e-4 || (h.1 - n.end_secs).abs() > 5e-4).map(|(n, h)| format!("{:.3}-{:.3} heard {:.3}-{:.3}", n.start_secs, n.end_secs, h.0, h.1)).collect();
                    self.notes.push(format!("notes heard elsewhere than sung: {} {moved:?}", moved.len()));
                }
                if let Some(voice) = &song.voice_report {
                    self.notes.push(format!("vocal chain [{}]: {voice:?}", self.settings.studio.voice));
                }
                if let Some((_, report)) = &song.mix {
                    self.notes.push(format!("pre-master peaks: voice {:?}, backing {:?}", report.vocal_peaks, report.backing_peaks));
                    self.notes.push(format!("finished song: vocal gain {:+.1} dB, {:?}", report.vocal_gain_db, report.loudness));
                }
                if song.voices.spec().any() {
                    let stored: Vec<String> = song.dir.project.assets.iter().filter_map(|a| a.derived.as_ref().filter(|d| d.process == "voices").map(|d| d.output.clone())).collect();
                    self.notes.push(format!("backing voices: {:?} in {:?}; stored {stored:?}", song.voices.spec(), song.harmony_key()));
                }
            }
            if let Some((_, text)) = self.message.as_ref().filter(|_| self.note_view.open) {
                self.notes.push(format!("message: {text}"));
            }
            self.range_notes();
            for text in widgets::cut_texts() {
                self.notes.push(format!("cut short: {text}"));
            }
            let _ = std::fs::write(path.with_extension("txt"), self.notes.join("\n"));
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let saved = image::save_buffer(&path, image.as_raw(), image.width() as u32, image.height() as u32, image::ColorType::Rgba8);
            if let Err(e) = saved {
                eprintln!("screenshot failed: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint();
    }

    /// Carry out what the user asked for on the screen just drawn.
    pub(crate) fn apply(&mut self, act: Act, ctx: &egui::Context) {
        // The devices are away until the check has given them back.
        if self.audio_tab.check.running() && matches!(act, Act::TogglePlay | Act::Record | Act::Mic | Act::Monitor | Act::Preview | Act::PreviewAt(_) | Act::Practice(_) | Act::Lyrics | Act::Range) {
            self.message = Some((false, tr("检测期间无法播放和录音。").into()));
            return;
        }
        match act {
            Act::Go(tab) => self.tab = tab,
            Act::Stage(open) => self.stage = open,
            Act::Pro(open) => {
                self.pro = open;
                self.note_view.set_open(false);
                if open {
                    self.tab = Tab::Tune;
                }
            }
            Act::Notes(open) => {
                self.note_view.set_open(open);
                if open {
                    (self.tab, self.pro) = (Tab::Tune, true);
                }
            }
            Act::Settings => self.show_settings = true,
            Act::Range => self.open_range(),
            Act::Share(ref song) => self.open_sharing(song.clone(), ctx),
            Act::PickPair => {
                if self.job.is_some() || self.song.as_ref().is_some_and(|s|s.is_recording()) { return; }
                let pick=|title:&str|rfd::FileDialog::new().add_filter(tr("音频"), SONG_FILES).set_title(title).pick_file();
                let Some(guide)=pick(tr("1 / 2　选择独立原唱人声")) else { return };
                let Some(backing)=pick(tr("2 / 2　选择同步伴奏")) else { return };
                let base=project_root_for(&self.env.library,&guide);
                let mut root=base.clone();
                let mut n=2;
                while root.exists() {
                    let stem=base.file_stem().unwrap().to_string_lossy();
                    root=base.with_file_name(format!("{stem} ({n}).amsproj"));
                    n+=1;
                }
                self.open_sources(root,Some(guide),Some(backing),ctx);
                return;
            }
            Act::PickSong if ams_core::channel::is_stable() => {
                self.apply(Act::PickPair, ctx);
                return;
            }
            Act::PickSong => {
                if let Some(file) = rfd::FileDialog::new().add_filter(tr("音频或视频"), SONG_FILES).set_title(tr("选择一首歌")).pick_file() {
                    self.import_song(file, ctx);
                }
                return;
            }
            Act::PickClip => {
                if let Some(file) = rfd::FileDialog::new().add_filter(tr("音频或视频"), SONG_FILES).set_title(tr("选择要截取的音频或视频")).pick_file() {
                    self.clip = Some(ClipView::open(file, ctx));
                    self.tab = Tab::Clip;
                }
                return;
            }
            Act::Open(root) => {
                self.open_song(root, None, ctx);
                return;
            }
            Act::Practice(what) => {
                self.practise(what);
                return;
            }
            // Where a take cannot be kept, or a line is being sung again,
            // the record key belongs to practice.
            Act::Record if self.song.as_ref().is_some_and(|s| s.practice_owns_record()) => {
                self.practise(crate::sing::Do::Record);
                return;
            }
            Act::Sing(file) => {
                if self.job.is_some() {
                    self.error(tr("正在准备另一首歌，等它完成或取消后再导入。"));
                } else {
                    // Written on the songwriting page: it counted there.
                    self.import_song(file, ctx);
                }
                return;
            }
            _ => {}
        }
        let Some(song) = self.song.as_mut() else { return };
        let recording = song.is_recording();
        let mut error = None;
        let mut finished = false;
        let mut open_editor = false;
        match act {
            Act::TogglePlay if !recording => {
                if song.deck.is_playing() {
                    song.deck.pause();
                } else {
                    song.stop_preview();
                    if song.deck.ended() {
                        song.deck.seek(0.0);
                    }
                    song.deck.play();
                }
            }
            Act::Record => {
                if recording {
                    match song.finish_recording(&self.settings) {
                        Ok(true) => finished = true,
                        Ok(false) => error = Some(tr("没有录到声音。请检查麦克风是否可用、系统是否允许本程序使用麦克风。").to_string()),
                        Err(_) if song.deck.finalizing() => {}
                        Err(e) => error = Some(tf!("保存录音失败：{e}", e = e)),
                    }
                } else if let Err(e) = song.start_recording(&self.settings) {
                    error = Some(tf!("无法开始录音：{e}", e = e));
                }
            }
            Act::PrevLine | Act::NextLine if !recording => {
                let now = song.deck.position_secs();
                let forward = matches!(act, Act::NextLine);
                let target = if song.spans.is_empty() {
                    now + if forward { 10.0 } else { -10.0 }
                } else if forward {
                    song.spans.iter().map(|s| s.0).find(|start| *start > now + 1.0).map_or(now, |start| start - 0.8)
                } else {
                    // Back to the start of this line, or to the one before
                    // when this one has only just begun.
                    song.spans.iter().rev().map(|s| s.0).find(|start| *start < now - 1.5).map_or(0.0, |start| start - 0.8)
                };
                song.deck.seek(target.clamp(0.0, song.deck.duration_secs()));
            }
            Act::Restart if !recording => song.deck.seek(0.0),
            Act::Seek(secs) if !recording => song.deck.seek(secs),
            Act::Key(step) if !recording => song.set_key((song.key_wanted + step).clamp(-KEY_RANGE, KEY_RANGE), ctx),
            Act::Mic if !recording => {
                if song.deck.input_device().is_some() {
                    song.deck.close_input();
                } else if let Err(e) = song.deck.open_input() {
                    error = Some(tf!("无法打开麦克风：{e}", e = e));
                }
            }
            Act::ToggleGuide if !song.punch_waiting() => {
                self.settings.toggle_guide();
                song.apply_gains(&self.settings);
                self.settings.save(&self.env.library);
            }
            Act::Monitor => {
                // On needs the microphone: open it if it is not. While
                // recording it is open already, and switching is harmless.
                let on = !(self.settings.monitor && song.deck.input_device().is_some());
                if on && song.deck.input_device().is_none() {
                    if let Err(e) = song.deck.open_input() {
                        error = Some(tf!("无法打开麦克风：{e}", e = e));
                    }
                }
                self.settings.monitor = on && song.deck.input_device().is_some();
                song.apply_gains(&self.settings);
            }
            Act::Reading(on) => {
                if let Err(e) = song.lyric_view.set_reading(on, &mut song.dir, &song.parts.vocals) {
                    error = Some(tf!("设置没有保存成功：{e}", e = e));
                }
            }
            Act::Lyrics if recording => error = Some(tr("录音时不能编辑歌词。").to_string()),
            // The editor plays the song straight through: practice steps
            // aside, once a line sung again has been kept or undone.
            Act::Lyrics if song.punch_waiting() => error = Some(tr("先保留或撤销刚重录的这一句，再编辑歌词。").to_string()),
            Act::Lyrics if song.practice.looped.is_some() || song.practice.punch.is_some() => match song.leave_practice(&self.settings) {
                Ok(()) => open_editor = true,
                Err(e) => error = Some(e.to_string()),
            },
            Act::Lyrics => open_editor = true,
            Act::ImportTake if !recording => {
                if let Some(file) = rfd::FileDialog::new().add_filter(tr("音频"), SONG_FILES).set_title(tr("选择一段已经录好的人声")).pick_file() {
                    if let Err(e) = song.import_take_file(&file, &self.settings) {
                        error = Some(tf!("人声文件导入失败：{e}", e = crate::jobs::plain(&e)));
                    } else if let Some(take) = &song.take {
                        // Not sung here: kept out of the singer's range.
                        self.sung.mark_imported(&take.asset.id);
                        self.sung.save(&self.env.library);
                    }
                }
            }
            Act::Tune(key) => {
                self.settings.use_tune_preset(key);
                song.refresh(&self.settings);
                self.settings.save(&self.env.library);
            }
            Act::Preview => {
                if song.preview.is_some() || song.preview_pending() {
                    song.stop_preview();
                } else if let Err(e) = song.start_preview(&self.settings) {
                    error = Some(tf!("无法试听：{e}", e = e));
                }
            }
            Act::PreviewAt(at) => {
                if song.preview.is_some() || song.preview_pending() {
                    song.stop_preview();
                } else if let Err(e) = song.start_preview_at(&self.settings, at) {
                    error = Some(tf!("无法试听：{e}", e = e));
                }
            }
            Act::Studio => {
                song.refresh(&self.settings);
                self.settings.save(&self.env.library);
            }
            _ => {}
        }
        if finished {
            self.take_finished();
        }
        if open_editor {
            self.open_lyrics_editor();
        }
        if let Some(e) = error {
            self.error(e);
        }
    }

    fn dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if dropped.is_empty() { return; }
        if self.job.is_some() {
            self.error(tr("正在准备另一首歌，等它完成或取消后再导入。"));
            return;
        }
        if self.song.as_ref().is_some_and(|s| s.is_recording()) {
            self.error(tr("请先停止录音。"));
            return;
        }
        if self.range_view.is_none() && self.sharing.is_none() && self.lyrics.is_none() && self.tab != Tab::Clip && dropped.len() == 2 {
            let audio = dropped.iter().find(|p| SONG_FILES.contains(&extension(p).as_str()));
            let text = dropped.iter().find(|p| LYRIC_FILES.contains(&extension(p).as_str()));
            if let (Some(audio),Some(text)) = (audio, text) {
                self.import_song(audio.clone(),ctx);
                if let Some(job) = &mut self.job { job.sidecar = Some(text.clone()); }
                return;
            }
        }
        for file in dropped {
            if self.job.is_some() { break; }
            let ext = extension(&file);
            if self.sharing.is_some() {
                self.error(tr("请先关闭“附近分享”，再导入文件。"));
            } else if self.range_view.is_some() {
                self.error(tr("正在测音域：先关闭测试，再导入文件。"));
            } else if self.lyrics.is_some() && !LYRIC_FILES.contains(&ext.as_str()) {
                self.error(tr("正在编辑歌词，请先保存或关闭编辑器，再导入其他文件。"));
            } else if self.lyrics.is_some() {
                self.edit_dropped_lyrics(&file);
            } else if LYRIC_FILES.contains(&ext.as_str()) {
                match self.song.as_mut() {
                    Some(song) => match song.import_lyrics(&file) {
                        Ok(_) if ext == "txt" => self.info(tr("歌词已按旋律估算时间，请在歌词编辑器里核对。")),
                        Ok((n, moved)) => self.info(lyrics_imported(n, moved)),
                        Err(e) => self.error(tf!("歌词导入失败：{e}", e = e)),
                    },
                    None => self.error(tr("先打开一首歌，再把歌词文件拖进来。")),
                }
            } else if !SONG_FILES.contains(&ext.as_str()) {
                self.error(tf!("不认识这种文件（.{ext}）。可以拖入常见的音频、视频或 LRC/SRT 歌词文件。", ext = ext));
            } else if self.tab == Tab::Clip {
                self.clip = Some(ClipView::open(file, ctx));
            } else if self.job.is_some() {
                self.error(tr("正在准备另一首歌，等它完成或取消后再导入。"));
            } else {
                self.import_song(file, ctx);
            }
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.02, 0.04, 0.10, 1.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.close_request(ctx);
        if self.closing.exiting { return; }
        if self.closing.prompt && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.closing = closing::CloseState::default();
        }
        if let Some(file) = self.launch.clip.take() {
            self.clip = Some(ClipView::open(file, ctx));
            self.tab = Tab::Clip;
        }
        if let (Some(clip), Some((a, b))) = (self.clip.as_mut(), self.launch.clip_range) {
            if clip.ready() {
                clip.select(a, b);
                self.launch.clip_range = None;
            }
        }
        if let Some(file) = self.launch.import.take() {
            let root = project_root_for(&self.env.library, &file);
            self.launch.open = Some(root.clone());
            self.open_song(root, Some(file), ctx);
            // Not started: say why once, not again
            // each time the message is closed.
            if self.job.is_none() {
                self.launch.open = None;
            }
        }
        if let Some(root) = self.launch.open.clone() {
            if self.song.is_none() && self.job.is_none() && self.message.is_none() {
                self.open_song(root, None, ctx);
                if self.job.is_none() {
                    self.launch.open = None;
                }
            }
        }
        self.pump_job(ctx);
        self.pump_writer(ctx);
        self.range_tick(ctx);
        self.sharing_tick();
        if self.launch.check_update {
            self.launch.check_update = false;
            self.updater.check(ctx);
        }
        // The background work asks for a frame with every message it sends.
        self.updater.poll();
        if self.launch.auto_update {
            self.auto_update(ctx);
        }
        let smart_check = cfg!(debug_assertions) && self.launch.screenshot.is_some()
            && self.launch.screen.as_deref() == Some("write-smart");
        if self.launch.write_generate && smart_check {
            if self.job.is_none() {
                self.launch.write_generate = false;
                self.tab = Tab::Write;
                self.start_smart(ctx);
            }
        } else if self.launch.write_generate && self.writer.ready_to_write() {
            self.launch.write_generate = false;
            let started = self.writer.generate(&self.env.library, ctx);
            self.notes.push(format!("write: started {:?} with {:?}", started, self.writer.request()));
        } else if self.launch.write_generate && self.writer.cannot_write() {
            self.launch.write_generate = false;
            self.notes.push("write: the program cannot write songs here".into());
        }
        self.dropped_files(ctx);
        if let Some(file) = self.launch.play.take() {
            self.toggle_work(&file);
            self.filter = Filter::Works;
            self.tab = Tab::Library;
        }
        if self.player.as_ref().map_or(false, |p| p.deck.ended()) {
            self.player = None;
        }
        if self.player.is_some() {
            crate::frame::animate(ctx);
        }

        // Keep the open song running.
        let mut finished = false;
        let mut route_ok = true;
        if let Some(song) = self.song.as_mut() {
            self.mic_level = (self.mic_level * 0.85).max(song.deck.input_level());
            match song.tick(&self.settings) {
                Ok(done) => finished = done,
                Err(e) => {
                    route_ok = false;
                    self.message = Some((true, e.to_string()));
                }
            }
            if let Some(note) = song.practice.note.take() {
                self.message = Some((false, note));
            }
            if let Some(said) = song.edits_unsaved.take() {
                self.message = Some((true, said));
            }
            if let Some(said) = song.keeping.said.take() {
                self.message = Some(said);
            }
            self.note_view.belong_to(song.history);
            // Where the score is shown, and nothing else is being said.
            let scored = !self.stage && self.lyrics.is_none() && self.range_view.is_none() && !song.singing_take();
            if song.rejudged && self.tab == Tab::Tune && scored && self.message.is_none() {
                song.rejudged_said();
                self.message = Some((false, tr("评分方式已更新，这条录音重新评了分。").into()));
            }
            if let Some(e) = song.deck.take_error() {
                // A recovery path or a failed save must remain visible.
                if route_ok && self.message.is_none() {
                    self.message = Some((true, tf!("音频设备出错：{e}", e = e)));
                }
            }
            if song.deck.is_playing() || song.is_recording() || song.preview.is_some() || song.deck.input_device().is_some() || song.key_busy() || song.building() {
                crate::frame::animate(ctx);
            }
            // The unprocessed version, for comparing, is kept only while the
            // console is on screen.
            let compare = self.pro && self.tab == Tab::Tune && !self.stage && song.take.is_some() && !song.is_recording();
            song.set_compare(compare, &self.settings);
        }
        if self.pending_route.is_some() && self.song.as_ref().is_some_and(|s| !s.key_busy()) {
            self.settle_route(route_ok);
        }
        self.audio_tab.check.poll(self.song.as_mut().map(|s| &mut s.deck));
        if self.audio_tab.check.due(ctx.input(|i| i.time)) {
            self.start_check();
        }
        if self.audio_tab.check.running() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let howls = self.song.as_ref().map_or(0, |s| s.deck.monitor_howls());
        if howls > std::mem::replace(&mut self.howls, howls) {
            self.howled = Some(ctx.input(|i| i.time));
        }
        if finished {
            self.take_finished();
        }
        if self.wait_key && self.song.as_ref().map_or(true, |s| !s.key_busy()) {
            self.wait_key = false;
            self.after_load();
        }

        let mut acts: Vec<Act> = Vec::new();
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ctx, |ui| {
            let full = ui.max_rect();
            let testing = self.range_view.is_some();
            let sharing = !testing && self.sharing.is_some();
            let editing = !testing && !sharing && self.lyrics.is_some() && self.song.is_some() && self.job.is_none();
            let on_stage = !testing && !sharing && self.stage && self.song.is_some() && self.job.is_none();
            let painter = ui.painter().clone();
            let (now, drifting) = (ctx.input(|i| i.time), self.drifting(ctx));
            self.backdrop.paint(ctx, &painter, full, now, drifting, ctx.pointer_hover_pos(), if editing || testing || sharing { 0.4 } else if on_stage { 0.55 } else { 0.0 });

            if testing {
                self.range_view_ui(ui, full);
            } else if sharing {
                self.sharing_view(ui, full);
            } else if editing {
                self.lyrics_view(ui, full);
            } else if on_stage {
                self.stage_view(ui, full, &mut acts);
            } else {
                let bar = Rect::from_min_max(full.min, pos2(full.right(), full.top() + 58.0));
                self.top_bar(ui, bar, &mut acts);
                let content = Rect::from_min_max(pos2(full.left() + 24.0, bar.bottom() + 2.0), pos2(full.right() - 24.0, full.bottom() - 22.0));
                if self.job.is_some() {
                    self.preparing_view(ui, content);
                } else {
                    match self.tab {
                        Tab::Sing => self.overview(ui, content, &mut acts),
                        Tab::Tune => self.tune_view(ui, content, &mut acts),
                        Tab::Write => self.write_page(ui, content, &mut acts),
                        Tab::Clip => self.clip_page(ui, content, ctx, &mut acts),
                        Tab::Library => self.library_view(ui, content, &mut acts),
                    }
                }
            }

            // A file held over the window.
            if self.range_view.is_none() && self.sharing.is_none() && ctx.input(|i| !i.raw.hovered_files.is_empty()) {
                painter.rect_filled(full, 0.0, Color32::from_rgba_unmultiplied(5, 11, 26, 190));
                let card = Rect::from_center_size(full.center(), vec2(420.0, 130.0));
                theme::glass(&painter, card, 26.0);
                painter.rect_stroke(card.shrink(8.0), 20.0, Stroke::new(1.5_f32, alpha(ICE, 0.6)), StrokeKind::Inside);
                let what = if self.lyrics.is_some() { tr("松开，读入这个歌词文件") } else if self.tab == Tab::Clip { tr("松开，截取这段音频") } else { tr("松开，导入这首歌") };
                painter.text(card.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, what, theme::bold(19.0), TEXT);
                painter.text(card.center() + vec2(0.0, 18.0), Align2::CENTER_CENTER, tr("音频、视频或 LRC/SRT 歌词"), theme::sans(13.0), DIM);
            }

            crate::chrome::window_buttons(ui, full);
        });

        // Space plays and pauses, Escape leaves the stage. The lyrics editor
        // handles its own keys.
        if !self.closing.prompt && self.song.is_some() && self.lyrics.is_none() && self.range_view.is_none() && !ctx.wants_keyboard_input() {
            if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
                // In the note editor Space is for the finished song.
                let editing = self.tab == Tab::Tune && self.pro && self.note_view.open && !self.stage;
                acts.push(if editing { Act::PreviewAt(self.note_view.cursor) } else if self.tab==Tab::Tune && self.pro && !self.stage { Act::Preview } else { Act::TogglePlay });
            }
            // Esc leaves the innermost state: a line being sung again, the
            // loop, then the stage. L loops the line at hand.
            if self.sharing.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
                // The settings close with Esc themselves.
                if self.practice_has_escape() && !self.show_settings {
                    acts.push(Act::Practice(crate::sing::Do::Escape));
                } else if self.stage {
                    acts.push(Act::Stage(false));
                }
            }
            if self.practice_takes_l() && !self.show_settings && self.sharing.is_none() && ctx.input(|i| i.key_pressed(egui::Key::L)) {
                acts.push(Act::Practice(crate::sing::Do::Toggle));
            }
        }
        for act in acts {
            self.apply(act, ctx);
        }
        self.monitor_menu(ctx);
        self.settings_window(ctx);
        self.ask_window(ctx);
        self.stems_window(ctx);
        self.poll_export(ctx);
        if let Some((is_error, text)) = self.message.clone() {
            let undo = self.undo_toast.as_deref() == Some(text.as_str()) && self.can_undo_notes();
            let undo_reset = self.can_undo_reset(&text);
            let key_back = !undo && !undo_reset && self.key_offer.as_deref() == Some(text.as_str()) && self.song.as_ref().map_or(false, |s| s.key_wanted != 0 && !s.is_recording());
            let action = if undo || undo_reset { Some(tr("撤销")) } else if key_back { Some(tr("改回原调")) } else { None };
            match widgets::toast(ctx, ctx.screen_rect(), is_error, &text, action) {
                widgets::Toasted::Shown => {}
                widgets::Toasted::Dismissed => self.message = None,
                widgets::Toasted::Acted => {
                    self.message = None;
                    if key_back {
                        self.key_back(ctx);
                    } else if undo_reset {
                        self.undo_reset();
                        self.apply(Act::Studio, ctx);
                    } else if self.undo_notes() {
                        self.apply(Act::Studio, ctx);
                    }
                }
            }
        } else {
            self.undo_toast = None;
            self.before_reset = None;
            self.key_offer = None;
        }

        self.close_dialog(ctx);
        self.writer.tidy(ctx);
        if self.drifting(ctx) || self.backdrop.settling() {
            // The backdrop drifts by a pixel or two a second: five frames a
            // second show it, and nobody sees the steps under that blur. The
            // glow that trails the pointer catches up at a smoother pace.
            let next = if self.backdrop.settling() { 33 } else { 200 };
            crate::frame::after(ctx, std::time::Duration::from_millis(next));
        }
        self.handle_screenshot(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.finish_sharing();
        self.stems.shutdown();
        self.close_song();
    }
}

impl App {
    /// The backdrop drifts: motion is on and the window is in front. Behind
    /// another window or minimized it holds still and costs nothing.
    fn drifting(&self, ctx: &egui::Context) -> bool {
        self.settings.motion && !crate::frame::hidden(ctx) && !crate::frame::background(ctx)
    }

    fn top_bar(&mut self, ui: &mut Ui, bar: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        // The bar is also the window's title bar: its empty parts move the
        // window, and its controls share a row with the window buttons.
        let y = bar.top() + crate::chrome::TITLE_CENTER;
        crate::chrome::title_area(ui, Rect::from_min_max(bar.min, pos2(bar.right(), bar.top() + crate::chrome::TITLE_HEIGHT)));
        painter.text(pos2(bar.left() + 30.0, y), Align2::LEFT_CENTER, "Sonatina", theme::logo(25.0), Color32::WHITE);
        let mut x = bar.left() + 178.0;
        for (tab, text) in [(Tab::Sing, tr("K 歌")), (Tab::Tune, tr("修音")), (Tab::Write, tr("作曲")), (Tab::Clip, tr("采音")), (Tab::Library, tr("曲库"))] {
            if tab==Tab::Write && ams_core::channel::is_stable() {continue;}
            let (response, width) = widgets::tab(ui, ("tab", text), pos2(x, y), text, self.tab == tab);
            if response.clicked() {
                self.tab = tab;
            }
            x += width + 30.0;
        }

        let reserved = crate::chrome::reserved_width();
        let gear = bar.right() - if reserved > 0.0 { reserved + 30.0 } else { 44.0 };
        if widgets::round(ui, "settings", pos2(gear, y), 36.0, &icons::CONSOLE, true, tr("控制台")).clicked() {
            acts.push(Act::Settings);
        }
        let credit = ams_core::channel::offline_trial() && self.tab != Tab::Write;
        let width = if credit { (gear - 30. - x - 94.).clamp(124.,230.) } else { 230. };
        let field = Rect::from_min_size(pos2(gear - 30.0 - width, y - 18.0), vec2(width, 36.0));
        if credit {
            crate::write::ace_music_link(ui, pos2(field.left() - 18., y), field.left() - 18.);
        }
        theme::well(&painter, field, 18.0);
        icons::SEARCH.stroke(&painter, pos2(field.left() + 19.0, field.center().y), 16.0, DIM, 1.5);
        let long = tr("搜索曲库");
        let hint = if widgets::text_width(&painter, long, theme::sans(13.5)) <= field.width() - 52.0 {
            long
        } else {
            tr("搜索")
        };
        let edit = egui::TextEdit::singleline(&mut self.search).hint_text(RichText::new(hint).color(FAINT)).frame(false).font(theme::sans(13.5));
        let response = ui.put(Rect::from_min_max(pos2(field.left() + 36.0, field.top() + 5.0), pos2(field.right() - 12.0, field.bottom() - 5.0)), edit);
        if response.changed() && !self.search.is_empty() {
            self.tab = Tab::Library;
        }
    }

    fn preparing_view(&mut self, ui: &mut Ui, area: Rect) {
        let Some(job) = self.job.as_ref() else { return };
        let painter = ui.painter().clone();
        let card = Rect::from_center_size(area.center() - vec2(0.0, 20.0), vec2(560.0, 300.0));
        theme::glass(&painter, card, 28.0);
        let cx = card.center().x;
        let title = widgets::elide(&painter, &tf!("正在准备《{title}》", title = job.title), theme::bold(21.0), card.width() - 60.0);
        painter.text(pos2(cx, card.top() + 52.0), Align2::CENTER_CENTER, title, theme::bold(21.0), TEXT);
        painter.text(pos2(cx, card.top() + 92.0), Align2::CENTER_CENTER, &job.stage, theme::sans(15.0), DIM);
        let track = Rect::from_center_size(pos2(cx, card.top() + 136.0), vec2(card.width() - 120.0, 6.0));
        painter.rect_filled(track, 3.0, white(24));
        let mut detail = tf!("已用时 {n} 秒", n = job.started.elapsed().as_secs());
        match job.progress {
            Some((done, total)) if total > 0 => {
                // Real progress: model segments finished out of all segments.
                let filled = Rect::from_min_max(track.min, pos2(track.left() + track.width() * done as f32 / total as f32, track.bottom()));
                painter.rect_filled(filled, 3.0, ICE);
                detail = tf!("第 {done} / {total} 段 · {detail}", done = done, total = total, detail = detail);
                // Estimate from the measured pace of the segments so far.
                if let (Some(since), true) = (job.separating_since, done >= 2 && done < total) {
                    let per_segment = since.elapsed().as_secs_f64() / (done - 1) as f64;
                    detail = tf!("{detail} · 预计还需约 {n} 秒", detail = detail, n = format!("{:.0}", per_segment * (total - done) as f64));
                }
            }
            _ => {
                // No measurable progress in this step: a moving mark, not a
                // made-up percentage.
                let t = (ui.ctx().input(|i| i.time) * 0.6).fract() as f32;
                let x = track.left() + (track.width() - 70.0) * t;
                painter.rect_filled(Rect::from_min_max(pos2(x, track.top()), pos2(x + 70.0, track.bottom())), 3.0, alpha(ICE, 0.7));
                crate::frame::animate(ui.ctx());
            }
        }
        painter.text(pos2(cx, card.top() + 168.0), Align2::CENTER_CENTER, detail, theme::sans(13.0), DIM);
        let width = widgets::pill_width(&painter, tr("取消"), false, 36.0);
        if widgets::pill(ui, "cancel-job", pos2(cx - width / 2.0, card.top() + 218.0), 36.0, None, tr("取消"), Pill::Frost, true).0.clicked() {
            job.cancel.store(true, Relaxed);
        }
        painter.text(pos2(cx, card.top() + 262.0), Align2::CENTER_CENTER, tr("取消后已完成的部分会保留，下次打开时接着做。"), theme::sans(12.0), FAINT);
    }

    fn library_view(&mut self, ui: &mut Ui, area: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        theme::glass(&painter, area, 26.0);
        let inner = area.shrink(26.0);
        let title = painter.text(inner.left_top(), Align2::LEFT_TOP, tr("曲库"), theme::bold(22.0), TEXT);
        let count = painter.text(pos2(title.right() + 12.0, inner.top() + 9.0), Align2::LEFT_TOP, tf!("{len} 首", len = self.library.len()), theme::sans(13.0), DIM);

        let row_y = inner.top() + 14.0;
        let paired=ams_core::channel::is_stable();
        let label=if paired {tr("导入分轨")} else {tr("导入歌曲")};
        let import_width = widgets::pill_width(&painter, label, true, 36.0);
        let import = widgets::pill(ui, "lib-import", pos2(inner.right() - import_width, row_y), 36.0, Some(&icons::PLUS), label, Pill::Solid, self.job.is_none()).0;
        let hint=if paired { tr("分别选择同一起点的独立人声和伴奏，无需分离模型。") } else { tr("支持 MP3、WAV、FLAC、M4A、OGG、MP4、MKV 等音频和视频；也可以直接把文件拖进窗口。请只导入你有权使用的歌曲。") };
        if import.on_hover_text(hint).clicked() {
            acts.push(Act::PickSong);
        }
        let mut x = (inner.left() + 150.0).max(count.right() + 16.0);
        for (filter, text) in [(Filter::All, tr("全部")), (Filter::Favourites, tr("收藏")), (Filter::Recorded, tr("已录制")), (Filter::Suits, tr("音域匹配")), (Filter::Works, tr("作品"))] {
            let style = if self.filter == filter { Pill::On } else { Pill::Frost };
            let (response, width) = widgets::pill(ui, ("filter", text), pos2(x, row_y), 30.0, None, text, style, true);
            if response.clicked() {
                self.filter = filter;
            }
            x += width + 8.0;
        }
        let mut import_width=import_width;
        if !paired {
            let label=tr("导入分轨");
            let room=inner.right()-import_width-x-12.;
            let label=if widgets::pill_width(&painter,label,false,32.)<=room {label} else {"⇈"};
            let width=widgets::pill_width(&painter,label,false,32.);
            if room>=width {
                import_width+=width+8.;
                if widgets::pill(ui,"lib-pair",pos2(inner.right()-import_width,row_y),32.,None,label,Pill::Frost,self.job.is_none())
                    .0.on_hover_text(tr("分别选择同一起点的独立人声和伴奏，无需分离模型。")).clicked(){
                    acts.push(Act::PickPair);
                }
            }
        }
        if let Some(problem) = self.env.blocking_problem().filter(|_|!paired && inner.right()-import_width-x>65.) {
            // Never cut short: a sentence too long for the row takes two lines.
            let galley = widgets::wrap(&painter, &problem, theme::sans(12.5), WARN, inner.right() - import_width - x - 30.0);
            let shown = Rect::from_min_size(pos2(x + 12.0, row_y - galley.size().y / 2.0), galley.size());
            painter.galley(shown.min, galley, WARN);
            if let Some(detail) = self.env.blocking_detail() {
                ui.interact(shown, ui.id().with("lib-problem"), egui::Sense::hover()).on_hover_text(detail);
            }
        }

        let needle = self.search.trim().to_lowercase();
        if self.filter == Filter::Works {
            return self.works_list(ui, inner, &needle);
        }
        let ctx = ui.ctx().clone();
        let ranges = self.library_ranges(&ctx);
        let user = self.user_range();
        let mut shown: Vec<usize> = (0..self.library.len())
            .filter(|i| {
                let item = &self.library[*i];
                (needle.is_empty() || item.name.to_lowercase().contains(&needle))
                    && match self.filter {
                        Filter::All => true,
                        Filter::Favourites => self.settings.favourites.contains(&item.key),
                        Filter::Recorded => item.has_take,
                        Filter::Suits => ranges[*i].suits(),
                        Filter::Works => false,
                    }
            })
            .collect();
        if self.filter == Filter::Suits {
            shown.sort_by_key(|i| ranges[*i].order());
        }

        let strip = Rect::from_min_max(pos2(inner.left(), inner.top() + 46.0), pos2(inner.right(), inner.top() + 86.0));
        let label = tr("附近分享");
        let width = widgets::pill_width(&painter, label, true, 40.0);
        let share = widgets::pill(ui, "lib-share", pos2(strip.right() - width, strip.center().y), 40.0, Some(&share::NEARBY), label, Pill::Frost, true).0;
        if share.on_hover_text(tr("与同一局域网中的电脑或手机互传歌曲。")).clicked() {
            acts.push(Act::Share(None));
        }
        self.library_strip(ui, strip.with_max_x(strip.right() - width - 10.0), acts);
        let list = Rect::from_min_max(pos2(inner.left(), strip.bottom() + 8.0), inner.max);
        if shown.is_empty() {
            let text = if self.library.is_empty() {
                tr("这里还没有歌曲。").to_string()
            } else if !needle.is_empty() {
                tf!("没有名字里带「{trim}」的歌。", trim = self.search.trim())
            } else if self.filter == Filter::Suits {
                self.suits_empty().to_string()
            } else {
                tr("这个分类下还没有歌曲。").to_string()
            };
            painter.text(list.center(), Align2::CENTER_CENTER, text, theme::sans(15.0), DIM);
            return;
        }

        let mut open = None;
        let open_root = self.song.as_ref().map(|s| s.dir.root.clone());
        let mut ui = child(ui, list, "library-list");
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut ui, |ui| {
            for index in shown {
                let item = &self.library[index];
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, 58.0), egui::Sense::hover());
                let painter = ui.painter().clone();
                let hovered = ui.rect_contains_pointer(row);
                let is_open = open_root.as_ref() == Some(&item.root);
                painter.rect_filled(row.shrink2(vec2(0.0, 3.0)), 16.0, white(if hovered { 22 } else if is_open { 16 } else { 9 }));
                let y = row.center().y;

                let favourite = self.settings.favourites.contains(&item.key);
                let heart = pos2(row.left() + 28.0, y);
                let response = widgets::click(ui, Rect::from_center_size(heart, vec2(34.0, 34.0)), ("fav", &item.key), true);
                if favourite {
                    icons::HEART.fill(&painter, heart, 19.0, PEACH);
                } else {
                    icons::HEART.stroke(&painter, heart, 19.0, alpha(TEXT, if response.hovered() { 0.9 } else { 0.42 }), 1.5);
                }
                if response.on_hover_text(if favourite { tr("取消收藏") } else { tr("收藏") }).clicked() {
                    if favourite {
                        self.settings.favourites.retain(|k| k != &item.key);
                    } else {
                        self.settings.favourites.push(item.key.clone());
                    }
                    self.settings.save(&self.env.library);
                }

                let font = theme::words_of(15.5, &item.name);
                let name = widgets::elide(&painter, &item.name, font.clone(), row.width() - 482.0 - range_view::RANGE_COLUMN);
                painter.text(pos2(row.left() + 58.0, y), Align2::LEFT_CENTER, name, font, TEXT);
                let (state, colour) = match (is_open, item.ready, item.has_take) {
                    (true, _, _) => (tr("正在唱"), ICE),
                    (_, true, true) => (tr("有演唱录音"), PEACH),
                    (_, true, false) => (tr("可以演唱"), DIM),
                    (_, false, _) => (tr("尚未准备完成"), WARN),
                };
                painter.text(pos2(row.right() - 366.0, y), Align2::LEFT_CENTER, state, theme::sans(12.5), colour);
                let cell = Rect::from_min_max(pos2(row.right() - 382.0 - range_view::RANGE_COLUMN, row.top()), pos2(row.right() - 382.0, row.bottom()));
                range_view::range_cell(ui, &painter, cell, &item.key, &ranges[index], user.as_ref());

                let mut x = row.right() - 14.0;
                {
                    x -= 17.0;
                    if widgets::glyph(ui, ("del", &item.key), pos2(x, y), 18.0, &icons::TRASH, false, !is_open, DIM, if is_open { tr("正在唱的歌不能删除") } else { tr("删除这首歌") }).clicked() {
                        self.ask = Some(Ask::DeleteSong { root: item.root.clone(), key: item.key.clone(), name: item.name.clone() });
                    }
                    x -= 36.0;
                    self.stems.key(ui, ("song-stems", &item.key), pos2(x, y), 18.0, true, item.ready, || stems::Request::song(&item.root, &item.name, &Works::folder(&self.env.library)));
                    x -= 36.0;
                    if widgets::glyph(ui, ("song-share", &item.key), pos2(x, y), 18.0, &share::NEARBY, false, true, DIM, tr("附近分享")).clicked() {
                        acts.push(Act::Share(Some(item.root.clone())));
                    }
                    let w = widgets::pill_width(&painter, tr("打开"), false, 30.0);
                    x -= 26.0 + w;
                    if !is_open && widgets::pill(ui, ("open", &item.key), pos2(x, y), 30.0, None, tr("打开"), Pill::Frost, true).0.clicked() {
                        open = Some(item.root.clone());
                    }
                }
            }
        });
        if let Some(root) = open {
            acts.push(Act::Open(root));
        }
    }

    /// The finished files the app has written, playable in place.
    fn works_list(&mut self, ui: &mut Ui, inner: Rect, needle: &str) {
        let painter = ui.painter().clone();
        let list = Rect::from_min_max(pos2(inner.left(), inner.top() + 56.0), inner.max);
        let shown: Vec<usize> = (0..self.works.items.len()).filter(|i| needle.is_empty() || self.works.items[*i].title().to_lowercase().contains(needle)).collect();
        if shown.is_empty() {
            let text = if self.works.items.is_empty() { tr("还没有导出过作品。") } else { tr("没有找到这个名字的作品。") };
            painter.text(list.center(), Align2::CENTER_CENTER, text, theme::sans(15.0), DIM);
            return;
        }
        let mut toggle = None;
        let mut remove = None;
        let mut seek = None;
        let mut ui = child(ui, list, "works-list");
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut ui, |ui| {
            for index in shown {
                let work = &self.works.items[index];
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width() - 10.0, 58.0), egui::Sense::hover());
                let painter = ui.painter().clone();
                let playing = self.player.as_ref().filter(|p| p.path == work.path);
                // Asked of the disk every two seconds, not on every frame:
                // a sleeping or network drive would stall the whole list.
                let now = ui.input(|i| i.time);
                let exists = ui.ctx().memory_mut(|m| {
                    let seen = m.data.get_temp_mut_or_default::<std::collections::HashMap<PathBuf, (bool, f64)>>(egui::Id::new("works-exist"));
                    match seen.get(&work.path) {
                        Some((there, at)) if now - at < 2.0 => *there,
                        _ => {
                            let there = work.path.exists();
                            seen.insert(work.path.clone(), (there, now));
                            there
                        }
                    }
                });
                painter.rect_filled(row.shrink2(vec2(0.0, 3.0)), 16.0, white(if ui.rect_contains_pointer(row) { 22 } else if playing.is_some() { 16 } else { 9 }));
                let y = row.center().y;
                let icon = if playing.is_some() { &icons::PAUSE } else { &icons::PLAY };
                if widgets::glyph(ui, ("work-play", index), pos2(row.left() + 28.0, y), 18.0, icon, true, exists, Color32::WHITE, if playing.is_some() { tr("停止") } else { tr("在这里播放") }).clicked() {
                    toggle = Some(work.path.clone());
                }
                let title = widgets::elide(&painter, &work.title(), theme::sans(15.5), row.width() * 0.42);
                painter.text(pos2(row.left() + 58.0, y - if playing.is_some() { 8.0 } else { 0.0 }), Align2::LEFT_CENTER, title, theme::sans(15.5), if exists { TEXT } else { FAINT });
                if let Some(player) = playing {
                    let (now, total) = (player.deck.position_secs(), player.deck.duration_secs().max(0.1));
                    let line = Rect::from_min_max(pos2(row.left() + 58.0, y + 12.0), pos2(row.left() + 58.0 + row.width() * 0.36, y + 16.0));
                    if let Some(fraction) = widgets::scrub(ui, ("work-scrub", index), line, (now / total) as f32, true) {
                        seek = Some(fraction as f64 * total);
                    }
                    painter.text(pos2(line.right() + 10.0, y + 14.0), Align2::LEFT_CENTER, format!("{} / {}", clock(now), clock(total)), theme::sans(11.5), DIM);
                }
                let meta = if exists { format!("{} · {} · {}", work.format, clock(work.secs), work.made) } else { tr("文件已被移动或删除").to_string() };
                let meta_rect = painter.text(pos2(row.right() - 142.0, y), Align2::RIGHT_CENTER, meta, theme::sans(12.5), if exists { DIM } else { WARN });
                if work.ai {
                    let badge = tr("AI 生成");
                    let w = widgets::text_width(&painter, badge, theme::sans(11.5)) + 16.0;
                    let r = Rect::from_center_size(pos2(meta_rect.left() - 12.0 - w / 2.0, y), vec2(w, 20.0));
                    painter.rect_filled(r, 10.0, alpha(PEACH, 0.16));
                    painter.text(r.center(), Align2::CENTER_CENTER, badge, theme::sans(11.5), PEACH);
                }
                let parent = work.path.parent().map_or_else(|| Works::folder(&self.env.library), |p| p.to_path_buf());
                self.stems.key(ui, ("work-stems", index), pos2(row.right() - 106.0, y), 18.0, exists, false, || stems::Request::file(&work.path, &work.title(), &parent, work.secs));
                if widgets::glyph(ui, ("work-reveal", index), pos2(row.right() - 68.0, y), 18.0, &icons::FOLDER, false, exists, DIM, tr("在文件夹中显示")).clicked() {
                    works::reveal(&work.path);
                }
                if widgets::glyph(ui, ("work-remove", index), pos2(row.right() - 30.0, y), 16.0, &icons::CLOSE, false, true, DIM, tr("从列表移除（不删除文件）")).clicked() {
                    remove = Some(index);
                }
            }
        });
        if let (Some(secs), Some(player)) = (seek, &self.player) {
            player.deck.seek(secs);
        }
        if let Some(path) = toggle {
            self.toggle_work(&path);
        }
        if let Some(index) = remove {
            let work = self.works.items.remove(index);
            if self.player.as_ref().map_or(false, |p| p.path == work.path) {
                self.player = None;
            }
            self.works.save(&self.env.library);
        }
    }

    fn clip_page(&mut self, ui: &mut Ui, area: Rect, ctx: &egui::Context, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        theme::glass(&painter, area, 26.0);
        let inner = area.shrink(28.0);
        let Some(clip) = self.clip.as_mut() else {
            let c = inner.center();
            icons::CUT.stroke(&painter, c - vec2(0.0, 76.0), 40.0, ICE, 1.6);
            painter.text(c - vec2(0.0, 24.0), Align2::CENTER_CENTER, tr("采音 · 截取音频"), theme::bold(24.0), TEXT);
            let width = widgets::pill_width(&painter, tr("选择视频或音频"), true, 42.0);
            if widgets::pill(ui, "clip-pick", pos2(c.x - width / 2.0, c.y + 36.0), 42.0, Some(&icons::FOLDER), tr("选择视频或音频"), Pill::Solid, true).0.on_hover_text(tr("也可以把文件直接拖进这个窗口")).clicked() {
                acts.push(Act::PickClip);
            }
            if self.env.model.is_err() || self.env.runtime.is_err() {
                let galley = widgets::wrap(&painter, tr("没有安装分离模型：现在只能原样截取，不能单独留下配乐或人声。"), theme::sans(12.5), WARN, inner.width() - 40.0);
                painter.galley(pos2(c.x - galley.size().x / 2.0, c.y + 80.0), galley, WARN);
            }
            return;
        };
        if widgets::round(ui, "clip-close", pos2(inner.right() - 18.0, inner.top() + 18.0), 36.0, &icons::CLOSE, true, tr("换一个文件")).clicked() {
            self.clip = None;
            return;
        }
        let model = if self.env.runtime.is_ok() { self.env.model.as_ref().ok() } else { None };
        // Settings scroll; the keys stay in a strip along the bottom.
        let strip = Rect::from_min_max(pos2(inner.left(), inner.bottom() - 44.0), inner.max);
        let mut body = child(ui, Rect::from_min_max(inner.min, pos2(inner.right() - 50.0, strip.top() - 12.0)), "clip");
        let mut action = ClipAction::None;
        let format_before = self.settings.export_format.clone();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
            action = clip.ui(ui, &mut self.settings.export_format, self.env.ffmpeg.is_some(), model);
        });
        if self.settings.export_format != format_before {
            self.settings.save(&self.env.library);
        }
        let pressed = clip.actions(ui, strip, &self.env.library, &self.settings.export_format, self.env.ffmpeg.is_some(), model);
        if !matches!(pressed, ClipAction::None) {
            action = pressed;
        }
        match action {
            ClipAction::None => {}
            ClipAction::Saved(path, format, secs, text) => {
                self.add_work(path, &format, secs);
                self.info(text);
            }
            ClipAction::Error(text) => self.error(text),
            ClipAction::Sing(file) => {
                self.clip = None;
                self.import_song(file, ctx);
            }
        }
    }
}
