//! Cutting a piece of audio out of an audio or video file.

use crate::lang::tr;
use ams_core::{AudioBuffer, Result};
use ams_dsp::{to_stereo, StreamResampler};
use ams_engine::{Deck, DeckTrack};
use ams_infer::{Device, ModelPackage};
use ams_media::{apply_fades, extract_clip, MediaReader};
use crate::app::FORMATS;
use ams_sing::session::{export_as, ExportFormat, ExportSpec};
use crate::icons;
use crate::theme::{self, white, FAINT, ICE, TEXT, WARN};
use crate::widgets::{self, Pill};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Rect, RichText, Sense, Stroke, Vec2};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

const SELECTION: Color32 = Color32::from_rgb(255, 184, 166);
const WAVE: Color32 = Color32::from_rgb(143, 211, 244);
const DIM: Color32 = Color32::from_rgb(150, 154, 166);

struct Overview {
    codec: String,
    sample_rate: u32,
    channels: u16,
    duration: f64,
    timing_exact: bool,
    decode_errors: u64,
    /// (min, max) of the mono mix per column, left to right.
    columns: Vec<(f32, f32)>,
}

fn load_overview(path: &Path) -> Result<Overview> {
    let mut reader = MediaReader::open(path)?;
    let info = reader.info().clone();
    let timing_exact = reader.timing_exact();
    let channels = info.channels as usize;
    // One (min, max) pair per 1024 frames keeps hours of audio small.
    let mut blocks: Vec<(f32, f32)> = Vec::new();
    let (mut lo, mut hi, mut fill, mut frames) = (f32::MAX, f32::MIN, 0usize, 0u64);
    while let Some(chunk) = reader.next_chunk()? {
        for frame in chunk.chunks_exact(channels) {
            let mono = frame.iter().sum::<f32>() / channels as f32;
            lo = lo.min(mono);
            hi = hi.max(mono);
            fill += 1;
            if fill == 1024 {
                blocks.push((lo, hi));
                (lo, hi, fill) = (f32::MAX, f32::MIN, 0);
            }
        }
        frames += (chunk.len() / channels) as u64;
    }
    if fill > 0 {
        blocks.push((lo, hi));
    }
    let per_column = blocks.len().div_ceil(1400).max(1);
    let columns = blocks
        .chunks(per_column)
        .map(|c| c.iter().fold((f32::MAX, f32::MIN), |(l, h), (a, b)| (l.min(*a), h.max(*b))))
        .collect();
    Ok(Overview {
        codec: info.codec,
        sample_rate: info.sample_rate,
        channels: info.channels,
        duration: frames as f64 / info.sample_rate as f64,
        timing_exact,
        decode_errors: reader.decode_errors(),
        columns,
    })
}

pub fn clock(secs: f64) -> String {
    let secs = secs.max(0.0);
    format!("{}:{:04.1}", (secs / 60.0) as u64, secs % 60.0)
}

/// What the view asks the app to do next.
pub enum ClipAction {
    None,
    /// A file was written: (path, what it was written as, seconds, message).
    Saved(PathBuf, String, f64, String),
    Error(String),
    /// Take this exported clip to karaoke.
    Sing(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    All,
    Music,
    Vocals,
}

enum ExportEvent {
    Progress(usize, usize),
    Done(PathBuf, String, f64, String),
    Failed(String),
}

pub struct ClipView {
    part: Part,
    exporting: Option<(Receiver<ExportEvent>, Option<(usize, usize)>)>,
    path: PathBuf,
    name: String,
    loading: Option<Receiver<std::result::Result<Overview, String>>>,
    overview: Option<Overview>,
    failed: Option<String>,
    start: f64,
    end: f64,
    fade_in: f64,
    fade_out: f64,
    preview: Option<Deck>,
}

impl ClipView {
    pub(crate) fn exporting(&self) -> bool { self.exporting.is_some() }

    pub fn open(path: PathBuf, ctx: &egui::Context) -> Self {
        let (tx, rx) = channel();
        let (source, ctx) = (path.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(load_overview(&source).map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        ClipView { part: Part::All, exporting: None, path, name, loading: Some(rx), overview: None, failed: None, start: 0.0, end: 0.0, fade_in: 0.0, fade_out: 0.0, preview: None }
    }


    /// Select a range (used by the command-line self-check).
    pub fn select(&mut self, start: f64, end: f64) {
        if let Some(o) = &self.overview {
            self.start = start.clamp(0.0, o.duration);
            self.end = end.clamp(self.start, o.duration);
        }
    }

    pub fn ready(&self) -> bool {
        self.overview.is_some() || self.failed.is_some()
    }

    /// Stop the selection being heard (another page needs quiet).
    pub fn stop_preview(&mut self) {
        self.preview = None;
    }

    fn cut(&self) -> Result<AudioBuffer> {
        let mut clip = extract_clip(&self.path, self.start, Some(self.end))?;
        apply_fades(&mut clip, self.fade_in, self.fade_out);
        Ok(clip)
    }

    fn play(&mut self) -> Result<()> {
        let clip = self.cut()?;
        let (rate, _) = Deck::output_format()?;
        let mut stereo = Vec::with_capacity(clip.frames() * 2);
        to_stereo(&clip.samples, clip.channels, &mut stereo);
        if clip.sample_rate != rate {
            let mut rs = StreamResampler::new(clip.sample_rate, rate, 2)?;
            let mut out = Vec::new();
            rs.push(&stereo, &mut out)?;
            rs.finish(&mut out)?;
            stereo = out;
        }
        let deck = Deck::open(vec![DeckTrack { name: tr("片段").into(), samples: Arc::new(stereo), gain: 1.0 }], rate)?;
        deck.play();
        self.preview = Some(deck);
        Ok(())
    }

    /// Export the selection. Returns the clip's length in seconds.
    pub fn export(&self, out: &Path, spec: ExportSpec) -> Result<f64> {
        let clip = self.cut()?;
        export_as(&clip, out, spec)?;
        Ok(clip.duration_secs())
    }

    /// Export only the music or only the voices of the selection: cut,
    /// separate, fade, write. Runs off the UI thread and reports progress.
    fn export_part(&mut self, out: PathBuf, spec: ExportSpec, label: String, keep: ams_stems::Keep, package: ModelPackage, ctx: egui::Context) {
        let (tx, rx) = channel();
        let (path, start, end, fade_in, fade_out) = (self.path.clone(), self.start, self.end, self.fade_in, self.fade_out);
        // Counted from now to the end, so no other separation starts meanwhile.
        let separating = ams_stems::Separating::begin();
        std::thread::spawn(move || {
            let _separating = separating;
            let run = || -> Result<(f64, String)> {
                let clip = extract_clip(&path, start, Some(end))?;
                let (mut part, report) = ams_stems::keep_part(&clip, &package, Device::Cpu, 0, keep, |p| {
                    let _ = tx.send(ExportEvent::Progress(p.done, p.total));
                    ctx.request_repaint();
                    true
                })?;
                apply_fades(&mut part, fade_in, fade_out);
                export_as(&part, &out, spec)?;
                let (file, length, took) = (out.display().to_string(), clock(part.duration_secs()), format!("{:.0}", report.compute_secs));
                let text = if keep == ams_stems::Keep::Music {
                    tf!("已导出配乐到 {file}（{length}，分离用时 {took} 秒）。这是模型估计的结果，被去掉的声音可能有轻微残留。", file = file, length = length, took = took)
                } else {
                    tf!("已导出人声到 {file}（{length}，分离用时 {took} 秒）。这是模型估计的结果，被去掉的声音可能有轻微残留。", file = file, length = length, took = took)
                };
                Ok((part.duration_secs(), text))
            };
            let _ = tx.send(match run() {
                Ok((secs, text)) => ExportEvent::Done(out.clone(), label, secs, text),
                Err(e) => ExportEvent::Failed(tf!("导出失败：{e}", e = crate::jobs::plain(&e))),
            });
            ctx.request_repaint();
        });
        self.exporting = Some((rx, None));
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, format_key: &mut String, ffmpeg: bool, model: Option<&ModelPackage>) -> ClipAction {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(Ok(overview)) => {
                    self.end = overview.duration;
                    self.overview = Some(overview);
                    self.loading = None;
                }
                Ok(Err(e)) => {
                    self.failed = Some(e);
                    self.loading = None;
                }
                Err(_) => {}
            }
        }
        if self.preview.as_ref().map_or(false, |p| p.ended()) {
            self.preview = None;
        }
        let mut action = ClipAction::None;
        if let Some((rx, progress)) = self.exporting.as_mut() {
            let mut finished = None;
            for event in rx.try_iter() {
                match event {
                    ExportEvent::Progress(done, total) => *progress = Some((done, total)),
                    ExportEvent::Done(path, label, secs, text) => finished = Some(ClipAction::Saved(path, label, secs, text)),
                    ExportEvent::Failed(text) => finished = Some(ClipAction::Error(text)),
                }
            }
            if let Some(result) = finished {
                self.exporting = None;
                action = result;
            }
        }
        ui.add_space(10.0);
        ui.label(RichText::new(&self.name).size(22.0).strong());
        if let Some(e) = &self.failed {
            ui.colored_label(Color32::from_rgb(235, 100, 100), tf!("无法读取这个文件：{e}", e = e));
            return action;
        }
        let Some(o) = &self.overview else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr("正在读取音频…"));
            });
            return action;
        };
        let duration = o.duration;
        ui.label(
            RichText::new(tf!("{codec} · {sample_rate} Hz · {channels} 声道 · 时长 {n}", codec = o.codec, sample_rate = o.sample_rate, channels = o.channels, n = clock(duration))).color(DIM),
        );
        if !o.timing_exact {
            ui.colored_label(Color32::from_rgb(240, 170, 80), tr("这个文件的时间轴可能有几十毫秒的偏差（安装 FFmpeg 后可精确定位）。"));
        }
        if o.decode_errors > 0 {
            ui.colored_label(Color32::from_rgb(240, 170, 80), tf!("文件有 {decode_errors} 处损坏，已跳过。", decode_errors = o.decode_errors));
        }

        // Waveform with the selection.
        let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 200.0), Sense::click_and_drag());
        let response = response.on_hover_text(tr("在波形上点击或拖动来移动最近的一条边界线；也可以在下面直接输入时间（秒）。截取不会改动原文件。"));
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 16.0, Color32::from_rgba_unmultiplied(6, 10, 24, 150));
        let x_of = |t: f64| rect.left() + (t / duration.max(1e-9)) as f32 * rect.width();
        painter.rect_filled(Rect::from_min_max(pos2(x_of(self.start), rect.top()), pos2(x_of(self.end), rect.bottom())), 0.0, SELECTION.gamma_multiply(0.28));
        let mid = rect.center().y;
        let scale = o.columns.iter().fold(0.05f32, |m, (l, h)| m.max(l.abs()).max(h.abs()));
        let half = rect.height() * 0.46;
        let step = rect.width() / o.columns.len().max(1) as f32;
        for (i, (lo, hi)) in o.columns.iter().enumerate() {
            let x = rect.left() + (i as f32 + 0.5) * step;
            let t = (i as f64 + 0.5) / o.columns.len() as f64 * duration;
            let colour = if t >= self.start && t <= self.end { SELECTION } else { WAVE.gamma_multiply(0.6) };
            painter.line_segment([pos2(x, mid - hi / scale * half), pos2(x, mid - lo / scale * half + 1.0)], Stroke::new(step.max(1.0), colour));
        }
        for t in [self.start, self.end] {
            painter.line_segment([pos2(x_of(t), rect.top()), pos2(x_of(t), rect.bottom())], Stroke::new(2.0_f32, Color32::WHITE));
        }
        if let Some(pos) = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked()) {
            let t = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) as f64 * duration;
            // Move whichever end is nearer to the pointer.
            if (t - self.start).abs() <= (t - self.end).abs() {
                self.start = t.min(self.end - 0.05).max(0.0);
            } else {
                self.end = t.max(self.start + 0.05).min(duration);
            }
            self.preview = None;
        }
        ui.add_space(12.0);
        let width = ui.available_width() - 8.0;
        let heading = |ui: &mut egui::Ui, text: &str| {
            ui.add_space(12.0);
            let r = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover()).0;
            ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, text, theme::sans(13.5), TEXT);
        };
        let note = |ui: &mut egui::Ui, text: &str, colour: Color32| {
            let galley = widgets::wrap(ui.painter(), text, theme::sans(12.0), colour, width);
            let r = ui.allocate_exact_size(vec2(width, galley.size().y + 4.0), Sense::hover()).0;
            ui.painter().galley(r.min + vec2(0.0, 2.0), galley, colour);
        };

        // Where the selection starts and ends, to type exactly.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(RichText::new(tr("起点")).color(TEXT));
            ui.add(egui::DragValue::new(&mut self.start).speed(0.05).range(0.0..=(self.end - 0.05).max(0.0)).fixed_decimals(2).suffix(tr(" 秒")));
            ui.label(RichText::new(clock(self.start)).color(DIM));
            ui.add_space(18.0);
            ui.label(RichText::new(tr("终点")).color(TEXT));
            ui.add(egui::DragValue::new(&mut self.end).speed(0.05).range((self.start + 0.05)..=duration).fixed_decimals(2).suffix(tr(" 秒")));
            ui.label(RichText::new(clock(self.end)).color(DIM));
            ui.add_space(18.0);
            ui.label(RichText::new(tf!("已选 {n}", n = clock(self.end - self.start))).font(theme::bold(16.0)).color(Color32::WHITE));
        });

        // Fades, side by side.
        ui.add_space(8.0);
        let r = ui.allocate_exact_size(vec2(width, 52.0), Sense::hover()).0;
        let half = (width - 28.0) / 2.0;
        let seconds = |v: f32| format!("{v:.1}{}", tr(" 秒"));
        let mut fade_in = self.fade_in as f32;
        let shown = seconds(fade_in);
        if widgets::setting(ui, "fade-in", Rect::from_min_size(r.min, vec2(half, 52.0)), tr("淡入"), &mut fade_in, 0.0..=10.0, 0.1, 0.0, &shown, "").changed {
            self.fade_in = fade_in as f64;
            self.preview = None;
        }
        let mut fade_out = self.fade_out as f32;
        let shown = seconds(fade_out);
        if widgets::setting(ui, "fade-out", Rect::from_min_size(r.min + vec2(half + 28.0, 0.0), vec2(half, 52.0)), tr("淡出"), &mut fade_out, 0.0..=10.0, 0.1, 0.0, &shown, "").changed {
            self.fade_out = fade_out as f64;
            self.preview = None;
        }

        // What to keep.
        heading(ui, tr("保留"));
        let parts = [Part::All, Part::Music, Part::Vocals];
        let labels = [tr("全部声音"), tr("只要配乐"), tr("只要人声")];
        let selected = parts.iter().position(|p| *p == self.part).unwrap_or(0);
        let height = widgets::chips_height(ui.painter(), width, &labels);
        let r = ui.allocate_exact_size(vec2(width, height + 4.0), Sense::hover()).0;
        if let (Some(i), _) = widgets::chips(ui, "clip-part", r.min + vec2(0.0, 2.0), width, &labels, selected) {
            // Without the separation model only the whole sound can be cut.
            if model.is_some() || parts[i] == Part::All {
                self.part = parts[i];
            }
        }
        ui.add_space(2.0);
        if model.is_none() {
            note(ui, tr("（分离配乐/人声需要安装分离模型）"), WARN);
        } else if self.part != Part::All {
            note(ui, tr("导出时用分离模型处理，大约需要片段时长的四分之一；掌声、环境声会留在配乐里。试听播放的仍是全部声音。"), FAINT);
        }

        // Format.
        heading(ui, tr("导出格式"));
        widgets::format_choice(ui, "clip-format", width, format_key);
        let spec = FORMATS.iter().find(|f| f.0 == format_key.as_str()).unwrap_or(&FORMATS[0]).2;
        if spec.needs_ffmpeg() && !ffmpeg {
            note(ui, tr("这个格式需要 FFmpeg"), WARN);
        }

        // Separation in progress.
        if let Some((_, progress)) = &self.exporting {
            ui.add_space(10.0);
            let r = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover()).0;
            let painter = ui.painter();
            let text = match progress {
                Some((done, total)) if *total > 0 => tf!("正在分离 · 第 {done} / {total} 段", done = done, total = total),
                _ => tr("正在读取并分离…").to_string(),
            };
            painter.text(r.left_top(), Align2::LEFT_TOP, text, theme::sans(12.5), TEXT);
            let track = Rect::from_min_max(pos2(r.left(), r.bottom() - 6.0), pos2(r.right(), r.bottom() - 2.0));
            painter.rect_filled(track, 2.0, white(26));
            if let Some((done, total)) = progress.filter(|(_, total)| *total > 0) {
                let fill = Rect::from_min_max(track.min, pos2(track.left() + track.width() * done as f32 / total as f32, track.bottom()));
                painter.rect_filled(fill, 2.0, ICE);
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }

        if self.preview.is_some() {
            crate::frame::animate(ui.ctx());
        }
        action
    }
    /// The keys under the page, kept in view however far the settings above
    /// are scrolled: preview, export (the main one), take it to karaoke.
    /// `rect` is the strip they go in.
    pub fn actions(&mut self, ui: &egui::Ui, rect: Rect, library: &Path, format_key: &str, ffmpeg: bool, model: Option<&ModelPackage>) -> ClipAction {
        let mut action = ClipAction::None;
        if self.overview.is_none() {
            return action;
        }
        let current = FORMATS.iter().find(|f| f.0 == format_key).unwrap_or(&FORMATS[0]);
        let (label, spec) = (current.1, current.2);
        let format = spec.format;
        let blocked = spec.needs_ffmpeg() && !ffmpeg;
        let previewing = self.preview.is_some();
        let y = rect.center().y;
        let painter = ui.painter().clone();
        let preview_text = if previewing { tr("停止试听") } else { tr("试听选区") };
        let (preview, width) = widgets::pill(ui, "clip-preview", pos2(rect.left(), y), 40.0, Some(if previewing { &icons::STOP } else { &icons::PLAY }), preview_text, Pill::Frost, true);
        let mut x = rect.left() + width + 10.0;
        let (export, width) = widgets::pill(ui, "clip-export", pos2(x, y), 40.0, Some(&icons::SHARE), tr("导出片段"), Pill::Solid, !blocked && self.exporting.is_none());
        x += width + 10.0;
        let sing_text = tr("拿这一段去 K 歌");
        let sing_tip = tr("把选中的片段存进歌曲库，并像导入一首歌那样准备它。");
        // When the three do not fit, the last one keeps only its icon.
        let sing = if x + widgets::pill_width(&painter, sing_text, true, 40.0) <= rect.right() {
            widgets::pill(ui, "clip-sing", pos2(x, y), 40.0, Some(&icons::MIC), sing_text, Pill::Ghost, true).0.on_hover_text(sing_tip)
        } else {
            widgets::round(ui, "clip-sing", pos2(x + 20.0, y), 40.0, &icons::MIC, true, &format!("{sing_text}
{sing_tip}"))
        };
        if preview.clicked() {
            if previewing {
                self.preview = None;
            } else if let Err(e) = self.play() {
                action = ClipAction::Error(tf!("无法试听：{e}", e = e));
            }
        }
        if export.clicked() {
            let stem = Path::new(&self.name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let what = match self.part {
                Part::All => tr("片段"),
                Part::Music => tr("配乐"),
                Part::Vocals => tr("人声"),
            };
            let suggested = format!("{stem} {what}.{}", format.extension());
            let folder = crate::works::Works::folder(library);
            let _ = std::fs::create_dir_all(&folder);
            if let Some(out) = rfd::FileDialog::new().set_directory(&folder).set_file_name(suggested).add_filter(label, &[format.extension()]).save_file() {
                match (self.part, model) {
                    (Part::All, _) | (_, None) => {
                        action = match self.export(&out, spec) {
                            Ok(secs) => ClipAction::Saved(out.clone(), label.to_string(), secs, tf!("已导出 {n} 的片段到 {display}", n = clock(secs), display = out.display())),
                            Err(e) => ClipAction::Error(tf!("导出失败：{e}", e = e)),
                        };
                    }
                    (part, Some(package)) => {
                        let keep = if part == Part::Music { ams_stems::Keep::Music } else { ams_stems::Keep::Vocals };
                        self.export_part(out, spec, label.to_string(), keep, package.clone(), ui.ctx().clone());
                    }
                }
            }
        }
        if sing.clicked() {
            let stem = Path::new(&self.name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            // A fixed folder name, like "Works": switching the interface
            // language must not scatter clips over several folders.
            let dir = library.join("Clips");
            let out = dir.join(tf!("{stem} 片段 {start}-{end}.flac", stem = stem, start = format!("{:.0}", self.start), end = format!("{:.0}", self.end)));
            action = match std::fs::create_dir_all(&dir).map_err(ams_core::Error::from).and_then(|_| self.export(&out, ExportSpec::of(ExportFormat::Flac))) {
                Ok(_) => ClipAction::Sing(out),
                Err(e) => ClipAction::Error(tf!("无法保存片段：{e}", e = e)),
            };
        }
        action
    }
}
