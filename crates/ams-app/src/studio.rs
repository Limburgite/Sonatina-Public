//! The tuning page: the take's score, pitch correction, the finished song
//! (level, alignment, export) and how each line went.

use crate::lang::tr;
use crate::song::exporting::{ExportJob, Output};
use crate::app::{child, clock, key_label, Act, App, Tab, FORMATS};
use crate::icons;
use crate::river::note_name;
use crate::theme::{self, DIM, FAINT, PEACH, TEXT, WARN};
use crate::widgets::{self, Pill};
use ams_sing::vocal_range;
use eframe::egui::{self, pos2, vec2, Align2, Rect, Ui};

impl App {
    pub(crate) fn tune_view(&mut self, ui: &mut Ui, area: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        let has_take = self.song.as_ref().map_or(false, |s| s.take.is_some());
        if !has_take {
            // Nothing to tune yet: say what is needed and how to get it.
            theme::glass(&painter, area, 26.0);
            let c = area.center();
            icons::WAND.stroke(&painter, c - vec2(0.0, 90.0), 40.0, theme::ICE, 1.6);
            painter.text(c - vec2(0.0, 40.0), Align2::CENTER_CENTER, tr("修音 · 评分 · 导出"), theme::bold(24.0), TEXT);
            let (text, label, act) = match &self.song {
                Some(_) => (tr("这首歌还没有演唱录音。先唱一遍，或者导入一段已经录好的人声。"), tr("去演唱"), Act::Stage(true)),
                None => (tr("请先打开歌曲并录制人声，再进行修音。"), tr("打开曲库"), Act::Go(Tab::Library)),
            };
            painter.text(c, Align2::CENTER_CENTER, text, theme::sans(14.5), DIM);
            let width = widgets::pill_width(&painter, label, false, 42.0);
            let (go, _) = widgets::pill(ui, "tune-go", pos2(c.x - width - 6.0, c.y + 56.0), 42.0, None, label, Pill::Solid, true);
            if go.clicked() {
                if matches!(act, Act::Stage(_)) {
                    acts.push(Act::Go(Tab::Sing));
                }
                acts.push(act);
            }
            if widgets::pill(ui, "tune-import", pos2(c.x + 6.0, c.y + 56.0), 42.0, Some(&icons::FOLDER), tr("导入人声文件"), Pill::Frost, self.song.is_some()).0.clicked() {
                acts.push(Act::ImportTake);
            }
            return;
        }

        let gap = 14.0;
        let col = (area.width() - 11.0 * gap) / 12.0;
        let span = |from: usize, to: usize, top: f32, bottom: f32| Rect::from_min_max(pos2(area.left() + from as f32 * (col + gap), top), pos2(area.left() + to as f32 * (col + gap) + col, bottom));
        if self.pro {
            if self.note_view.open {
                self.notes_view(ui, area, acts);
            } else {
                self.pro_view(ui, area, acts);
            }
            return;
        }
        // Three fifths for the cards; in a small window they keep the height
        // their contents need and the list of lines (which scrolls) gives way.
        let split = area.top() + ((area.height() - gap) * 0.60).max(432.0).min(area.height() - gap - 170.0);
        self.score_card(ui, span(0, 3, area.top(), split));
        self.tune_tile(ui, span(4, 7, area.top(), split), "t", acts);
        self.finish_card(ui, span(8, 11, area.top(), split), acts);
        self.lines_card(ui, span(0, 11, split + gap, area.bottom()));
    }

    fn score_card(&self, ui: &Ui, rect: Rect) {
        self.score_tile(ui, rect);
        let Some(song) = &self.song else { return };
        let painter = ui.painter();
        let inner = rect.shrink(22.0);
        let mut facts = Vec::new();
        if let Some((lo, hi)) = song.take.as_ref().and_then(|t| vocal_range(&t.pitch)) {
            facts.push(tf!("用到的音域 {n} – {n2}", n = note_name(lo), n2 = note_name(hi)));
        }
        if song.take_key != 0 {
            facts.push(tf!("在「{n}」下唱的", n = key_label(song.take_key)));
        }
        // Between the title and what score_tile puts at the right.
        let left = inner.left() + widgets::text_width(painter, tr("本次录音"), theme::bold(16.0)) + 14.0;
        let right = song.score.as_ref().map_or(0.0, |s| widgets::text_width(painter, &tf!("对照了 {compared_secs} 秒旋律", compared_secs = format!("{:.0}", s.compared_secs)), theme::sans(11.5)));
        let room = inner.right() - left - right - 16.0;
        if !facts.is_empty() {
            // Beside the title when it fits there; otherwise on its own
            // lines under it, across the whole card.
            let text = facts.join(" · ");
            if widgets::text_width(painter, &text, theme::sans(11.5)) <= room {
                painter.text(pos2(left, inner.top() + 4.0), Align2::LEFT_TOP, &text, theme::sans(11.5), DIM);
            } else {
                widgets::fit_paragraph(painter, Rect::from_min_max(pos2(inner.left(), inner.top() + 25.0), pos2(inner.right(), inner.top() + 57.0)), &text, 11.5, 10.5, DIM);
            }
        }
    }

    /// The finished song: level, format, export, alignment, starting over.
    fn finish_card(&mut self, ui: &mut Ui, rect: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink2(vec2(24.0, 22.0));
        // What goes into the mix is on the pointer, not on the card.
        let title = painter.text(inner.left_top(), Align2::LEFT_TOP, tr("成品"), theme::bold(18.0), TEXT);
        let solo = self.song.as_ref().and_then(|s| s.solo_vocal);
        if let Some(vocal) = solo {
            let label = if vocal { tr("独听人声") } else { tr("独听伴奏") };
            painter.text(pos2(title.right()+10.,title.center().y), Align2::LEFT_CENTER, label, theme::bold(12.), WARN);
        }
        ui.interact(title, ui.id().with("finish-about"), egui::Sense::hover()).on_hover_text(tr("成品包含演唱录音与伴奏，不含原唱。响度目标、限制器与声像可在「专业调整」中设置。"));
        if solo.is_none() && self.song.as_ref().map_or(false, |s| s.building()) {
            painter.text(pos2(title.right() + 10.0, title.center().y), Align2::LEFT_CENTER, tr("正在生成…"), theme::sans(11.5), FAINT);
        }
        let Some(song) = self.song.as_mut() else { return };
        let mut studio = false;
        let mut error = None;
        let mut resing = false;
        let buttons_top = inner.bottom() - 40.0;
        // The format and the export key stay in place at the bottom, under a
        // hairline; what is above scrolls when the card is short.
        let blocked_note = {
            let spec = FORMATS[FORMATS.iter().position(|f| f.0 == self.settings.export_format).unwrap_or(0)].2;
            (spec.needs_ffmpeg() && self.env.ffmpeg.is_none()).then(|| widgets::wrap(&painter, tr("这个格式需要 FFmpeg"), theme::sans(12.0), WARN, inner.width()))
        };
        let dock_height = widgets::format_choice_height(&painter, inner.width(), &self.settings.export_format) + blocked_note.as_ref().map_or(0.0, |g| g.size().y + 6.0);
        let dock = Rect::from_min_max(pos2(inner.left(), buttons_top - 6.0 - dock_height), pos2(inner.right(), buttons_top - 6.0));
        painter.line_segment([pos2(inner.left(), dock.top() - 9.0), pos2(inner.right(), dock.top() - 9.0)], egui::Stroke::new(1.0_f32, theme::white(16)));
        {
            let mut ui = child(ui, dock, "format-dock");
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            if widgets::format_choice(&mut ui, "format", inner.width(), &mut self.settings.export_format) {
                self.settings.save(&self.env.library);
            }
            if let Some(galley) = blocked_note {
                ui.painter().galley(pos2(dock.left(), dock.bottom() - galley.size().y - 2.0), galley, WARN);
            }
        }
        let floor = dock.top() - 12.0;
        let mut body = child(ui, Rect::from_min_max(pos2(inner.left(), inner.top() + 32.0), pos2(inner.right(), floor)), "finish");
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut body, |ui| {
            let width = ui.available_width() - 8.0;
            // Whole rows only: one that would be cut by the line above the
            // format is not drawn until it has been scrolled into view.
            let block = |ui: &mut Ui, height: f32| {
                let r = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover()).0;
                ui.set_opacity(if r.bottom() > floor + 0.5 { 0.0 } else { 1.0 });
                r
            };
            let note = |ui: &mut Ui, text: &str, colour| {
                let galley = widgets::wrap(ui.painter(), text, theme::sans(12.0), colour, width);
                let r = block(ui, galley.size().y + 6.0);
                ui.painter().galley(r.min, galley, colour);
            };
            ui.add_space(2.0);

            let r = block(ui, 52.0);
            let db = self.settings.vocal_trim_db;
            let moved = widgets::setting(ui, "vocal-trim", r, tr("人声音量"), &mut self.settings.vocal_trim_db, -12.0..=12.0, 0.5, 0.0, &format!("{db:+.1} dB"), "");
            if moved.settled {
                // Rebuilt in the background; the preview carries on with it.
                studio = true;
            }
            let r = block(ui, 52.0);
            let ms = self.settings.latency_trim_ms;
            let moved = widgets::setting(
                ui,
                "latency",
                r,
                tr("对齐校正"),
                &mut self.settings.latency_trim_ms,
                -300.0..=500.0,
                5.0,
                0.0,
                &format!("{ms:.0} ms"),
                tr("补偿录音设备延迟。正值使人声提前，负值使人声延后。校准值自动用于后续录音。"),
            );
            if moved.settled {
                song.stop_preview();
                if let Err(e) = song.realign(&self.settings) {
                    error = Some(tf!("重新对齐失败：{e}", e = e));
                }
            }
            if let Some(ms) = song.latency_suggestion() {
                let by = format!("{:.0}", ms.abs());
                let text = if ms > 0.0 {
                    tf!("每一句都晚了约 {ms} 毫秒，这更像是设备延迟，而不是你唱得不齐。", ms = by)
                } else {
                    tf!("每一句都早了约 {ms} 毫秒，这更像是设备延迟，而不是你唱得不齐。", ms = by)
                };
                note(ui, &text, WARN);
                let r = block(ui, 36.0);
                if widgets::pill(ui, "apply-latency", pos2(r.left(), r.center().y), 28.0, None, tr("按此校正并重新评分"), Pill::Frost, r.bottom() <= floor + 0.5).0.clicked() {
                    self.settings.latency_trim_ms = (self.settings.latency_trim_ms + ms).clamp(-300.0, 500.0);
                    if let Err(e) = song.realign(&self.settings) {
                        error = Some(tf!("重新对齐失败：{e}", e = e));
                    }
                }
            }
            if let Some(raw) = song.raw_take.as_ref().filter(|r| r.dropped > 0) {
                note(ui, &tf!("录音期间丢失 {dropped} 个采样点，音频可能出现短暂中断。", dropped = raw.dropped), WARN);
            }

            ui.add_space(4.0);
            let (_, _, spec) = FORMATS[FORMATS.iter().position(|f| f.0 == self.settings.export_format).unwrap_or(0)];
            if let Some(rate @ (96_000 | 192_000)) = spec.sample_rate {
                note(ui, &tf!("从 {from} kHz 重采样至 {to} kHz，不增加源音频细节。",from="48",to=rate/1000), DIM);
            }
            if let Some((_, report)) = &song.mix {
                note(ui, &tf!("人声增益 {vocal_gain_db} dB · 成品时长 {n}", vocal_gain_db = format!("{:+.1}", report.vocal_gain_db), n = clock(report.duration_secs)), DIM);
            }
            if song.take_key != 0 {
                note(ui, &tf!("成品用「{n}」的伴奏：和你唱的时候一样。", n = key_label(song.take_key)), DIM);
            }

        });

        // The main action, and starting over beside it; when both do not
        // fit, starting over shrinks to its icon.
        let (_, label, spec) = FORMATS[FORMATS.iter().position(|f| f.0 == self.settings.export_format).unwrap_or(0)];
        let format = spec.format;
        let busy = self.export_job.is_some();
        let blocked = busy || (spec.needs_ffmpeg() && self.env.ffmpeg.is_none());
        let export_text = tr("导出成品");
        let resing_text = tr("重唱（丢弃这条录音）");
        let resing_tip = tr("这一遍的得分会留作「上一遍」，方便下一遍对比。");
        let y = buttons_top + 20.0;
        let (response, export_width) = widgets::pill(ui, "export", pos2(inner.left(), y), 38.0, Some(&icons::SHARE), export_text, Pill::Solid, !blocked);
        let export = response.clicked();
        let left = inner.left() + export_width + 10.0;
        // The melody as MIDI, keeping room for at least the round "sing again".
        let (midi_width, midi) = crate::midi_export::button(ui, song, pos2(left, y), inner.right() - left - 48.0, inner, &self.env.library, &mut self.settings, self.launch.screen.as_deref(), busy);
        let left = left + midi_width + 10.0;
        let resing_width = widgets::pill_width(&painter, resing_text, true, 38.0);
        let clicked = if left + resing_width <= inner.right() {
            widgets::pill(ui, "resing", pos2(left, y), 38.0, Some(&icons::RESTART), resing_text, Pill::Ghost, true).0.on_hover_text(resing_tip).clicked()
        } else {
            widgets::round(ui, "resing", pos2(left + 19.0, y), 38.0, &icons::RESTART, true, &format!("{resing_text}
{resing_tip}")).clicked()
        };
        resing |= clicked;
        if export {
            let name = tf!("{name} - 我的演唱.{extension}", name = song.name(), extension = format.extension());
            let folder = crate::works::Works::folder(&self.env.library);
            let _ = std::fs::create_dir_all(&folder);
            if let Some(path) = rfd::FileDialog::new().set_directory(&folder).set_file_name(name).add_filter(label, &[format.extension()]).save_file() {
                match ExportJob::new(song, &self.settings, path, Output::Audio(label, spec)) {
                    Ok(job) => self.export_job = Some(job),
                    Err(e) => error = Some(tf!("导出失败：{e}", e = e)),
                }
            }
        } else if let Some(path) = midi {
            match ExportJob::new(song, &self.settings, path, Output::Midi(self.settings.midi_with_original)) {
                Ok(job) => self.export_job = Some(job),
                Err(e) => error = Some(tf!("MIDI 导出失败：{e}", e = e)),
            }
        }
        if resing {
            match song.discard_take() {
                Ok(()) => {
                    song.deck.seek(0.0);
                    self.note_view.forget();
                    self.tab = Tab::Sing;
                    self.stage = true;
                }
                Err(e) => error = Some(tf!("无法丢弃录音：{e}", e = e)),
            }
        }
        if let Some(e) = error {
            self.error(e);
        }
        if studio {
            acts.push(Act::Studio);
        }
    }

    /// Every judged line: time, score, words, and what was noticed.
    fn lines_card(&mut self, ui: &mut Ui, rect: Rect) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink(22.0);
        let title = painter.text(inner.left_top(), Align2::LEFT_TOP, tr("逐句表现"), theme::bold(16.0), TEXT);
        painter.text(pos2(title.right() + 12.0, inner.top() + 4.0), Align2::LEFT_TOP, tr("点时间，从那一句开始听"), theme::sans(11.5), FAINT);
        // Lyrics a little early or late against the singing: nudge them.
        let mut nudge = None;
        if self.song.as_ref().map_or(false, |s| s.has_lyrics() && !s.is_recording()) {
            let y = inner.top() + 9.0;
            let mut right = inner.right();
            for (id, text, secs) in [("later", tr("歌词晚 0.1 秒"), 0.1), ("earlier", tr("歌词早 0.1 秒"), -0.1)] {
                let width = widgets::pill_width(&painter, text, false, 24.0);
                right -= width;
                if widgets::pill(ui, ("lyric-nudge", id), pos2(right, y), 24.0, None, text, Pill::Ghost, true).0.clicked() {
                    nudge = Some(secs);
                }
                right -= 8.0;
            }
        }
        if let (Some(secs), Some(song)) = (nudge, self.song.as_mut()) {
            if let Err(e) = song.shift_lyrics(secs) {
                self.error(tf!("歌词没有保存成功：{e}", e = e));
            }
        }
        let Some(song) = self.song.as_ref() else { return };
        let Some(score) = song.score.as_ref() else { return };
        let previous = song.previous.as_ref();
        let mut jump = None;
        let list = Rect::from_min_max(pos2(inner.left(), inner.top() + 32.0), inner.max);
        let mut ui = child(ui, list, "lines");
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut ui, |ui| {
            for (index, line) in score.lines.iter().enumerate() {
                // The advice is as long as it needs to be: the row grows.
                let across = ui.available_width() - 10.0;
                // Time, grade, score and change, words, advice.
                let words_x = 184.0;
                let width = (across - words_x - 20.0) * 0.42;
                let advice = if !line.recorded { tr("录音没有包含这一句，不参与评分。").to_string() } else if line.score.is_none() { tr("本句无参考旋律，不参与评分。").to_string() } else { line.notes.iter().map(crate::sing::advice_text).collect::<Vec<_>>().join(" ") };
                let advice = widgets::wrap(ui.painter(), &advice, theme::sans(12.5), DIM, across - (words_x + 16.0 + width) - 8.0);
                let (row, _) = ui.allocate_exact_size(vec2(across, (advice.size().y + 14.0).max(34.0)), egui::Sense::hover());
                let painter = ui.painter().clone();
                if ui.rect_contains_pointer(row) {
                    painter.rect_filled(row, 10.0, theme::white(12));
                }
                let y = row.center().y;
                if widgets::pill(ui, ("line", index), pos2(row.left() + 4.0, y), 26.0, None, &clock(line.start), Pill::Frost, true).0.clicked() {
                    jump = Some(line.start);
                }
                match line.score {
                    Some(s) => {
                        // The score in its grade's colour: one scale for both.
                        let grade = ams_sing::Grade::of(s);
                        crate::karaoke::grade_badge(&painter, pos2(row.left() + 86.0, y), Align2::CENTER_CENTER, grade, 11.0);
                        painter.text(pos2(row.left() + 138.0, y), Align2::RIGHT_CENTER, format!("{s:.0}"), theme::bold(15.0), crate::karaoke::grade_colour(grade))
                    }
                    None => painter.text(pos2(row.left() + 138.0, y), Align2::RIGHT_CENTER, "—", theme::sans(15.0), FAINT),
                };
                if let Some(delta) = line.score.zip(previous.and_then(|p| p.line(line.start))).map(|(s, p)| s - p).filter(|d| d.round_ties_even() != 0.0) {
                    painter.text(pos2(row.left() + 146.0, y), Align2::LEFT_CENTER, format!("{delta:+.0}"), theme::sans(11.5), if delta > 0.0 { PEACH } else { DIM });
                }
                let words = if line.text.is_empty() { tr("（无歌词）") } else { line.text.as_str() };
                painter.text(pos2(row.left() + words_x, y), Align2::LEFT_CENTER, widgets::elide(&painter, words, theme::sans(14.0), width), theme::sans(14.0), if line.text.is_empty() { FAINT } else { TEXT });
                painter.galley(pos2(row.left() + words_x + 16.0 + width, y - advice.size().y / 2.0), advice, DIM);
            }
        });
        if let (Some(at), Some(song)) = (jump, self.song.as_mut()) {
            song.stop_preview();
            song.deck.seek((at - 1.0).max(0.0));
            song.deck.play();
            self.tab = Tab::Sing;
        }
    }
}
