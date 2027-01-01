//! The professional console of the tuning page: pitch correction in
//! detail, the vocal chain stage by stage, and the tracks and the master.
//! The presets stay one click away; changing a detail makes the setting
//! "custom" (or names the preset it happens to equal again).
//!
//! Every change is rebuilt in the background once the control is let go;
//! the preview carries on with the new version at the same place.

mod production;
use crate::app::{child, clock, Act, App};
use crate::env::Studio;
use crate::icons;
use crate::lang::{tk, tr};
use crate::notes_edit::Change;
use crate::river;
use crate::sing::{scale_name, tune_summary, PITCH_CLASSES};
use crate::theme::{self, alpha, white, DIM, FAINT, ICE, PEACH, PEACH_DEEP, TEXT, WARN};
use crate::widgets::{self, Moved, Pill};
use ams_dsp::denoise::{band_hz, DenoiseReport, Outcome};
use ams_dsp::fx::{compressor_curve, reverb_time_secs, GATE_FLOOR_DB};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Pos2, Rect, Sense, Stroke, Ui};
use std::hash::Hash;

pub(crate) const TUNE_PRESETS: [(&str, &str); 5] = [("off", tk("原声")), ("auto", tk("全自动")), ("natural", tk("自然")), ("studio", tk("录音室")), ("electronic", tk("电子"))];
const VOICE_PRESETS: [(&str, &str); 4] = [("off", tk("关")), ("clean", tk("干净")), ("standard", tk("标准")), ("spacious", tk("空间感"))];
const TARGETS: [(&str, &str, &str); 3] = [
    ("melody", tk("原唱旋律"), tk("按原唱音高修正。有效旋律不足 5 秒时，改按这首歌所在调的音修正。")),
    ("scale", tk("调式音阶"), tk("修到这首歌所在调的音上，不跟原唱：适合改编、即兴，或旋律不清楚的歌。")),
    ("chromatic", tk("最近半音"), tk("修到最近的半音，不管调：最自由，也最容易修到错的音上。")),
];
const KINDS: [(&str, &str); 3] = [("major", tk("大调")), ("minor", tk("小调")), ("pentatonic", tk("五声"))];
const STAGES: [&str; 8] = [tk("低切"), tk("噪声门"), tk("均衡"), tk("压缩"), tk("齿音"), tk("混响"), tk("延迟"), tk("降噪")];
/// The stages in the order the voice goes through them. Noise reduction
/// comes first but has the last number, so that the numbers of the others
/// (and `--pro-stage`) keep their meaning.
const STAGE_ORDER: [usize; 8] = [7, 0, 1, 2, 3, 4, 5, 6];
const STAGE_HINTS: [&str; 8] = [
    tk("滤掉人声用不到的低频：喷麦、空调、桌面的震动。"),
    tk("没在唱的时候把底噪压下去。门限太高会吃掉轻声的字头字尾。"),
    tk("低频的厚度、中频的清晰度、高频的空气感。"),
    tk("把忽大忽小的音量收紧，让人声稳稳地站在伴奏前面。"),
    tk("只在「s」「sh」这类齿音刺耳的时候压低高频。"),
    tk("给人声一个空间。量太大，人声会变远、变糊。"),
    tk("左右交替的回声。"),
    tk("从不唱的地方学出持续的底噪（风扇、嘶嘶声、电流的嗡嗡声），再从整条录音里减掉。放在最前面，后面的压缩就不会把它再推上来。"),
];
const LOUDNESS: [f32; 3] = [-16.0, -14.0, -11.0];
/// The rate the filter curves are drawn for (the shape barely depends on it).
const CURVE_RATE: u32 = 48_000;

/// What "reset all" changes, and in which song and bank.
#[derive(Clone)]
pub(crate) struct Console {
    whose: (std::path::PathBuf, bool),
    studio: Studio,
    mode: String,
    solo_vocal: Option<bool>,
    extra_solo: Option<usize>,
    voices: crate::song::voices::Voices,
}

impl Console {
    fn of(settings: &crate::env::Settings, song: &crate::song::Song) -> Console {
        Console {
            whose: Console::whose(song),
            studio: settings.studio.clone(),
            mode: settings.tune_mode.clone(),
            solo_vocal: song.solo_vocal,
            extra_solo: song.work.extra_solo,
            voices: song.voices.clone(),
        }
    }

    fn whose(song: &crate::song::Song) -> (std::path::PathBuf, bool) {
        (song.dir.root.clone(), song.banks.b_active)
    }
}

/// Nothing left for "reset all" to do.
fn console_is_default(settings: &crate::env::Settings, song: &crate::song::Song) -> bool {
    settings.studio == Studio::default() && settings.tune_mode == "natural" && song.solo_vocal.is_none() && song.work.extra_solo.is_none() && song.voices == Default::default()
}

/// What a control did to the settings.
#[derive(Default)]
struct Edits {
    tune: bool,
    voice: bool,
    /// Something changed and was let go: build again.
    settled: bool,
}

impl Edits {
    fn tune(&mut self, moved: Moved) {
        self.tune |= moved.changed;
        self.settled |= moved.settled;
    }

    fn voice(&mut self, moved: Moved) {
        self.voice |= moved.changed;
        self.settled |= moved.settled;
    }

    fn mix(&mut self, moved: Moved) {
        self.settled |= moved.settled;
    }
}

impl App {
    pub(crate) fn pro_view(&mut self, ui: &mut Ui, area: Rect, acts: &mut Vec<Act>) {
        let mut edits = Edits::default();
        self.pro_header(ui, Rect::from_min_size(area.min, vec2(area.width(), 44.0)), acts, &mut edits);
        let panel=match self.production(ui,area,acts) {
            Ok(active)=>active,
            Err(e)=>{self.error(e);true}
        };
        if panel {
            if edits.settled { acts.push(Act::Studio); }
            return;
        }
        let gap = 14.0;
        let top = area.top() + 89.0;
        let col = (area.width() - 11.0 * gap) / 12.0;
        let span = |from: usize, to: usize| Rect::from_min_max(pos2(area.left() + from as f32 * (col + gap), top), pos2(area.left() + to as f32 * (col + gap) + col, area.bottom()));
        self.pitch_card(ui, span(0, 3), acts, &mut edits);
        self.voice_card(ui, span(4, 8), &mut edits);
        self.master_card(ui, span(9, 11), &mut edits);
        if edits.tune {
            self.settings.tune_edited();
        }
        if edits.voice {
            self.settings.voice_edited();
        }
        if edits.settled {
            acts.push(Act::Studio);
        }
    }

    /// Back to the overview, what is being built, comparing, listening.
    fn pro_header(&mut self, ui: &mut Ui, rect: Rect, acts: &mut Vec<Act>, edits: &mut Edits) {
        let painter = ui.painter().clone();
        let y = rect.center().y;
        let (back, width) = widgets::pill(ui, "pro-back", pos2(rect.left(), y), 36.0, Some(&icons::BACK), tr("概览"), Pill::Frost, true);
        if back.clicked() {
            acts.push(Act::Pro(false));
        }
        let title = painter.text(pos2(rect.left() + width + 16.0, y), Align2::LEFT_CENTER, tr("专业调整"), theme::bold(20.0), TEXT);
        let Some(song) = self.song.as_mut() else { return };
        let status = if song.building() {
            Some((tr("正在生成成品…"), FAINT))
        } else if song.finished_current() {
            Some((tr("成品已是最新"), DIM))
        } else {
            None
        };

        // From the right: listen, compare, start again from the defaults.
        let mut right = rect.right();
        let pending = song.preview_pending();
        let (icon, text) = if pending {
            (&icons::STOP, tr("正在生成…"))
        } else if song.preview.is_some() {
            (&icons::STOP, tr("停止试听"))
        } else {
            (&icons::HEAD, tr("试听成品"))
        };
        right -= widgets::pill_width(&painter, text, true, 36.0);
        if widgets::pill(ui, "pro-preview", pos2(right, y), 36.0, Some(icon), text, Pill::Solid, true).0.clicked() {
            acts.push(Act::Preview);
        }
        right -= 18.0;
        let can_compare = song.original.is_some();
        for (on, label) in [(true, tr("原始")), (false, tr("处理后"))] {
            right -= widgets::pill_width(&painter, label, false, 32.0);
            let lit = song.comparing == on;
            let tip = tr("处理前后两版先调到同样的响度，比较才公平。原始 = 不修音、不加效果。");
            if widgets::pill(ui, ("pro-ab", on), pos2(right, y), 32.0, None, label, if lit { Pill::On } else { Pill::Frost }, can_compare).0.on_hover_text(tip).clicked() {
                song.set_comparing(on);
            }
            right -= 6.0;
        }
        right -= 12.0;
        let reset = tr("全部恢复默认");
        right -= widgets::pill_width(&painter, reset, true, 32.0);
        let reset_left = right;
        let bank_tip = tr("本次打开歌曲时对比两组参数。首次切换复制当前设置，逐音编辑和独听共用。");
        right -= 10.;
        for b in [true, false] {
            let name = if b { "B" } else { "A" };
            let on = song.banks.b_active == b;
            right -= widgets::pill_width(&painter, name, false, 29.);
            let style = if on { Pill::On } else { Pill::Frost };
            if widgets::pill(ui, ("settings-bank", b), pos2(right, y), 29., None, name, style, true).0.on_hover_text(bank_tip).clicked() && !on {
                let prior = song.voices.clone();
                song.banks.switch(&mut self.settings, &mut song.voices);
                if prior != song.voices {
                    if let Err(e) = song.save_voices() {
                        song.banks.switch(&mut self.settings, &mut song.voices);
                        self.error(tf!("和声设置没有保存成功：{e}", e = e));
                        return;
                    }
                }
                song.set_comparing(false);
                edits.settled = true;
            }
            right -= 4.;
        }
        let is_default = console_is_default(&self.settings, song);
        let reset_pressed = widgets::pill(ui, "pro-reset", pos2(reset_left, y), 32.0, Some(&icons::UNDO), reset, Pill::Ghost, !is_default).0.on_hover_text(tr("修音回到「自然」，人声处理回到「标准」，音轨和母带回到初始值。人声音量和对齐校正不变。")).clicked();
        if let Some((text, colour)) = status {
            // On two lines where the words are long.
            let room = (right - 16.0 - (title.right() + 14.0)).max(40.0);
            let galley = [12.5, 11.0, 10.0].into_iter().map(|size| widgets::wrap(&painter, text, theme::sans(size), colour, room)).find(|g| g.rows.len() <= 2);
            if let Some(galley) = galley {
                painter.galley(pos2(title.right() + 14.0, y + 1.0 - galley.size().y / 2.0), galley, colour);
            }
        }
        if reset_pressed {
            self.reset_console();
            edits.settled = true;
        }
    }

    /// Everything in the console back to its defaults; the message that says
    /// so offers to take it back.
    pub(crate) fn reset_console(&mut self) {
        let Some(song) = self.song.as_ref() else { return };
        let before = Console::of(&self.settings, song);
        let mut settings = self.settings.clone();
        settings.studio = Studio::default();
        settings.use_tune_preset("natural");
        let defaults = Console { studio: settings.studio, mode: settings.tune_mode, solo_vocal: None, extra_solo: None, voices: Default::default(), ..before.clone() };
        if self.set_console(defaults) {
            self.info(tr("已全部恢复默认。"));
            self.before_reset = Some(Box::new(before));
        }
    }

    /// Whether `text`, the message shown, is about a reset that can be taken
    /// back: not once something was changed since, or in another song.
    pub(crate) fn can_undo_reset(&self, text: &str) -> bool {
        let (Some(song), Some(before)) = (self.song.as_ref(), self.before_reset.as_ref()) else { return false };
        text == tr("已全部恢复默认。") && before.whose == Console::whose(song) && !song.is_recording() && console_is_default(&self.settings, song)
    }

    /// Take back [`App::reset_console`]. The caller has the song built again.
    pub(crate) fn undo_reset(&mut self) {
        if let Some(before) = self.before_reset.take() {
            self.set_console(*before);
        }
    }

    /// False when the voices could not be kept with the song: then nothing
    /// is changed, and that is said.
    fn set_console(&mut self, to: Console) -> bool {
        let Some(song) = self.song.as_mut() else { return false };
        let voices = std::mem::replace(&mut song.voices, to.voices);
        if let Err(e) = song.save_voices() {
            song.voices = voices;
            let _ = song.save_voices();
            self.error(tf!("和声设置没有保存成功：{e}", e = e));
            return false;
        }
        (song.work.extra_solo, song.solo_vocal) = (to.extra_solo, to.solo_vocal);
        (self.settings.studio, self.settings.tune_mode) = (to.studio, to.mode);
        true
    }

    /// Pitch correction: the target, the key, how hard and how fast.
    fn pitch_card(&mut self, ui: &mut Ui, rect: Rect, acts: &mut Vec<Act>, edits: &mut Edits) {
        let painter = ui.painter().clone();
        let inner = card(&painter, rect, tr("音高修正"));
        let custom = self.settings.tune_mode == "custom";
        let mode = TUNE_PRESETS.iter().find(|p| p.0 == self.settings.tune_mode).map_or(tr("自定义"), |p| tr(p.1));
        painter.text(inner.right_top() + vec2(0.0, 3.0), Align2::RIGHT_TOP, mode, theme::sans(12.5), if custom { PEACH } else { DIM });

        // Below: the take's pitch before and after, and what was done.
        let Some(song) = self.song.as_ref() else { return };
        let summary = tune_summary(song, &self.settings);
        let galley = widgets::wrap(&painter, &summary, theme::sans(12.0), DIM, inner.width());
        let summary_top = inner.bottom() - galley.size().y;
        // The curves get what the controls leave, within limits; past the
        // lower limit the controls scroll.
        let target = TARGETS.iter().position(|t| t.0 == self.settings.studio.target).unwrap_or(0);
        let hint = widgets::wrap(&painter, tr(TARGETS[target].2), theme::sans(12.0), DIM, inner.width()).size().y + 6.0;
        let controls = 40.0 + 22.0 + 30.0 + hint + match target { 0 => 32.0, 1 => 70.0, _ => 0.0 } + 4.0 + 5.0 * 48.0 + 30.0 + 40.0 + 12.0;
        let room = summary_top - 10.0 - 12.0 - (inner.top() + 34.0) - controls;
        let well = Rect::from_min_max(pos2(inner.left(), summary_top - 10.0 - room.clamp(72.0, 200.0)), pos2(inner.right(), summary_top - 10.0));
        theme::well(&painter, well, 14.0);
        let now = song.preview.as_ref().map_or(song.deck.position_secs(), |p| p.position_secs());
        let from = (now - 3.0).max(0.0);
        let key = song.take_key as f32;
        river::curves(&painter, well.shrink(4.0), &song.notes, key, &song.take_points, &song.tuned_points, from, from + 10.0, (song.range.0 + key, song.range.1 + key));
        painter.text(pos2(well.right() - 10.0, well.bottom() - 11.0), Align2::RIGHT_CENTER, format!("{} – {}", clock(from), clock(from + 10.0)), theme::sans(10.5), FAINT);
        let legend = pos2(well.left() + 10.0, well.bottom() - 11.0);
        painter.line_segment([legend, legend + vec2(14.0, 0.0)], Stroke::new(1.6_f32, alpha(ICE, 0.7)));
        let sung = painter.text(legend + vec2(19.0, 0.0), Align2::LEFT_CENTER, tr("录音音高"), theme::sans(10.5), DIM);
        let at = pos2(sung.right() + 12.0, legend.y);
        painter.line_segment([at, at + vec2(14.0, 0.0)], Stroke::new(1.8_f32, PEACH));
        painter.text(at + vec2(19.0, 0.0), Align2::LEFT_CENTER, tr("修音后"), theme::sans(10.5), DIM);
        painter.galley(pos2(inner.left(), summary_top), galley, DIM);
        let estimated = song.tuned.as_ref().and_then(|t| t.scale);
        // Into the note editor: every note of the take, one by one.
        let by_note = if song.edits.is_empty() { tr("逐音修正").to_string() } else { tf!("逐音修正 · {n}", n = song.edits.len()) };
        let at = pos2(well.right() - 8.0 - widgets::pill_width(&painter, &by_note, true, 28.0), well.top() + 22.0);
        if widgets::pill(ui, "pro-notes", at, 28.0, Some(&icons::PEN), &by_note, Pill::Frost, true).0.on_hover_text(tr("把录音拆成一个个音：上下拖动改音高，左右拖动改位置和长短，拆开或合并音，单独调颤音、漂移、过渡、音量和音色。")).clicked() {
            acts.push(Act::Notes(true));
        }

        let retimed = song.retimed();
        let mut align = None;
        let mut body = child(ui, Rect::from_min_max(pos2(inner.left(), inner.top() + 34.0), pos2(inner.right() + 12.0, well.top() - 12.0)), "pro-pitch");
        body.spacing_mut().scroll.dormant_handle_opacity = 0.58;
        body.spacing_mut().scroll.floating_width = 4.0;
        let s = &mut self.settings;
        let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if self.launch.screen.as_deref() == Some("tune-pro-pitch") {
            // Self-check: the last of the controls.
            scroll = scroll.vertical_scroll_offset(1000.0);
        }
        scroll.show(&mut body, |ui| {
            let width = ui.available_width() - 12.0;
            // The presets.
            let labels: Vec<&str> = TUNE_PRESETS.iter().map(|p| tr(p.1)).collect();
            let selected = TUNE_PRESETS.iter().position(|p| p.0 == s.tune_mode).unwrap_or(usize::MAX);
            if let Some(i) = chip_row(ui, "pro-tune-preset", width, &labels, selected) {
                if i != selected {
                    acts.push(Act::Tune(TUNE_PRESETS[i].0));
                }
            }
            ui.add_space(10.0);

            heading(ui, width, tr("修正目标"));
            let labels: Vec<&str> = TARGETS.iter().map(|t| tr(t.1)).collect();
            let selected = TARGETS.iter().position(|t| t.0 == s.studio.target).unwrap_or(0);
            if let Some(i) = chip_row(ui, "pro-target", width, &labels, selected) {
                if i != selected {
                    s.studio.target = TARGETS[i].0.to_string();
                    edits.tune = true;
                    edits.settled = true;
                }
            }
            let selected = TARGETS.iter().position(|t| t.0 == s.studio.target).unwrap_or(0);
            if s.studio.target == "melody" {
                let r = block(ui, width, 32.0);
                let on = s.studio.auto_reference;
                let label = tr("逐句匹配原唱");
                ui.painter().text(r.left_center(), Align2::LEFT_CENTER, label, theme::bold(13.0), if on { ICE } else { TEXT });
                if switch(ui, "pro-reference", r.right_center(), on) {
                    s.studio.auto_reference = !on;
                    edits.tune = true;
                    edits.settled = true;
                }
                let hint = if s.studio.auto_reference { tr("逐句对照原唱修音，保留手动编辑。没有可靠旋律时不修。") }
                    else { tr(TARGETS[selected].2) };
                note(ui, width, hint, DIM);
            } else {
                note(ui, width, tr(TARGETS[selected].2), DIM);
            }

            if s.studio.target == "scale" {
                // The key: estimated from the song, or chosen.
                let root = s.studio.scale_root;
                let shown = match (root, estimated) {
                    (-1, Some(scale)) => tf!("自动（{key}）", key = scale_name(scale)),
                    (-1, None) => tr("自动").to_string(),
                    (r, _) => PITCH_CLASSES[r.clamp(0, 11) as usize].to_string(),
                };
                let r = block(ui, width, 34.0);
                let step = stepper(ui, "pro-root", r, tr("主音"), &shown, tr("自动：从原唱旋律估计这首歌的调（也会算进你选的升降调）。"));
                if step != 0 {
                    s.studio.scale_root = (root + 1 + step).rem_euclid(13) - 1;
                    edits.tune = true;
                    edits.settled = true;
                }
                let labels: Vec<&str> = KINDS.iter().map(|k| tr(k.1)).collect();
                let selected = KINDS.iter().position(|k| k.0 == s.studio.scale_kind).unwrap_or(0);
                if let Some(i) = chip_row(ui, "pro-kind", width, &labels, selected) {
                    if i != selected {
                        s.studio.scale_kind = KINDS[i].0.to_string();
                        edits.tune = true;
                        edits.settled = true;
                    }
                }
                ui.add_space(6.0);
            }

            ui.add_space(4.0);
            let v = s.studio.strength;
            edits.tune(slider(ui, width, "pro-strength", tr("力度"), &mut s.studio.strength, 0.0..=1.0, 0.05, 0.75, &format!("{:.0}%", v * 100.0), tr("目标音修正量。设为 0 仍保留独立的漂移修正和手动编辑。")));
            let v = s.studio.retune_ms;
            let shown = if v <= 0.0 { tr("立即").to_string() } else { format!("{v:.0} ms") };
            edits.tune(slider(ui, width, "pro-speed", tr("修正速度"), &mut s.studio.retune_ms, 0.0..=400.0, 5.0, 150.0, &shown, tr("音高被拉向目标的快慢。越快越准，越慢越自然；「立即」配合 0% 颤音就是电音效果。")));
            let v = s.studio.vibrato;
            edits.tune(slider(ui, width, "pro-vibrato", tr("颤音"), &mut s.studio.vibrato, 0.0..=1.5, 0.05, 1.0, &format!("{:.0}%", v * 100.0), tr("保留多少颤音和音内的起伏：100% 原样保留，0 拉成一条直线，超过 100% 会加深。")));
            let v = s.studio.max_correction;
            edits.tune(slider(ui, width, "pro-range", tr("范围"), &mut s.studio.max_correction, 0.25..=6.0, 0.25, 1.5, &tf!("{n} 个半音", n = format!("{v:.2}")), tr("偏离目标超过此范围的音不修正，通常是唱了另一个音，而非跑调。")));
            let v = s.studio.drift;
            edits.tune(slider(ui, width, "pro-drift", tr("漂移修正"), &mut s.studio.drift, 0.0..=1.0, 0.05, 0.0, &format!("{:.0}%", v * 100.0), tr("去掉每个音里缓慢的跑偏：长音越唱越低或越唱越高。颤音和字头保持原样；逐音修正里可以单独设。")));
            let r = block(ui, width, 30.0);
            ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, tr("齿音保护"), theme::sans(13.5), alpha(TEXT, 0.92));
            if switch(ui, "pro-protect", pos2(r.right(), r.center().y), s.studio.protect_unvoiced) {
                s.studio.protect_unvoiced = !s.studio.protect_unvoiced;
                edits.tune = true;
                edits.settled = true;
            }
            let text = if s.studio.protect_unvoiced { tr("开：s、sh、t、f 和换气这些不带音高的声音保持原样，前后短短地交叉过渡。") } else { tr("关：齿音和换气也一起处理，修得重时可能听到毛刺。") };
            note(ui, width, text, DIM);

            // The timing of the notes toward the original singer, as in
            // the note editor (and undone there too).
            ui.add_space(10.0);
            heading(ui, width, tr("对齐原唱"));
            note(ui, width, tr("逐句比对演唱与原唱，将每个音的起点和终点移向原唱的时间，音高不变。"), DIM);
            let v = s.studio.align_strength;
            edits.mix(slider(ui, width, "pro-align-strength", tr("力度"), &mut s.studio.align_strength, 0.0..=1.0, 0.05, 0.8, &format!("{:.0}%", v * 100.0), tr("每个音移向原唱时间的比例：100% 完全对齐，50% 移动一半。")));
            let v = s.studio.align_max_ms;
            edits.mix(slider(ui, width, "pro-align-max", tr("最多移动"), &mut s.studio.align_max_ms, 30.0..=400.0, 10.0, 150.0, &format!("{v:.0} ms"), tr("单个音的最大移动量。偏差更大的音通常是有意的处理，只移动到此上限。")));
            let r = block(ui, width, 40.0);
            let can = s.studio.align_strength > 0.0;
            let (pill, used) = widgets::pill(ui, "pro-align", pos2(r.left(), r.center().y), 32.0, None, tr("对齐原唱"), Pill::Frost, can);
            if pill.on_hover_text(if can { tr("将所有音移向原唱的时间，可以撤销。") } else { tr("力度为 0%：不会移动任何音。") }).clicked() {
                align = Some(true);
            }
            let back = tr("还原时间");
            let at = if used + 8.0 + widgets::pill_width(ui.painter(), back, true, 32.0) <= width {
                pos2(r.left() + used + 8.0, r.center().y)
            } else {
                let r = block(ui, width, 40.0);
                pos2(r.left(), r.center().y)
            };
            if widgets::pill(ui, "pro-align-back", at, 32.0, Some(&icons::UNDO), back, Pill::Ghost, retimed > 0).0.on_hover_text(tr("将所有音的位置和长度恢复为原始演唱，其他手动修改不变。")).clicked() {
                align = Some(false);
            }
            if retimed > 0 {
                note(ui, width, &tf!("现在有 {n} 个音的时间改过。", n = retimed), FAINT);
            }
        });
        match align {
            Some(true) => self.notes_change(Change::Align(None), acts),
            Some(false) => self.notes_change(Change::AsSung(None), acts),
            None => {}
        }
    }

    /// The vocal chain: presets, the stages in order, the chosen stage.
    fn voice_card(&mut self, ui: &mut Ui, rect: Rect, edits: &mut Edits) {
        let painter = ui.painter().clone();
        let inner = card(&painter, rect, tr("人声处理"));
        let custom = self.settings.studio.voice == "custom";
        let mode = VOICE_PRESETS.iter().find(|p| p.0 == self.settings.studio.voice).map_or(tr("自定义"), |p| tr(p.1));
        painter.text(inner.right_top() + vec2(0.0, 3.0), Align2::RIGHT_TOP, mode, theme::sans(12.5), if custom { PEACH } else { DIM });
        let Some(song) = self.song.as_ref() else { return };

        // What the chain measured, at the bottom.
        let chain = self.settings.studio.chain;
        let current_report = song.voice_report.filter(|_| song.finished_current());
        let report = match (&current_report, chain.any()) {
            (_, false) => tr("人声处理全部关闭：成品里是修音后的干声。").to_string(),
            (None, true) => tr("成品生成后，这里会显示处理链实际测到和做了什么。").to_string(),
            (Some(r), true) => {
                let mut parts = vec![tf!("电平校准 {db} dB", db = format!("{:+.1}", r.input_gain_db))];
                if let Some(d) = r.denoise.filter(|_| chain.denoise) {
                    parts.insert(0, denoise_summary(&d));
                }
                if let Some(floor) = r.noise_floor_db {
                    parts.push(tf!("底噪 {db} dBFS", db = format!("{floor:.0}")));
                }
                if chain.gate {
                    parts.push(tf!("噪声门关闭了 {percent}% 的时间", percent = format!("{:.0}", r.gate_closed * 100.0)));
                }
                if chain.comp {
                    parts.push(tf!("压缩平均 {mean} dB、最多 {max} dB", mean = format!("{:.1}", r.comp_mean_db), max = format!("{:.1}", r.comp_max_db)));
                }
                if chain.deess && r.deess_active >= 0.005 {
                    parts.push(tf!("齿音处理在 {percent}% 的演唱里起作用，平均压低 {db} dB", percent = format!("{:.0}", r.deess_active * 100.0), db = format!("{:.1}", r.deess_mean_db)));
                } else if chain.deess {
                    parts.push(tr("没有超过阈值的齿音，齿音处理没有动作").to_string());
                }
                parts.join(" · ")
            }
        };
        let galley = widgets::wrap(&painter, &report, theme::sans(12.0), DIM, inner.width());
        let report_top = inner.bottom() - galley.size().y;
        painter.galley(pos2(inner.left(), report_top), galley, DIM);
        let denoised = current_report.and_then(|r| r.denoise);
        let mut floor_db = current_report.and_then(|r| r.noise_floor_db);
        let comp_max = current_report.map(|r| r.comp_max_db);
        if !chain.any() {
            floor_db = None;
        }

        let mut body = child(ui, Rect::from_min_max(pos2(inner.left(), inner.top() + 34.0), pos2(inner.right() + 12.0, report_top - 12.0)), "pro-voice");
        body.spacing_mut().scroll.dormant_handle_opacity = 0.58;
        body.spacing_mut().scroll.floating_width = 4.0;
        let s = &mut self.settings;
        let stage = &mut self.pro_stage;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
            let width = ui.available_width() - 12.0;
            let labels: Vec<&str> = VOICE_PRESETS.iter().map(|p| tr(p.1)).collect();
            let selected = VOICE_PRESETS.iter().position(|p| p.0 == s.studio.voice).unwrap_or(usize::MAX);
            if let Some(i) = chip_row(ui, "pro-voice-preset", width, &labels, selected) {
                if i != selected {
                    s.use_voice_preset(VOICE_PRESETS[i].0);
                    edits.settled = true;
                }
            }
            ui.add_space(12.0);

            // The stages, in the order the voice goes through them.
            heading(ui, width, tr("处理链（按信号顺序）"));
            let c = &mut s.studio.chain;
            let on = [c.low_cut, c.gate, c.eq, c.comp, c.deess, c.reverb, c.delay, c.denoise];
            if let Some(i) = stage_row(ui, width, &on, *stage) {
                *stage = i;
            }
            ui.add_space(10.0);

            let i = (*stage).min(STAGES.len() - 1);
            let r = block(ui, width, 30.0);
            ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, tr(STAGES[i]), theme::bold(15.0), TEXT);
            let switch_on = match i {
                0 => &mut c.low_cut,
                1 => &mut c.gate,
                2 => &mut c.eq,
                3 => &mut c.comp,
                4 => &mut c.deess,
                5 => &mut c.reverb,
                7 => &mut c.denoise,
                _ => &mut c.delay,
            };
            if switch(ui, ("pro-stage-on", i), pos2(r.right(), r.center().y), *switch_on) {
                *switch_on = !*switch_on;
                edits.voice = true;
                edits.settled = true;
            }
            let lit = *switch_on;
            note(ui, width, tr(STAGE_HINTS[i]), DIM);
            ui.add_space(4.0);

            let graph_height = 132.0;
            match i {
                0 | 2 => {
                    let r = block(ui, width, graph_height);
                    response_graph(ui.painter(), r, |hz| c.response_db(CURVE_RATE, hz));
                }
                1 => {
                    let r = block(ui, width, graph_height);
                    let threshold = c.gate_db;
                    let gain = |input: f32| if lit && input < threshold { input + GATE_FLOOR_DB } else { input };
                    transfer_graph(ui.painter(), r, -90.0, gain, Some((threshold, tr("门限"))), floor_db.map(|f| (f, tr("底噪"))));
                }
                3 => {
                    let r = block(ui, width, graph_height);
                    let (threshold, ratio) = (c.comp_threshold_db, c.comp_ratio);
                    let gain = |input: f32| if lit { compressor_curve(input, threshold, ratio) } else { input };
                    transfer_graph(ui.painter(), r, -60.0, gain, Some((threshold, tr("阈值"))), None);
                }
                4 => {
                    let r = block(ui, width, graph_height * 0.8);
                    let (hz, depth) = (c.deess_hz, if lit { c.deess_max_db } else { 0.0 });
                    response_graph(ui.painter(), r, |f| -depth * smooth_step(hz / 1.4, hz * 1.4, f));
                }
                6 => {
                    let r = block(ui, width, graph_height * 0.8);
                    echo_graph(ui.painter(), r, c.delay_ms, c.delay_feedback, c.delay_mix, lit);
                }
                7 => {
                    // As tall as the card leaves room for (down to a
                    // readable size), so that the amount and what it did
                    // stay in view without scrolling where they can. Taken
                    // in the content's own space: scrolling does not change it.
                    let text_height = |text: &str| widgets::wrap(ui.painter(), text, theme::sans(12.0), DIM, width).size().y + 6.0;
                    // Below it: a space, the slider and the sentence, with the
                    // spacing after the graph and after the slider.
                    let below = 6.0 + 52.0 + 2.0 * ui.spacing().item_spacing.y + if lit { denoised.as_ref().map_or(0.0, |d| text_height(&denoise_note(d))) } else { text_height(tr("此级已关闭：可先调整参数，再开启。")) };
                    let room = ui.clip_rect().height() - 8.0 - (ui.cursor().top() - ui.min_rect().top()) - below;
                    let r = block(ui, width, room.clamp(graph_height * 0.55, graph_height * 0.85));
                    noise_graph(ui.painter(), r, denoised.as_ref().filter(|_| lit), lit);
                }
                _ => {}
            }
            ui.add_space(6.0);

            match i {
                0 => {
                    let v = c.low_cut_hz;
                    edits.voice(slider(ui, width, "pro-lowcut", tr("频率"), &mut c.low_cut_hz, 40.0..=250.0, 5.0, 90.0, &format!("{v:.0} Hz"), tr("这个频率以下逐渐衰减（每倍频程 12 dB）。男声 80–100 Hz，女声 100–150 Hz。")));
                }
                1 => {
                    let v = c.gate_db;
                    edits.voice(slider(ui, width, "pro-gate", tr("门限"), &mut c.gate_db, -80.0..=-20.0, 1.0, -50.0, &format!("{v:.0} dBFS"), tr("人声先统一到 −16 dBFS 左右的电平，再和这个门限比较。比底噪高几 dB 就够了。")));
                }
                2 => {
                    let v = c.eq_low_db;
                    edits.voice(slider(ui, width, "pro-eq-low", tr("低频 120 Hz"), &mut c.eq_low_db, -12.0..=12.0, 0.5, 0.0, &format!("{v:+.1} dB"), tr("搁架式：120 Hz 以下整体提升或衰减。")));
                    let v = c.eq_mid_db;
                    edits.voice(slider(ui, width, "pro-eq-mid", tr("中频"), &mut c.eq_mid_db, -12.0..=12.0, 0.5, 0.0, &format!("{v:+.1} dB"), tr("钟形：以下面的频率为中心。")));
                    let v = c.eq_mid_hz;
                    edits.voice(slider(ui, width, "pro-eq-mid-hz", tr("中频频率"), &mut c.eq_mid_hz, 300.0..=6000.0, 50.0, 3000.0, &format!("{v:.0} Hz"), tr("2–4 kHz 关系到咬字清晰，300–600 Hz 太多会发闷。")));
                    let v = c.eq_high_db;
                    edits.voice(slider(ui, width, "pro-eq-high", tr("高频 10 kHz"), &mut c.eq_high_db, -12.0..=12.0, 0.5, 0.0, &format!("{v:+.1} dB"), tr("搁架式：10 kHz 以上的空气感。")));
                }
                3 => {
                    let v = c.comp_threshold_db;
                    edits.voice(slider(ui, width, "pro-comp-threshold", tr("阈值"), &mut c.comp_threshold_db, -40.0..=-5.0, 1.0, -22.0, &format!("{v:.0} dBFS"), tr("超过这个电平的部分才会被压缩（人声先统一到 −16 dBFS 左右）。")));
                    let v = c.comp_ratio;
                    edits.voice(slider(ui, width, "pro-comp-ratio", tr("压缩比"), &mut c.comp_ratio, 1.0..=10.0, 0.5, 3.0, &format!("{v:.1} : 1"), tr("超过阈值后，输入每多 N dB，输出只多 1 dB。")));
                    let v = c.comp_attack_ms;
                    edits.voice(slider(ui, width, "pro-comp-attack", tr("启动"), &mut c.comp_attack_ms, 1.0..=50.0, 1.0, 8.0, &format!("{v:.0} ms"), tr("越快越能压住字头，太快会让声音发扁。")));
                    let v = c.comp_release_ms;
                    edits.voice(slider(ui, width, "pro-comp-release", tr("释放"), &mut c.comp_release_ms, 20.0..=500.0, 10.0, 100.0, &format!("{v:.0} ms"), tr("音量回落后，压缩多快松开。")));
                    if let Some(max) = comp_max.filter(|_| lit) {
                        note(ui, width, &tf!("这一遍最多压了 {db} dB。", db = format!("{max:.1}")), DIM);
                    }
                }
                4 => {
                    let v = c.deess_hz;
                    edits.voice(slider(ui, width, "pro-deess-hz", tr("频率"), &mut c.deess_hz, 3000.0..=10_000.0, 100.0, 6500.0, &format!("{v:.0} Hz"), tr("只处理这个频率以上的部分。")));
                    let v = c.deess_threshold_db;
                    edits.voice(slider(ui, width, "pro-deess-threshold", tr("阈值"), &mut c.deess_threshold_db, -50.0..=-10.0, 1.0, -30.0, &format!("{v:.0} dBFS"), tr("高频部分超过这个电平才开始压低。")));
                    let v = c.deess_max_db;
                    edits.voice(slider(ui, width, "pro-deess-max", tr("最多压低"), &mut c.deess_max_db, 0.0..=15.0, 0.5, 6.0, &format!("{v:.1} dB"), ""));
                }
                5 => {
                    let v = c.reverb_size;
                    edits.voice(slider(ui, width, "pro-rev-size", tr("空间大小"), &mut c.reverb_size, 0.0..=1.0, 0.05, 0.45, &format!("{:.0}%", v * 100.0), ""));
                    note(ui, width, &tf!("混响时间约 {secs} 秒（中低频）。", secs = format!("{:.1}", reverb_time_secs(v))), DIM);
                    let v = c.reverb_damping;
                    edits.voice(slider(ui, width, "pro-rev-damp", tr("阻尼"), &mut c.reverb_damping, 0.0..=1.0, 0.05, 0.5, &format!("{:.0}%", v * 100.0), tr("越高，高频消失得越快，空间越暗、越柔和。")));
                    let v = c.reverb_predelay_ms;
                    edits.voice(slider(ui, width, "pro-rev-pre", tr("预延迟"), &mut c.reverb_predelay_ms, 0.0..=120.0, 5.0, 20.0, &format!("{v:.0} ms"), tr("人声和混响之间留一点空隙，人声会更靠前、更清楚。")));
                    let v = c.reverb_mix;
                    edits.voice(slider(ui, width, "pro-rev-mix", tr("混响量"), &mut c.reverb_mix, 0.0..=0.6, 0.01, 0.15, &format!("{:.0}%", v * 100.0), tr("相对干声的响度：100% 时混响和人声一样响。")));
                }
                7 => {
                    let v = c.denoise_db;
                    edits.voice(slider(ui, width, "pro-denoise", tr("降噪量"), &mut c.denoise_db, 3.0..=30.0, 1.0, 12.0, &format!("{v:.0} dB"), tr("噪声最多压低多少。越大越干净，但太大时气声和尾音会变薄。12 dB 左右通常听不出处理的痕迹。")));
                    if let Some(text) = denoised.filter(|_| lit).as_ref().map(denoise_note) {
                        note(ui, width, &text, DIM);
                    }
                }
                _ => {
                    let v = c.delay_ms;
                    edits.voice(slider(ui, width, "pro-delay-ms", tr("间隔"), &mut c.delay_ms, 60.0..=1000.0, 10.0, 360.0, &format!("{v:.0} ms"), tr("每次回声之间的时间。")));
                    let v = c.delay_feedback;
                    edits.voice(slider(ui, width, "pro-delay-fb", tr("反馈"), &mut c.delay_feedback, 0.0..=0.9, 0.05, 0.25, &format!("{:.0}%", v * 100.0), tr("每次回声留下多少给下一次：越高，回声越多。")));
                    let v = c.delay_mix;
                    edits.voice(slider(ui, width, "pro-delay-mix", tr("回声量"), &mut c.delay_mix, 0.0..=0.6, 0.01, 0.10, &format!("{:.0}%", v * 100.0), tr("第一次回声相对干声的响度。")));
                }
            }
            if !lit {
                note(ui, width, tr("此级已关闭：可先调整参数，再开启。"), FAINT);
            }
        });
    }

    /// The two tracks and the master: levels, placement, loudness.
    fn master_card(&mut self, ui: &mut Ui, rect: Rect, edits: &mut Edits) {
        let painter = ui.painter().clone();
        let inner = card(&painter, rect, tr("音轨与母带"));
        let Some(song) = self.song.as_mut() else { return };

        // The finished song as measured, at the bottom.
        let target = self.settings.studio.target_lufs;
        let mut lines: Vec<(String, Color32)> = Vec::new();
        match song.mix.as_ref().filter(|_| song.finished_current()) {
            Some((_, report)) => {
                let l = report.loudness;
                let lufs = l.lufs_after.map_or("—".into(), |v| format!("{v:.1}"));
                let peak = l.true_peak_after_dbtp.map_or("—".into(), |v| format!("{v:.1}"));
                lines.push((tf!("成品：{lufs} LUFS · 真峰值 {peak} dBTP", lufs = lufs, peak = peak), TEXT));
                lines.push((tf!("人声增益 {vocal_gain_db} dB · 时长 {n}", vocal_gain_db = format!("{:+.1}", report.vocal_gain_db), n = clock(report.duration_secs)), DIM));
                if l.limiter_db > 0.05 {
                    lines.push((tf!("限制器最多压了 {db} dB。", db = format!("{:.1}", l.limiter_db)), DIM));
                }
                if l.limited_by_peak {
                    let text = if self.settings.studio.limiter {
                        tf!("限制器最多只压 {max} dB，所以没有达到 {target} LUFS。", max = format!("{:.0}", ams_render::MAX_LIMITING_DB), target = format!("{target:.0}"))
                    } else {
                        tf!("为了不削波，没有达到 {target} LUFS；打开限制器可以更响。", target = format!("{target:.0}"))
                    };
                    lines.push((text, WARN));
                }
            }
            None => lines.push((tr("成品生成后，这里会显示实测的响度和峰值。").to_string(), FAINT)),
        }
        let galleys: Vec<_> = lines.iter().map(|(text, colour)| widgets::wrap(&painter, text, theme::sans(12.0), *colour, inner.width())).collect();
        let height: f32 = galleys.iter().map(|g| g.size().y + 3.0).sum();
        let mut y = inner.bottom() - height;
        let report_top = y;
        for (galley, (_, colour)) in galleys.into_iter().zip(&lines) {
            let h = galley.size().y + 3.0;
            painter.galley(pos2(inner.left(), y), galley, *colour);
            y += h;
        }

        let mut body = child(ui, Rect::from_min_max(pos2(inner.left(), inner.top() + 34.0), pos2(inner.right() + 12.0, report_top - 12.0)), "pro-master");
        body.spacing_mut().scroll.dormant_handle_opacity = 0.58;
        body.spacing_mut().scroll.floating_width = 4.0;
        let s = &mut self.settings;
        let mut failed = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
            let width = ui.available_width() - 12.0;
            let selected = match song.solo_vocal { None if song.work.extra_solo.is_some()=>3, None => 0, Some(true) => 1, Some(false) => 2 };
            let labels = [tr("混音"), tr("独听人声"), tr("独听伴奏")];
            if let Some(i) = chip_row(ui, "pro-solo", width, &labels, selected).filter(|i| *i != selected) {
                song.work.extra_solo=None;
                song.solo_vocal = match i { 1 => Some(true), 2 => Some(false), _ => None };
                edits.settled = true;
            }
            if song.solo_vocal.is_some() || song.work.extra_solo.is_some() {
                note(ui, width, tr("另一轨已静音，导出也只保留独听轨。"), WARN);
            }
            ui.add_space(6.0);
            let report = song.mix.as_ref().filter(|_| song.finished_current() && !edits.settled).map(|m| &m.1);
            track_heading(ui, width, tr("人声轨"), report.and_then(|m| m.vocal_peaks), song.solo_vocal == Some(false), PEACH);
            let v = s.vocal_trim_db;
            edits.mix(slider(ui, width, "pro-vocal", tr("音量"), &mut s.vocal_trim_db, -12.0..=12.0, 0.5, 0.0, &format!("{v:+.1} dB"), tr("在自动对齐人声和伴奏音量的基础上再加减。")));
            let v = s.studio.vocal_pan;
            edits.mix(slider(ui, width, "pro-pan", tr("声像"), &mut s.studio.vocal_pan, -1.0..=1.0, 0.05, 0.0, &pan_label(v), tr("人声在左右之间的位置。混响和回声仍然铺满两边。")));
            ui.add_space(6.0);
            track_heading(ui, width, tr("伴奏轨"), report.and_then(|m| m.backing_peaks), song.solo_vocal == Some(true), ICE);
            let v = s.studio.backing_db;
            edits.mix(slider(ui, width, "pro-backing", tr("音量"), &mut s.studio.backing_db, -12.0..=6.0, 0.5, 0.0, &format!("{v:+.1} dB"), ""));
            ui.add_space(6.0);

            let v = s.studio.backing_pan;
            edits.mix(slider(ui, width, "pro-backing-pan", tr("声像"), &mut s.studio.backing_pan, -1.0..=1.0, 0.05, 0.0, &pan_label(v), ""));
            ui.add_space(6.0);
            let (moved, error) = crate::backing_voices::section(ui, width, song);
            edits.mix(moved);
            failed = error;
            ui.add_space(6.0);
            heading(ui, width, tr("母带"));
            let labels: Vec<String> = LOUDNESS.iter().map(|l| format!("{l:.0} LUFS")).collect();
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            let selected = LOUDNESS.iter().position(|l| (l - s.studio.target_lufs).abs() < 0.05).unwrap_or(usize::MAX);
            if let Some(i) = chip_row(ui, "pro-loudness", width, &refs, selected) {
                if i != selected {
                    s.studio.target_lufs = LOUDNESS[i];
                    edits.settled = true;
                }
            }
            note(ui, width, tr("响度目标：−14 是流媒体平台常用的标准；−11 更响，但动态更小；−16 更安静，动态更大。"), DIM);
            ui.add_space(4.0);
            let r = block(ui, width, 30.0);
            ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, tr("限制器"), theme::sans(13.5), alpha(TEXT, 0.92));
            if switch(ui, "pro-limiter", pos2(r.right(), r.center().y), s.studio.limiter) {
                s.studio.limiter = !s.studio.limiter;
                edits.settled = true;
            }
            let text = if s.studio.limiter {
                tf!("开：峰值由限制器压住，最多压 {max} dB，响度可以达到目标。", max = format!("{:.0}", ams_render::MAX_LIMITING_DB))
            } else {
                tr("关：只调整整体音量，峰值不超过上限；峰值高的歌可能达不到目标响度。").to_string()
            };
            note(ui, width, &text, DIM);
            let v = s.studio.ceiling_dbtp;
            edits.mix(slider(ui, width, "pro-ceiling", tr("峰值上限"), &mut s.studio.ceiling_dbtp, -3.0..=-0.1, 0.1, -1.0, &format!("{v:.1} dBTP"), tr("真峰值（考虑采样之间的峰）不会超过这里。转成 MP3/AAC 时留 1 dB 更保险。")));
        });
        if let Some(e) = failed {
            self.error(e);
        }
    }
}

/// A card with its title; returns the inside.
pub(crate) fn card(painter: &egui::Painter, rect: Rect, title: &str) -> Rect {
    theme::glass(painter, rect, 26.0);
    let inner = rect.shrink2(vec2(22.0, 20.0));
    painter.text(inner.left_top(), Align2::LEFT_TOP, title, theme::bold(17.0), TEXT);
    inner
}

pub(crate) fn block(ui: &mut Ui, width: f32, height: f32) -> Rect {
    ui.allocate_exact_size(vec2(width, height), Sense::hover()).0
}

/// Whole-track peak hold, not a simulated real-time playback meter.
fn track_heading(ui: &mut Ui, width: f32, label: &str, peak: Option<[f32; 2]>, muted: bool, ink: Color32) {
    let r = block(ui, width, 29.);
    let p = ui.painter();
    let label_rect = p.text(r.left_center(), Align2::LEFT_CENTER, label, theme::bold(13.), if muted { DIM } else { ink });
    if muted || peak.is_none() {
        p.text(r.right_center(), Align2::RIGHT_CENTER, if muted { tr("静音") } else { "—" }, theme::sans(12.), DIM);
        return;
    }
    let peak = peak.unwrap_or_default();
    let db = |v: f32| 20. * v.max(1e-6).log10();
    let value = |v: f32| if v < 1e-6 { "−∞".to_owned() } else { format!("{:+.1}", db(v)) };
    let max = peak[0].max(peak[1]);
    let read = p.text(r.right_center(), Align2::RIGHT_CENTER, format!("{} dBFS", value(max)),
        theme::sans(11.5), if max > 1.0 { WARN } else { TEXT });
    let x = label_rect.right() + 11.;
    let span = read.left() - 9. - x;
    if span > 8. {
        for (i, &v) in peak.iter().enumerate() {
            let y = r.center().y + (i as f32 - 0.5) * 6.;
            let l = pos2(x, y);
            p.line_segment([l, pos2(x + span, y)], Stroke::new(3.0_f32, white(33)));
            let fraction = ((db(v) + 60.) / 60.).clamp(0., 1.);
            if fraction > 0. {
                p.line_segment([l, pos2(x + span * fraction, y)], Stroke::new(3.0_f32, if v > 1.0 { WARN } else { ink }));
            }
        }
    }
    ui.interact(r, ui.id().with(("track-peak", label)), Sense::hover())
        .on_hover_text(format!("{}\nL  {} dBFS    R  {} dBFS", tr("整轨采样峰值 · 母带前"), value(peak[0]), value(peak[1])));
}

pub(crate) fn heading(ui: &mut Ui, width: f32, text: &str) {
    let r = block(ui, width, 22.0);
    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, text, theme::bold(12.0), DIM);
}

pub(crate) fn note(ui: &mut Ui, width: f32, text: &str, colour: Color32) {
    let galley = widgets::wrap(ui.painter(), text, theme::sans(12.0), colour, width);
    let r = block(ui, width, galley.size().y + 6.0);
    ui.painter().galley(r.min, galley, colour);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn slider(ui: &mut Ui, width: f32, id: &str, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, step: f32, rest: f32, shown: &str, tip: &str) -> Moved {
    let r = block(ui, width, 48.0);
    widgets::setting(ui, id, r, label, value, range, step, rest, shown, tip)
}

/// A row of choices laid out downwards; the index clicked.
pub(crate) fn chip_row(ui: &mut Ui, id: &str, width: f32, labels: &[&str], selected: usize) -> Option<usize> {
    // Give each label the width its script needs, with a shared background.
    // Fall back to wrapping in languages that need more space.
    let font = theme::bold(12.5);
    let spans: Vec<f32> = labels.iter().map(|t| widgets::text_width(ui.painter(), t, font.clone())).collect();
    let count = spans.len() as f32;
    let pad = (width - 6.0 - spans.iter().sum::<f32>()) / count;
    if pad >= 10.0 && count > 1.0 && id.starts_with("pro-") {
        let r = block(ui, width, 32.0);
        ui.painter().rect_filled(r, 16., Color32::from_black_alpha(54));
        let mut x = r.left() + 3.;
        let mut picked = None;
        for (i, (&label, span)) in labels.iter().zip(spans).enumerate() {
            let part = Rect::from_min_size(pos2(x, r.top() + 3.), vec2(span + pad, 26.));
            let hit = widgets::click(ui, part, (id, i), true);
            if hit.clicked() { picked = Some(i); }
            let active = i == selected;
            if active || hit.hovered() {
                ui.painter().rect_filled(part, 13., if active { Color32::from_rgb(229, 241, 252) } else { white(27) });
            }
            ui.painter().text(part.center(), Align2::CENTER_CENTER, label, font.clone(),
                if active { Color32::from_rgb(17, 36, 61) } else { TEXT });
            x += span + pad;
        }
        return picked;
    }
    let height = widgets::chips_height(ui.painter(), width, labels);
    let r = block(ui, width, height);
    widgets::chips(ui, id, r.min, width, labels, selected).0
}

/// A value stepped with − and +: −1, 0 or +1.
pub(crate) fn stepper(ui: &mut Ui, id: &str, rect: Rect, label: &str, shown: &str, tip: &str) -> i32 {
    let painter = ui.painter().clone();
    let y = rect.center().y;
    let name = painter.text(pos2(rect.left(), y), Align2::LEFT_CENTER, label, theme::sans(13.5), alpha(TEXT, 0.92));
    ui.interact(name, ui.id().with((id, "tip")), Sense::hover()).on_hover_text(tip);
    let plus = pos2(rect.right() - 10.0, y);
    let value_right = plus.x - 16.0;
    let value = painter.text(pos2(value_right, y), Align2::RIGHT_CENTER, shown, theme::bold(13.5), Color32::WHITE);
    let minus = pos2(value.left() - 14.0, y);
    let mut step = 0;
    if widgets::glyph(ui, (id, "minus"), minus, 11.0, &icons::MINUS, false, true, DIM, "").clicked() {
        step = -1;
    }
    if widgets::glyph(ui, (id, "plus"), plus, 11.0, &icons::PLUS, false, true, DIM, "").clicked() {
        step = 1;
    }
    step
}

/// An on/off switch with its right edge at `right`. True when clicked.
pub(crate) fn switch(ui: &Ui, id: impl Hash, right: Pos2, on: bool) -> bool {
    let rect = Rect::from_min_max(pos2(right.x - 40.0, right.y - 11.0), pos2(right.x, right.y + 11.0));
    let response = widgets::click(ui, rect, id, true);
    let t = ui.ctx().animate_bool_with_time(response.id.with("on"), on, 0.15);
    let painter = ui.painter();
    let fill = Color32::from_rgba_unmultiplied(
        theme::lerp(255.0, ICE.r() as f32, t) as u8,
        theme::lerp(255.0, ICE.g() as f32, t) as u8,
        theme::lerp(255.0, ICE.b() as f32, t) as u8,
        theme::lerp(30.0, 235.0, t) as u8,
    );
    painter.rect_filled(rect, 11.0, fill);
    let knob = pos2(theme::lerp(rect.left() + 11.0, rect.right() - 11.0, t), rect.center().y);
    painter.circle_filled(knob, 8.0, if on { Color32::from_rgb(10, 24, 48) } else { white(200) });
    let response = response.on_hover_text(if on { tr("已开启，点击关闭") } else { tr("已关闭，点击开启") });
    response.clicked()
}

/// The stages as chips in signal order, each with a dot that is lit when
/// the stage is on. `on` and `selected` go by stage number.
fn stage_row(ui: &mut Ui, width: f32, on: &[bool; 8], selected: usize) -> Option<usize> {
    const HEIGHT: f32 = 30.0;
    const GAP: f32 = 6.0;
    let painter = ui.painter().clone();
    let widths: Vec<f32> = STAGE_ORDER.iter().map(|&i| widgets::pill_width(&painter, tr(STAGES[i]), false, HEIGHT) + 12.0).collect();
    // Lay out first, to know the height.
    let mut places = Vec::new();
    let (mut x, mut y) = (0.0, 0.0);
    for w in &widths {
        if x > 0.0 && x + w > width {
            x = 0.0;
            y += HEIGHT + GAP + 8.0;
        }
        places.push((x, y));
        x += w + GAP + 8.0;
    }
    let r = block(ui, width, y + HEIGHT);
    let mut clicked = None;
    for (n, ((x, y), w)) in places.iter().zip(&widths).enumerate() {
        let i = STAGE_ORDER[n];
        let rect = Rect::from_min_size(r.min + vec2(*x, *y), vec2(*w, HEIGHT));
        // An arrow between stages on the same line: the signal's way.
        if n > 0 && places[n - 1].1 == *y {
            let a = pos2(rect.left() - GAP / 2.0 - 4.0, rect.center().y);
            let stroke = Stroke::new(1.3_f32, white(90));
            painter.line_segment([a + vec2(-2.0, -3.5), a + vec2(1.5, 0.0)], stroke);
            painter.line_segment([a + vec2(1.5, 0.0), a + vec2(-2.0, 3.5)], stroke);
        }
        let response = widgets::click(ui, rect, ("pro-stage", i), true);
        let hot = response.hovered();
        let chosen = i == selected;
        let (fill, ink) = if chosen { (white(if hot { 255 } else { 235 }), Color32::from_rgb(10, 24, 48)) } else { (white(if hot { 36 } else { 18 }), TEXT) };
        painter.rect_filled(rect, HEIGHT / 2.0, fill);
        if !chosen {
            painter.rect_stroke(rect, HEIGHT / 2.0, Stroke::new(1.0_f32, white(if hot { 46 } else { 26 })), egui::StrokeKind::Inside);
        }
        let dot = pos2(rect.left() + 14.0, rect.center().y);
        if on[i] {
            painter.circle_filled(dot, 4.0, if chosen { PEACH_DEEP } else { PEACH });
        } else {
            painter.circle_stroke(dot, 3.5, Stroke::new(1.2_f32, alpha(ink, 0.45)));
        }
        painter.text(pos2(rect.left() + 24.0, rect.center().y), Align2::LEFT_CENTER, tr(STAGES[i]), theme::sans(12.5), ink);
        if response.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// Noise reduction in a few words, for the line of measurements.
fn denoise_summary(d: &DenoiseReport) -> String {
    match (d.outcome, d.before_db, d.after_db) {
        (Outcome::Reduced, Some(before), Some(after)) => tf!("降噪 {before} → {after} dBFS", before = format!("{before:.0}"), after = format!("{after:.0}")),
        (Outcome::TooLittlePause, ..) => tr("降噪：停顿太少，没有处理").to_string(),
        _ => tr("降噪：没有需要降的噪声").to_string(),
    }
}

/// What noise reduction measured and did, in a sentence.
fn denoise_note(d: &DenoiseReport) -> String {
    match (d.outcome, d.before_db, d.after_db) {
        // The text stays on the line of `tf!(`: `lang/apply_texts.py` finds
        // texts to translate only there.
        (Outcome::Reduced, Some(before), Some(after)) => {
            let (db, secs) = (format!("{:.1}", before - after), format!("{:.1}", d.pause_secs));
            tf!("不唱的地方，底噪从 {before} 降到 {after} dBFS（低了 {db} dB）。噪声是从 {secs} 秒的停顿里学到的。", before = format!("{before:.0}"), after = format!("{after:.0}"), db = db, secs = secs)
        }
        (Outcome::TooLittlePause, ..) => tr("这条录音几乎没有不唱的地方，学不出噪声是什么样，这次没有降噪。").to_string(),
        _ => tr("不唱的地方几乎是静音，没有需要降的噪声，录音保持原样。").to_string(),
    }
}

/// The noise heard in the pauses, before and after noise reduction: its
/// level in each third of an octave, 20 Hz – 20 kHz on a log scale, the
/// noise as it was in grey and as it is left in peach; the gap between the
/// two is what was taken out. `on`: whether noise reduction is switched on
/// (the report may be of a build from before it was).
fn noise_graph(painter: &egui::Painter, rect: Rect, report: Option<&DenoiseReport>, on: bool) {
    theme::well(painter, rect, 12.0);
    // A strip above for the legend and one below for the frequencies, so
    // that neither is drawn over the curves.
    let plot = Rect::from_min_max(pos2(rect.left() + 12.0, rect.top() + 24.0), pos2(rect.right() - 12.0, rect.bottom() - 18.0));
    let (lo, hi) = (20.0f32.ln(), 20_000.0f32.ln());
    let x_of = |hz: f32| plot.left() + plot.width() * ((hz.ln() - lo) / (hi - lo)).clamp(0.0, 1.0);
    for (hz, label) in [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")] {
        let x = x_of(hz);
        painter.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0_f32, white(14)));
        painter.text(pos2(x, rect.bottom() - 4.0), Align2::CENTER_BOTTOM, label, theme::sans(10.0), FAINT);
    }
    painter.text(pos2(plot.right(), rect.bottom() - 4.0), Align2::RIGHT_BOTTOM, "Hz", theme::sans(10.0), FAINT);
    let Some(r) = report.filter(|r| r.outcome == Outcome::Reduced && r.bands_before.iter().any(|v| v.is_finite())) else {
        let text = match report.map(|r| r.outcome) {
            Some(Outcome::TooLittlePause) => tr("停顿太少，没有学到噪声"),
            Some(_) => tr("停顿处是静音"),
            None if !on => tr("打开降噪后，这里显示停顿处的噪声频谱"),
            None => tr("生成成品后，这里显示停顿处的噪声频谱"),
        };
        let galley = widgets::wrap(painter, text, theme::sans(12.0), FAINT, plot.width() - 40.0);
        painter.galley(plot.center() - galley.size() / 2.0, galley, FAINT);
        return;
    };
    // 60 dB tall, its top a little above the loudest band.
    let loudest = r.bands_before.iter().copied().filter(|v| v.is_finite()).fold(f32::MIN, f32::max);
    let top = ((loudest + 4.0) / 10.0).ceil() * 10.0;
    let bottom = top - 60.0;
    let y_of = |db: f32| plot.bottom() - plot.height() * ((db - bottom) / (top - bottom)).clamp(0.0, 1.0);
    let third = 2f32.powf(1.0 / 6.0);
    let edges = |band: usize| (x_of(band_hz(band) / third), x_of(band_hz(band) * third));
    // Areas first (the bands touch: a third of an octave apart), then the
    // outlines as steps, broken where a band has nothing (above Nyquist).
    for (levels, fill) in [(&r.bands_before, white(14)), (&r.bands_after, alpha(PEACH, 0.26))] {
        for (band, db) in levels.iter().enumerate().filter(|(_, db)| db.is_finite()) {
            let (a, b) = edges(band);
            painter.rect_filled(Rect::from_min_max(pos2(a, y_of(*db)), pos2(b, plot.bottom())), 0.0, fill);
        }
    }
    for (levels, stroke) in [(&r.bands_before, Stroke::new(1.2_f32, white(150))), (&r.bands_after, Stroke::new(1.8_f32, PEACH))] {
        let mut line: Vec<Pos2> = Vec::new();
        for (band, db) in levels.iter().enumerate() {
            if db.is_finite() {
                let (a, b) = edges(band);
                line.extend([pos2(a, y_of(*db)), pos2(b, y_of(*db))]);
            } else if !line.is_empty() {
                painter.add(egui::Shape::line(std::mem::take(&mut line), stroke));
            }
        }
        if !line.is_empty() {
            painter.add(egui::Shape::line(line, stroke));
        }
    }
    for (n, db) in [top - 20.0, top - 40.0].into_iter().enumerate() {
        let y = y_of(db);
        painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0_f32, white(10)));
        // In a short graph the lines are too close for two labels.
        if n == 0 || plot.height() / 3.0 >= 13.0 {
            painter.text(pos2(plot.left() + 2.0, y - 1.0), Align2::LEFT_BOTTOM, format!("{db:.0}").replace('-', "−"), theme::sans(10.0), FAINT);
        }
    }
    // Legend in the strip above: the unit on the left, the two curves on
    // the right with the level of the pauses each stands for.
    let legend_y = rect.top() + 13.0;
    painter.text(pos2(plot.left(), legend_y), Align2::LEFT_CENTER, "dBFS", theme::sans(10.0), FAINT);
    let mut x = plot.right();
    let shown = |db: Option<f32>| db.filter(|v| v.is_finite()).map_or(String::new(), |v| format!(" {v:.0}").replace('-', "−"));
    for (label, colour, db) in [(tr("降噪后"), PEACH, r.after_db), (tr("降噪前"), white(150), r.before_db)] {
        let text = painter.text(pos2(x, legend_y), Align2::RIGHT_CENTER, format!("{label}{}", shown(db)), theme::sans(10.5), DIM);
        let swatch = Rect::from_center_size(pos2(text.left() - 10.0, legend_y), vec2(12.0, 2.5));
        painter.rect_filled(swatch, 1.0, colour);
        x = swatch.left() - 12.0;
    }
}

/// 0 below `lo`, 1 above `hi`, smooth between (on a log scale).
fn smooth_step(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x.ln() - lo.ln()) / (hi.ln() - lo.ln())).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A frequency response, 20 Hz – 20 kHz on a log scale, ±15 dB.
fn response_graph(painter: &egui::Painter, rect: Rect, db_at: impl Fn(f32) -> f32) {
    theme::well(painter, rect, 12.0);
    let plot = rect.shrink2(vec2(12.0, 10.0));
    let (lo, hi) = (20.0f32.ln(), 20_000.0f32.ln());
    let x_of = |hz: f32| plot.left() + plot.width() * (hz.ln() - lo) / (hi - lo);
    let range = 15.0;
    let y_of = |db: f32| plot.center().y - plot.height() / 2.0 * (db / range).clamp(-1.0, 1.0);
    for (hz, label) in [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")] {
        let x = x_of(hz);
        painter.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0_f32, white(14)));
        painter.text(pos2(x + 3.0, plot.bottom() - 1.0), Align2::LEFT_BOTTOM, label, theme::sans(10.0), FAINT);
    }
    for db in [-12.0, -6.0, 6.0, 12.0] {
        let y = y_of(db);
        painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0_f32, white(8)));
    }
    painter.line_segment([pos2(plot.left(), y_of(0.0)), pos2(plot.right(), y_of(0.0))], Stroke::new(1.0_f32, white(26)));
    painter.text(pos2(plot.left() + 2.0, y_of(12.0)), Align2::LEFT_CENTER, "+12", theme::sans(10.0), FAINT);
    painter.text(pos2(plot.left() + 2.0, y_of(-12.0)), Align2::LEFT_CENTER, "−12", theme::sans(10.0), FAINT);
    let points: Vec<Pos2> = (0..=160)
        .map(|i| {
            let hz = (lo + (hi - lo) * i as f32 / 160.0).exp();
            pos2(x_of(hz), y_of(db_at(hz)))
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(2.0_f32, PEACH)));
}

/// Output level against input level (dB), from `floor` to 0, with a
/// marked threshold and, optionally, a measured level.
fn transfer_graph(painter: &egui::Painter, rect: Rect, floor: f32, out_of: impl Fn(f32) -> f32, threshold: Option<(f32, &str)>, measured: Option<(f32, &str)>) {
    theme::well(painter, rect, 12.0);
    let plot = rect.shrink2(vec2(14.0, 12.0));
    // Square, at the left; the rest of the width holds the labels.
    let side = plot.height().min(plot.width());
    let plot = Rect::from_min_size(plot.min, vec2(side, side));
    let to_x = |db: f32| plot.left() + plot.width() * ((db - floor) / -floor).clamp(0.0, 1.0);
    let to_y = |db: f32| plot.bottom() - plot.height() * ((db - floor) / -floor).clamp(0.0, 1.0);
    painter.rect_stroke(plot, 2.0, Stroke::new(1.0_f32, white(16)), egui::StrokeKind::Inside);
    painter.line_segment([pos2(plot.left(), plot.bottom()), pos2(plot.right(), plot.top())], Stroke::new(1.0_f32, white(26)));
    let mut label_y = plot.top() + 6.0;
    let label_x = plot.right() + 14.0;
    if let Some((db, label)) = threshold {
        let x = to_x(db);
        painter.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0_f32, alpha(ICE, 0.5)));
        painter.text(pos2(label_x, label_y), Align2::LEFT_TOP, format!("{label} {db:.0} dBFS"), theme::sans(11.5), ICE);
        label_y += 18.0;
    }
    if let Some((db, label)) = measured {
        let x = to_x(db);
        painter.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0_f32, alpha(WARN, 0.6)));
        painter.text(pos2(label_x, label_y), Align2::LEFT_TOP, format!("{label} {db:.0} dBFS"), theme::sans(11.5), WARN);
        label_y += 18.0;
    }
    painter.text(pos2(label_x, plot.bottom()), Align2::LEFT_BOTTOM, tr("横轴输入，纵轴输出"), theme::sans(10.5), FAINT);
    let _ = label_y;
    let points: Vec<Pos2> = (0..=120)
        .map(|i| {
            let input = floor + -floor * i as f32 / 120.0;
            pos2(to_x(input), to_y(out_of(input)))
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(2.0_f32, PEACH)));
}

/// The echoes of the ping-pong delay: when each comes and how loud, left
/// and right in turn.
fn echo_graph(painter: &egui::Painter, rect: Rect, delay_ms: f32, feedback: f32, mix: f32, on: bool) {
    theme::well(painter, rect, 12.0);
    let plot = rect.shrink2(vec2(14.0, 12.0));
    let span_secs = (delay_ms / 1000.0 * 8.0).clamp(1.0, 4.0);
    let x_of = |secs: f32| plot.left() + plot.width() * (secs / span_secs);
    let mid = plot.center().y;
    painter.line_segment([pos2(plot.left(), mid), pos2(plot.right(), mid)], Stroke::new(1.0_f32, white(20)));
    painter.text(pos2(plot.left(), plot.top()), Align2::LEFT_TOP, tr("左"), theme::sans(10.0), FAINT);
    painter.text(pos2(plot.left(), plot.bottom()), Align2::LEFT_BOTTOM, tr("右"), theme::sans(10.0), FAINT);
    // The dry voice.
    painter.line_segment([pos2(x_of(0.0) + 14.0, mid - plot.height() * 0.45), pos2(x_of(0.0) + 14.0, mid + plot.height() * 0.45)], Stroke::new(3.0_f32, white(200)));
    if !on {
        return;
    }
    // Heights on a dB scale, the dry voice at the top and −40 dB at the line.
    let height_of = |level: f32| plot.height() * 0.45 * ((20.0 * level.max(1e-6).log10() + 40.0) / 40.0).clamp(0.0, 1.0);
    let mut level = mix.max(0.0);
    let fb = feedback.clamp(0.0, 0.9);
    for n in 1..64 {
        let secs = delay_ms / 1000.0 * n as f32;
        if secs > span_secs || level < 0.01 {
            break;
        }
        let x = x_of(secs) + 14.0 * (1.0 - secs / span_secs);
        let h = height_of(level);
        let (a, b) = if n % 2 == 1 { (mid - h, mid) } else { (mid, mid + h) };
        painter.line_segment([pos2(x, a), pos2(x, b)], Stroke::new(3.0_f32, PEACH));
        level *= fb;
    }
    painter.text(pos2(plot.right(), plot.bottom()), Align2::RIGHT_BOTTOM, format!("{span_secs:.1} s · dB"), theme::sans(10.0), FAINT);
}

/// Where the voice sits between left and right.
pub(crate) fn pan_label(pan: f32) -> String {
    let amount = format!("{:.0}", pan.abs() * 100.0);
    if pan.abs() < 0.025 {
        tr("居中").to_string()
    } else if pan < 0.0 {
        tf!("偏左 {amount}", amount = amount)
    } else {
        tf!("偏右 {amount}", amount = amount)
    }
}

#[cfg(test)]
mod tests {
    use super::{pan_label, smooth_step};

    #[test]
    fn the_band_edge_eases_in() {
        assert_eq!(smooth_step(1000.0, 4000.0, 500.0), 0.0);
        assert_eq!(smooth_step(1000.0, 4000.0, 8000.0), 1.0);
        assert!((smooth_step(1000.0, 4000.0, 2000.0) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn the_centre_is_named() {
        assert_eq!(pan_label(0.0), crate::lang::tr("居中"));
    }
}

/// Headless pointer test. Only run with an isolated, prepared singing project.
/// No microphone, output device or user library is needed.
#[test]
#[ignore = "requires an isolated AMS_LIBRARY with a disposable .amsproj and take"]
fn professional_controls_drive_the_rendered_mix() {
    use crate::jobs::{start_prepare, JobEvent};
    use crate::song::Song;
    use egui::{Event, Modifiers, PointerButton};
    use std::{path::PathBuf, time::Duration};

    let root = PathBuf::from(std::env::var_os("AMS_LIBRARY").unwrap());
    assert!(root.join(".sonatina-audio-fixture").is_file());
    let project = root.join("fresh.amsproj");
    assert!(project.join("project.json").is_file());
    ams_engine::silent_output_only();
    let ctx = egui::Context::default();
    let mut app = App::new(crate::app::Launch { lang: Some("zh-Hans".into()), ..Default::default() });
    theme::setup(&ctx, crate::lang::current());
    let job = start_prepare(project, None, None, ctx.clone());
    let loaded = loop {
        match job.rx.recv_timeout(Duration::from_secs(30)).unwrap() {
            JobEvent::Done(v) => break *v,
            JobEvent::Failed(e) => panic!("{e}"),
            JobEvent::Stage { .. } => {}
        }
    };
    app.settings.use_tune_preset("natural");
    app.settings.use_voice_preset("standard");
    app.song = Some(Song::from_loaded(loaded, &app.settings, &ctx).unwrap());
    app.apply(Act::Pro(true), &ctx);
    let frame = |app: &mut App, events| {
        let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1120., 750.))), ..Default::default() };
        let mut acts = vec![];
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.pro_view(ui, Rect::from_min_max(pos2(24., 60.), pos2(1096., 728.)), &mut acts);
            });
        });
        for act in acts { app.apply(act, &ctx); }
        output.shapes
    };
    let locate = |app: &mut App, text: &str| {
        frame(app, vec![]).into_iter().find_map(|s| match s.shape {
            egui::Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() * 0.5),
            _ => None,
        }).unwrap_or_else(|| panic!("missing {text}"))
    };
    let press = |app: &mut App, pos: Pos2| {
        frame(app, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(app, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
        }
    };
    let click = |app: &mut App, label: &str| {
        let at = locate(app, label);
        press(app, at);
    };
    let levels = |app: &mut App| {
        let song = app.song.as_mut().unwrap();
        assert!(song.building() || song.finished_current());
        song.ensure_mix(&app.settings).unwrap().1.clone()
    };
    frame(&mut app, vec![]);
    click(&mut app, "全自动");
    assert_eq!(app.settings.tune_mode, "auto");
    let y = locate(&mut app, "逐句匹配原唱").y;
    press(&mut app, pos2(327., y));
    assert!(!app.settings.studio.auto_reference);
    press(&mut app, pos2(327., y));
    assert_eq!(app.settings.tune_mode, "auto");
    click(&mut app, "B");
    let y = locate(&mut app, "力度").y;
    press(&mut app, pos2(180., y + 26.));
    assert_eq!(app.settings.tune_mode, "custom");
    assert!(app.settings.studio.auto_reference);
    let strength = app.settings.studio.strength;
    assert!((0.3..0.6).contains(&strength));
    click(&mut app, "关");
    assert!(!app.settings.studio.chain.any());
    click(&mut app, "A");
    assert_eq!(app.settings.tune_mode, "auto");
    assert!(app.settings.studio.chain.any());
    click(&mut app, "B");
    assert_eq!(app.settings.studio.strength, strength);
    assert!(!app.settings.studio.chain.any());
    // Change the requested mix several times while the first one is being built.
    click(&mut app, "独听伴奏");
    assert!(levels(&mut app).vocal_peaks.is_none());
    click(&mut app, "独听人声");
    assert!(levels(&mut app).backing_peaks.is_none());
    click(&mut app, "混音");
    let all = levels(&mut app);
    assert!(all.vocal_peaks.is_some() && all.backing_peaks.is_some());
    assert!(app.song.as_ref().unwrap().tuned.as_ref().unwrap().followed_melody);
    // Real user events on the new tabs, persisted snapshots and render routing.
    click(&mut app,"片段循环");
    assert!(app.song.as_ref().unwrap().work.looping);
    click(&mut app,"试听成品");
    // Match App::update: preparing a preview no longer opens a driver
    // inside the button event. Poll the real deck on subsequent frames.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    assert!(app.song.as_ref().unwrap().preview_pending());
    while app.song.as_ref().unwrap().preview_pending() {
        assert!(std::time::Instant::now() < deadline, "preview never started");
        app.song.as_mut().unwrap().tick(&app.settings).unwrap();
        frame(&mut app, vec![]);
        std::thread::sleep(Duration::from_millis(5));
    }
    let deck=app.song.as_ref().unwrap().preview.as_ref().unwrap();
    assert!(deck.is_playing());
    assert_eq!(deck.loop_span(),Some((0.,5.)));
    click(&mut app,"停止试听");
    click(&mut app,"修音版本");
    click(&mut app,"保存版本");
    assert!(!app.song.as_ref().unwrap().work.versions.is_empty());
    click(&mut app,"多轨编排");
    let baseline=app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples.clone();
    click(&mut app,"+ EQ");
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples!=baseline);
    click(&mut app,"旁路");
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples==baseline);
    click(&mut app,"写入点");
    assert_eq!(app.song.as_ref().unwrap().work.arrangement.voice.points.len(),1);
    click(&mut app,"撤销");
    assert!(app.song.as_ref().unwrap().work.arrangement.voice.points.is_empty());
    click(&mut app,"重做");
    assert_eq!(app.song.as_ref().unwrap().work.arrangement.voice.points.len(),1);
    {
        let song=app.song.as_mut().unwrap();
        let imported=song.dir.import(&root.join("fresh.wav"),ams_project::AssetKind::Imported).unwrap();
        song.append_audio(imported).unwrap();
        let l=&mut song.work.arrangement.layers[0];
        l.start=1.5;l.length=3.0;l.offset=0.25;l.pan=-1.;l.strip.send=30.;
        song.save_arrangement().unwrap();
        song.refresh(&app.settings);
    }
    levels(&mut app);
    let active=app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples.clone();
    assert!(active!=baseline);
    let (disk,_)=ams_project::ProjectDir::open(&root.join("fresh.amsproj")).unwrap();
    let data=crate::song::arrangement::Work::load(&disk.project);
    assert_eq!(data.arrangement.layers.len(),1);
    assert_eq!(data.versions.len(),1);
    let y=locate(&mut app,"03").y;
    let x4=locate(&mut app,"00:04.00").x;
    let seconds=(locate(&mut app,"00:08.00").x-x4)/4.;
    let drag=|app:&mut App,p:Pos2,q:Pos2| {
        frame(app,vec![Event::PointerMoved(p)]);
        frame(app,vec![Event::PointerButton{pos:p,button:PointerButton::Primary,pressed:true,modifiers:Modifiers::NONE}]);
        frame(app,vec![Event::PointerMoved(q)]);
        frame(app,vec![Event::PointerButton{pos:q,button:PointerButton::Primary,pressed:false,modifiers:Modifiers::NONE}]);
    };
    drag(&mut app,pos2(x4-2.*seconds,y+27.),pos2(x4-seconds,y+27.));
    let (row,a,b)=app.song.as_ref().unwrap().work.selection.expect("waveform drag");
    assert_eq!(row,2);
    println!("time ruler x4={x4}, scale={seconds}, selected {a}..{b}");
    assert!((a-2.).abs()<0.02 && (b-3.).abs()<0.02);
    click(&mut app,"删除选段");
    levels(&mut app);
    let s=&app.song.as_ref().unwrap().work.arrangement.layers[0].strip;
    assert_eq!(s.ranges.len(),1);
    assert_eq!(s.ranges[0].gain,None);
    assert!((s.ranges[0].start-(a-1.25)).abs()<1e-6);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples!=active);
    click(&mut app,"恢复选段");
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples==active);
    let shortcut=|app:&mut App,key| {
        frame(app,vec![]);
        for pressed in [true,false] {
            frame(app,vec![Event::Key{key,physical_key:None,pressed,repeat:false,modifiers:Modifiers::COMMAND}]);
        }
    };
    shortcut(&mut app,egui::Key::Z);
    levels(&mut app);
    assert_eq!(app.song.as_ref().unwrap().work.arrangement.layers[0].strip.ranges.len(),1);
    shortcut(&mut app,egui::Key::Y);
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().work.arrangement.layers[0].strip.ranges.is_empty());
    let edge=pos2(x4-2.5*seconds+4.,y-4.);
    drag(&mut app,edge,edge+vec2(seconds*0.75,0.));
    let trimmed=&app.song.as_ref().unwrap().work.arrangement.layers[0];
    assert!((trimmed.start-2.25).abs()<0.02 && (trimmed.offset-1.).abs()<0.02,"{trimmed:?}");
    click(&mut app,"撤销");
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples==active);
    println!("selection drag, delete, restore, undo, redo, left trim and undo verified");
    press(&mut app,pos2(24.+15.+38.+12.,y+21.));
    let solo=levels(&mut app);
    assert!(solo.vocal_peaks.is_none() && solo.backing_peaks.is_none());
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples.iter().any(|v|v.abs()>0.01));
    // Mute must also silence a soloed imported track, including its FX return.
    let mute = pos2(24.+15.+9.+12.,y+21.);
    press(&mut app, mute);
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples.iter().all(|v|v.abs()<1e-6));
    press(&mut app, mute);
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples.iter().any(|v|v.abs()>0.01));
    click(&mut app,"混音");
    levels(&mut app);
    click(&mut app,"复制音轨");
    assert_eq!(app.song.as_ref().unwrap().work.arrangement.layers.len(),2);
    click(&mut app,"移除音轨");
    assert_eq!(app.song.as_ref().unwrap().work.arrangement.layers.len(),1);
    click(&mut app,"修音版本");
    click(&mut app,"载入");
    // Loading a snapshot replaces tracks. The first click must leave
    // them untouched until the matching confirmation is pressed.
    assert_eq!(app.song.as_ref().unwrap().work.confirm_load, Some(0));
    assert_eq!(app.song.as_ref().unwrap().work.arrangement.layers.len(), 1);
    click(&mut app,"确认载入");
    assert_eq!(app.song.as_ref().unwrap().work.confirm_load, None);
    levels(&mut app);
    assert!(app.song.as_ref().unwrap().mix.as_ref().unwrap().0.samples==baseline);
    assert!(app.song.as_ref().unwrap().work.arrangement.layers.is_empty());
    let edit=ams_sing::session::NoteEdit{start_secs:0.25,gain_db:1.0,..Default::default()};
    app.notes_change(Change::Set(edit),&mut vec![]);
    let edits=app.song.as_ref().unwrap().edits.clone();
    app.notes_change(Change::Undo,&mut vec![]);
    assert_ne!(app.song.as_ref().unwrap().edits,edits);
    app.notes_change(Change::Redo,&mut vec![]);
    assert_eq!(app.song.as_ref().unwrap().edits,edits);
    println!("studio: loop, EQ, bypass, automation, undo/redo, extra track import, duplicate, delete, reopen manifest, version restore, note redo OK");
    println!("pointer: auto, reference off/on, slider {strength}, FX off, A/B, backing, voice, mix");
}

// Separate process only. The language switch affects all UI in this binary.
#[test]
#[ignore = "requires an isolated AMS_LIBRARY with a disposable .amsproj and take"]
fn professional_layout_matrix() {
    use crate::jobs::{start_prepare,JobEvent};
    use crate::lang::{Lang,set};
    use eframe::egui::epaint::Shape;
    use std::{time::Duration,path::PathBuf};
    let root=PathBuf::from(std::env::var_os("AMS_LIBRARY").unwrap());
    assert!(root.join(".sonatina-audio-fixture").is_file());
    ams_engine::silent_output_only();
    let mut app=App::new(crate::app::Launch{lang:Some("zh-Hans".into()),..Default::default()});
    let ctx=egui::Context::default();
    let job=start_prepare(root.join("fresh.amsproj"),None,None,ctx.clone());
    let loaded=loop {
        match job.rx.recv_timeout(Duration::from_secs(30)).unwrap(){
            JobEvent::Done(v)=>break *v, JobEvent::Failed(e)=>panic!("{e}"),JobEvent::Stage{..}=>{}
        }
    };
    let mut song=crate::song::Song::from_loaded(loaded,&app.settings,&ctx).unwrap();
    let input=song.dir.import(&root.join("fresh.wav"),ams_project::AssetKind::Imported).unwrap();
    let layer_count=song.work.arrangement.layers.len();
    if layer_count==0 {song.append_audio(input).unwrap();}
    song.work.arrangement.layers[0].name="Chorus 01 · Chorus 01 · Chorus 01 · Chorus 01".to_string();
    song.work.arrangement.voice.inserts=vec![crate::song::arrangement::Insert::Peak{hz:1800.,q:1.0,db:2.}];
    song.work.arrangement.voice.points=vec![crate::song::arrangement::Point{time:2.,db:3.,balance:0.,send:30.}];
    song.work.title="Mix 001".into();
    if song.work.versions.is_empty(){song.snapshot(&app.settings).unwrap();}
    app.song=Some(song);
    app.apply(Act::Pro(true),&ctx);
    let mut errors=std::collections::BTreeSet::new();
    let mut count=0;
    for lang in Lang::ALL {
        set(lang);
        let ctx=egui::Context::default();
        theme::setup(&ctx,lang);
        for (width,height) in [(1120.,720.),(1280.,800.),(1600.,900.)] {
            for (tab,row,inspector) in [(1,0,0),(1,2,0),(1,0,1),(1,0,2),(2,0,0),(0,0,0)]{
                let work=&mut app.song.as_mut().unwrap().work;
                work.tab=tab;work.row=row;work.inspector=inspector;
                let area=Rect::from_min_max(pos2(24.,60.),pos2(width-24.,height-22.));
                let split=area.right()-(area.width()*0.305).clamp(286.,390.);
                let mut render=||{
                    ctx.run(egui::RawInput{screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(width,height))),..Default::default()},|ctx|{
                        egui::CentralPanel::default().show(ctx,|ui|{
                            app.pro_view(ui,area,&mut vec![]);
                        });
                    }).shapes
                };
                render();render();
                if std::env::var_os("AMS_PROFILE").is_some() && width==1280. && tab==1 && row==2 && inspector==0 {
                    let mut times = Vec::new();
                    for _ in 0..51 {
                        let start=std::time::Instant::now();
                        let shapes=render();
                        let n=shapes.len();
                        std::hint::black_box(ctx.tessellate(shapes,ctx.pixels_per_point()));
                        times.push((start.elapsed().as_micros(),n));
                    }
                    times.sort_unstable();
                    println!("frame {} {} us {} shapes",lang.code(),times[25].0,times[25].1);
                }
                let mut text=Vec::new();
                let tag=format!("{} {width} {tab}.{row}.{inspector}",lang.code());
                for shape in render() {
                    let clip=shape.clip_rect;
                    if let Shape::Text(t)=shape.shape {
                        // Wrapped labels include indentation for preceding widgets.
                        // Inspect each actual row instead of a box around the indentation.
                        for line in &t.galley.rows {
                        let name=line.text();
                        let r=line.rect.translate(t.pos.to_vec2());
                        if !clip.intersects(r) || name.trim().is_empty(){continue;}
                        if r.min.x<clip.left()-2. || r.max.x>clip.right()+2. || r.min.x<area.left()-1. || r.max.x>area.right()+1.{
                            errors.insert(format!("{tag} x [{name}] {r:?} clip {clip:?}"));
                        }
                        if tab==1 && r.top()>area.top()+89. && r.left()<split-2. && r.right()>split-6. {
                            errors.insert(format!("{tag} gutter [{name}] {r:?}"));
                        }
                        if r.top()>=clip.top()-1. && r.bottom()<=clip.bottom()+1. {
                            for (old,label) in &text {
                                let both=r.intersect(*old);
                                if both.width()>3.5 && both.height()>4.5 {
                                    errors.insert(format!("{tag} overlap [{name}] [{label}] {both:?}"));
                                }
                            }
                            text.push((r,name.to_string()));
                        }
                        }
                    }else if tab==1 {
                        if let Shape::Rect(ref rect)=shape.shape {
                            let r=rect.rect;
                            if r.width()>150. && r.height()<=5. && r.top()>area.top()+90. && r.left()>split && r.right()>area.right()-6. {
                                errors.insert(format!("{tag} fader {r:?}"));
                            }
                        }
                    }
                }
                assert!(text.len()>12,"{tag}");
                count+=1;
            }
        }
    }
    for line in errors.iter().take(90){println!("{line}");}
    println!("{count} layouts, {} geometry issues",errors.len());
    assert!(errors.is_empty());
}
