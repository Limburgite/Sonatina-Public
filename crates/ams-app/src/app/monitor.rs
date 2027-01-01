//! Ear-monitoring effects in the interface: the presets as the singer
//! knows them, the column of keys they are chosen with in the settings
//! console, and the menu of the headphone key on the singing page (opened
//! by the small arrow under the key, or by a right click on it).
//!
//! The sound itself is made in `ams_engine::monitor_fx`; the preset in use
//! is chosen for the whole program there, so the decks need not be told.

use super::{Act, App};
use crate::env::Settings;
use crate::lang::{tk, tr};
use crate::theme::{self, alpha, white, DIM, ICE, TEXT, WARN};
use crate::widgets;
use eframe::egui::{self, pos2, vec2, Align2, Color32, Id, Key, Modifiers, Order, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2};

/// The presets: key in the settings (and in `ams_engine`), name, what it
/// sounds like.
pub(crate) const PRESETS: [(&str, &str, &str); 5] = [
    ("dry", tk("干声"), tk("保留原始音色，无压缩。混响模拟小型房间。")),
    ("ktv", tk("KTV"), tk("明亮饱满，大厅混响加回声")),
    ("studio", tk("录音棚"), tk("近场音色，轻度压缩，小型房间混响")),
    ("distant", tk("悠远"), tk("远场音色，长回声")),
    ("ethereal", tk("空灵"), tk("明亮音色，长混响")),
];

const INK: Color32 = Color32::from_rgb(10, 24, 48);
/// Width of the menu.
const MENU_WIDTH: f32 = 334.0;
/// Between two presets of the menu.
const GAP: f32 = 2.0;
/// The most the voice can be raised in the headphones: 400 %. The engine
/// limits the peaks.
pub(super) const MOST: f32 = 4.0;

pub(super) fn tune_switch(ui: &Ui, s: &mut Settings, row: Rect) -> bool {
    let tip = if s.live.dual {tr("整段录音结束后生成静音副轨，可在多轨中独听。评分使用原声。")}
        else {tr("仅校正耳返，录音和评分保留原声。")};
    let ink = if s.monitor_tune { ICE } else { TEXT };
    let on = widgets::toggle(ui, "live-tune", row.right_center()-vec2(21.,0.), s.monitor_tune,true,tip);
    let (name,font)=widgets::fit_title(ui.painter(),tr("实时修音"),13.,11.,row.width()-49.);
    let rect = ui.painter().text(row.left_center(),Align2::LEFT_CENTER,name,font,ink);
    let label = widgets::click(ui, rect, "live-tune-label", true).on_hover_text(tip);
    if on.clicked() || label.clicked() {
        s.monitor_tune = !s.monitor_tune;
        true
    } else { false }
}

pub(super) fn tune_strength(ui: &Ui, s: &mut Settings, rect: Rect) -> bool {
    let shown = format!("{:.0}%", s.monitor_strength*100.);
    let tip=tr("修音强度控制音高偏差的校正比例。稳定偏高 20 音分时，75% 强度约校正 15 音分。");
    widgets::setting(ui,"live-tune-strength",rect,tr("修音强度"),&mut s.monitor_strength,
        0.05..=1.,0.05,0.75,&shown,tip).changed
}

pub(super) fn tune_modes(ui: &Ui, s: &mut Settings, rect: Rect) -> bool {
    const MODES: [(&str, &str); 3] = [
        (tk("自然修正"), tk("保留滑音与颤音，稳定后修正音高中心。")),
        (tk("快速修正"), tk("快速校正至最近的可用音符，产生明显的修音效果。")),
        (tk("跟随原唱"), tk("播放时跟随原唱旋律，允许跨八度演唱。旋律不可靠或偏差超过 120 音分时保留原声。")),
    ];
    let painter = ui.painter();
    painter.rect_filled(rect, 14., Color32::from_black_alpha(65));
    let before = s.monitor_style;
    let width = rect.width()/3.;
    for (i, (name, tip)) in MODES.into_iter().enumerate() {
        let part = Rect::from_min_size(rect.min + vec2(width*i as f32, 0.), vec2(width, rect.height()));
        let resp = widgets::click(ui, part, ("live-tune-style", i), true).on_hover_text(tr(tip));
        if resp.clicked() {s.monitor_style=i as u8;}
        let selected = before == i as u8;
        if selected || resp.hovered() {
            painter.rect_filled(part.shrink(2.), 12., if selected { ICE } else { white(20) });
        }
        let (label, font) = widgets::fit_title(painter, tr(name), 12.5, 10.5, width - 10.);
        painter.text(part.center(), Align2::CENTER_CENTER, label, font, if selected { INK } else { TEXT });
    }
    before != s.monitor_style
}

impl Settings {
    /// Monitor with another preset: from now on in every deck, with the
    /// amount of space it is meant to have (the reverb knob, which can be
    /// turned from there). The caller passes the new knob to the deck.
    pub fn use_monitor_preset(&mut self, key: &str) {
        if let Some(preset) = ams_engine::monitor_preset(key) {
            self.monitor_preset = preset.key.to_string();
            self.monitor_reverb = preset.ambience;
            ams_engine::choose_monitor_preset(preset.key);
        }
    }
}

/// The presets as a column of keys in `rect`, one row each, the one in use
/// lit (fainter while monitoring is off). The key of the one clicked.
pub(crate) fn rack(ui: &Ui, rect: Rect, current: &str, on: bool) -> Option<&'static str> {
    const ROW: f32 = 24.0;
    const GAP: f32 = 4.0;
    let painter = ui.painter();
    let mut clicked = None;
    for (i, (key, name, blurb)) in PRESETS.iter().enumerate() {
        let row = Rect::from_min_size(pos2(rect.left(), rect.top() + i as f32 * (ROW + GAP)), vec2(rect.width(), ROW));
        let response = widgets::click(ui, row, ("monitor-rack", i), true).on_hover_text(tr(blurb));
        let hot = ui.ctx().animate_bool_with_time(response.id.with("hot"), response.hovered(), 0.12);
        let chosen = *key == current;
        let (fill, ink) = match (chosen, on) {
            (true, true) => (ICE, INK),
            (true, false) => (alpha(ICE, 0.32), TEXT),
            (false, _) => (white(theme::lerp(10.0, 30.0, hot) as u8), if on { TEXT } else { alpha(DIM, 0.8) }),
        };
        painter.rect_filled(row, ROW / 2.0, fill);
        if !chosen {
            painter.rect_stroke(row, ROW / 2.0, Stroke::new(1.0_f32, white(theme::lerp(18.0, 44.0, hot) as u8)), StrokeKind::Inside);
        }
        let font = fitted(painter, tr(name), row.width() - 16.0, 12.5);
        painter.text(row.center(), Align2::CENTER_CENTER, tr(name), font, ink);
        if response.clicked() && !chosen {
            clicked = Some(*key);
        }
    }
    clicked
}

/// Height of [`rack`].
pub(crate) const RACK_HEIGHT: f32 = 5.0 * 24.0 + 4.0 * 4.0;

/// Bold at `size`, or smaller (down to 9.5) until `text` fits in `width`.
fn fitted(painter: &egui::Painter, text: &str, width: f32, size: f32) -> egui::FontId {
    let mut size = size;
    while size > 9.5 && widgets::text_width(painter, text, theme::bold(size)) > width {
        size -= 0.5;
    }
    theme::bold(size)
}

fn open_id() -> Id {
    Id::new("monitor-menu")
}

fn anchor_id() -> Id {
    Id::new("monitor-menu-anchor")
}

fn is_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(open_id()).unwrap_or(false))
}

/// The small arrow under the headphone key drawn just before with the id
/// `head_id`, centred on `head_centre` and `diameter` across, that opens the
/// menu of effects; a right click on the key does the same. While the menu
/// is open, Escape closes it (and nothing else).
pub(crate) fn menu_key(ui: &Ui, head_id: &str, head_centre: Pos2, diameter: f32) {
    let ctx = ui.ctx().clone();
    let head = Rect::from_center_size(head_centre, Vec2::splat(diameter));
    // The key's own response, as `widgets::click` registered it this frame.
    let right_clicked = ctx.read_response(ui.id().with(head_id)).is_some_and(|r| r.secondary_clicked());
    // Hanging from the key's lower right, clear of it: the area that takes
    // the arrow's clicks (registered after the key, so on top of it) starts
    // below the key's own square, so a click anywhere on the key still
    // switches it.
    let radius = diameter / 2.0;
    let centre = head_centre + vec2(radius * 0.6, radius + 8.5);
    let hit = Rect::from_min_max(pos2(centre.x - 10.0, head.bottom() + 0.5), pos2(centre.x + 10.0, centre.y + 10.0));
    let response = widgets::click(ui, hit, (head_id, "menu"), true).on_hover_text(tr("耳返效果、音量和混响"));
    let mut open = is_open(&ctx);
    if response.clicked() || right_clicked {
        open = !open;
        ctx.data_mut(|d| d.insert_temp(open_id(), open));
        if !open {
            ctx.data_mut(|d| d.insert_temp(Id::new("monitor-menu-closed"), true));
        }
    }
    if open && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        open = false;
        ctx.data_mut(|d| {
            d.insert_temp(open_id(), false);
            d.insert_temp(Id::new("monitor-menu-closed"), true);
        });
    }
    if open {
        // Where the menu hangs from, and that the key is on screen now.
        // (Asked first: the context is locked inside `data_mut`.)
        let pass = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| d.insert_temp(anchor_id(), (head.union(hit), pass)));
    }
    let painter = ui.painter();
    let hot = ctx.animate_bool_with_time(response.id.with("hot"), response.hovered() || open, 0.12);
    painter.circle_filled(centre, 8.5, Color32::from_rgb(14, 24, 52));
    painter.circle_stroke(centre, 8.0, Stroke::new(1.2_f32, if open { ICE } else { white(theme::lerp(70.0, 150.0, hot) as u8) }));
    let ink = if open { ICE } else { alpha(TEXT, theme::lerp(0.8, 1.0, hot)) };
    let (dx, dy) = (3.2, if open { -1.6 } else { 1.6 });
    let stroke = Stroke::new(1.4_f32, ink);
    painter.line_segment([centre + vec2(-dx, -dy * 0.6), centre + vec2(0.0, dy)], stroke);
    painter.line_segment([centre + vec2(0.0, dy), centre + vec2(dx, -dy * 0.6)], stroke);
}

fn signal_text(signal: ams_engine::MicSignal) -> Option<&'static str> {
    use ams_engine::MicSignal::*;
    match signal {
        Faint => Some(tr("麦克风声音过小。请靠近麦克风，或在系统设置中调高输入音量。")),
        Nothing => Some(tr("未检测到音频输入。请检查麦克风状态和控制台中的输入设备。")),
        Unknown | Working => None,
    }
}

impl App {
    /// The menu of the headphone key, over everything, while it is open.
    pub(crate) fn monitor_menu(&mut self, ctx: &egui::Context) {
        // Self-checks (`--screen monitor-menu`, `--screen stage-monitor`):
        // open once the song is there.
        let shown_id = Id::new("monitor-menu-shown");
        // `monitor-menu-on`: as it looks while the voice is monitored.
        let posed_on = self.launch.screenshot.is_some() && self.launch.screen.as_deref() == Some("monitor-menu-on");
        if matches!(self.launch.screen.as_deref(), Some("monitor-menu" | "monitor-menu-on" | "stage-monitor")) && self.song.is_some() && !ctx.data(|d| d.get_temp::<bool>(shown_id).unwrap_or(false)) {
            ctx.data_mut(|d| {
                d.insert_temp(shown_id, true);
                d.insert_temp(open_id(), true);
            });
            ctx.request_repaint();
        }
        // Closed since the last frame: keep what was set.
        if ctx.data_mut(|d| d.remove_temp::<bool>(Id::new("monitor-menu-closed")).unwrap_or(false)) {
            self.settings.save(&self.env.library);
        }
        if !is_open(ctx) {
            return;
        }
        // Only under a key drawn this very frame: not over the settings,
        // another page, or a song that has gone.
        let anchor = ctx.data(|d| d.get_temp::<(Rect, u64)>(anchor_id())).filter(|a| a.1 == ctx.cumulative_pass_nr()).map(|a| a.0);
        let blocked = self.show_settings || self.lyrics.is_some() || self.ask.is_some() || self.job.is_some();
        let (Some(anchor), false, Some(_)) = (anchor, blocked, self.song.as_ref()) else {
            if blocked || self.song.is_none() || ctx.data(|d| d.get_temp::<(Rect, u64)>(anchor_id())).is_some() {
                self.close_monitor_menu(ctx);
            }
            return;
        };

        // Laid out first, to know the height.
        let layer = egui::LayerId::new(Order::Foreground, Id::new("monitor-menu-area"));
        let painter = ctx.layer_painter(layer);
        let inner_width = MENU_WIDTH - 36.0;
        let blurbs: Vec<_> = PRESETS.iter().map(|p| widgets::wrap(&painter, tr(p.2), theme::sans(11.5), DIM, inner_width - 40.0)).collect();
        let rows: Vec<f32> = blurbs.iter().map(|g| 28.0 + g.size().y + 5.0).collect();
        let song = self.song.as_ref().expect("checked above");
        let monitoring = self.settings.monitor && song.deck.input_device().is_some();
        let measured = song.deck.monitor_latency_secs().filter(|_| monitoring).or(posed_on.then_some(0.034));
        let (monitoring, armed) = (monitoring || posed_on, self.settings.monitor || posed_on);
        let (status, status_ink) = if self.howled_lately(ctx) { (tr("检测到声反馈，已暂时降低耳返音量。").to_string(), WARN) } else { match (armed, measured) {
            (false, _) if self.settings.monitor_tune => (tr("实时修音已就绪。开启耳返和麦克风后生效。").to_string(), ICE),
            (false, _) => (tr("开启耳返和麦克风后，可通过耳机实时监听人声。").to_string(), DIM),
            (true, None) => (tr("请用耳机监听，扬声器会引起声反馈。打开麦克风后，此处显示测得的监听延迟。").to_string(), WARN),
            (true, Some(secs)) => (tf!("设备报告的延迟约 {n} 毫秒，实际可能更长。请用耳机监听，扬声器会引起声反馈。", n = format!("{:.0}", secs * 1000.0)), WARN),
        } };
        let status_galley = widgets::wrap(&painter, &status, theme::sans(11.5), status_ink, inner_width);
        // Where to go when the voice is late: nothing starts by itself.
        let check_width = widgets::pill_width(&painter, tr("检测耳返"), false, 28.0);
        let late = widgets::wrap(&painter, tr("声音滞后或拖尾？"), theme::sans(12.5), TEXT, inner_width - check_width - 12.0);
        let late_height = late.size().y.max(28.0);
        let fixed = 18.0 + 28.0 + 8.0 + GAP * (rows.len() as f32 - 1.0) + 10.0 + 52.0 * 3.0 + 36.0 + 34.0 + 6.0 + status_galley.size().y + 8.0 + late_height + 16.0;
        let compact = fixed + rows.iter().sum::<f32>() > ctx.screen_rect().height()-16.;
        let rows = if compact { vec![38.; rows.len()] } else { rows };
        let height = fixed + rows.iter().sum::<f32>();

        // Under the key; moved up as far as needed to stay in the window
        // (long translations, a small window).
        let screen = ctx.screen_rect();
        let left = (anchor.center().x - MENU_WIDTH / 2.0).clamp(screen.left() + 8.0, screen.right() - 8.0 - MENU_WIDTH);
        let top = (anchor.bottom() + 8.0).min(screen.bottom() - 8.0 - height).max(screen.top() + 8.0);
        let mut act = None;
        let mut gains_changed = false;
        let mut check = false;
        let area = egui::Area::new(layer.id).order(Order::Foreground).fixed_pos(pos2(left, top)).constrain(false).show(ctx, |ui| {
            let painter = ui.painter().clone();
            let panel = Rect::from_min_size(pos2(left, top), vec2(MENU_WIDTH, height));
            ui.allocate_rect(panel, Sense::click());
            painter.add(egui::epaint::Shadow { offset: [0, 14], blur: 40, spread: 0, color: Color32::from_black_alpha(140) }.as_shape(panel, 20.0));
            theme::slab(&painter, panel, 20.0, Color32::from_rgb(34, 52, 98), Color32::from_rgb(18, 30, 64));
            painter.rect_stroke(panel, 20.0, Stroke::new(1.0_f32, white(34)), StrokeKind::Inside);
            painter.line_segment([pos2(panel.left() + 20.0, panel.top() + 1.0), pos2(panel.right() - 20.0, panel.top() + 1.0)], Stroke::new(1.0_f32, white(60)));
            let inner = panel.shrink2(vec2(18.0, 18.0));

            // Title and the switch.
            let title_y = inner.top() + 12.0;
            painter.text(pos2(inner.left(), title_y), Align2::LEFT_CENTER, tr("耳返效果"), theme::bold(15.0), if monitoring { ICE } else { TEXT });
            if widgets::toggle(ui, "monitor-menu-on", pos2(inner.right() - 21.0, title_y), monitoring, true, tr("麦克风启用后，人声实时传送至耳机，录音期间也可监听。保留未经耳返处理的原始人声。")).clicked() {
                act = Some(Act::Monitor);
            }

            // The presets, each with what it sounds like.
            let mut y = inner.top() + 28.0 + 8.0;
            for (i, ((key, name, _), blurb)) in PRESETS.iter().zip(blurbs).enumerate() {
                let row = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), rows[i]));
                let response = widgets::click(ui, row, ("monitor-menu-preset", i), true);
                let hot = ctx.animate_bool_with_time(response.id.with("hot"), response.hovered(), 0.12);
                let chosen = *key == self.settings.monitor_preset;
                let fill = if chosen { alpha(ICE, 0.16) } else { white(theme::lerp(0.0, 16.0, hot) as u8) };
                painter.rect_filled(row, 12.0, fill);
                if chosen {
                    painter.rect_stroke(row, 12.0, Stroke::new(1.2_f32, alpha(ICE, 0.75)), StrokeKind::Inside);
                }
                let dot = pos2(row.left() + 18.0, row.top() + 17.5);
                if chosen {
                    painter.circle_filled(dot, 4.5, ICE);
                } else {
                    painter.circle_stroke(dot, 4.0, Stroke::new(1.2_f32, white(90)));
                }
                painter.text(pos2(row.left() + 34.0, row.top() + 17.5), Align2::LEFT_CENTER, tr(name), theme::bold(13.5), if chosen { Color32::WHITE } else { TEXT });
                if compact { response.clone().on_hover_text(tr(PRESETS[i].2)); }
                else { painter.galley(pos2(row.left() + 34.0, row.top() + 28.0), blurb, DIM); }
                if response.clicked() && !chosen {
                    self.settings.use_monitor_preset(key);
                    gains_changed = true;
                }
                y += rows[i] + GAP;
            }
            y += 10.0 - GAP;

            // Level and reverb, as in the settings.
            let s = &mut self.settings;
            let shown = format!("{:.0}%", s.monitor_gain * 100.0);
            let moved = widgets::setting(ui, "monitor-menu-gain", Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 52.0)), tr("音量"), &mut s.monitor_gain, 0.0..=MOST, 0.05, 1.0, &shown, tr("最高 400%。音量较高时自动限制峰值，录音不受影响。"));
            gains_changed |= moved.changed;
            y += 52.0;
            let rest = ams_engine::monitor_preset(&s.monitor_preset).map_or(0.2, |p| p.ambience);
            let shown = format!("{:.0}%", s.monitor_reverb * 100.0);
            let moved = widgets::setting(ui, "monitor-menu-reverb", Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 52.0)), tr("混响"), &mut s.monitor_reverb, 0.0..=1.0, 0.05, rest, &shown, tr("调节耳返混响和回声量。设为 0 时关闭，双击恢复预设值。录音不含耳返效果。"));
            gains_changed |= moved.changed;
            y += 52.;
            gains_changed |= tune_switch(ui,s,Rect::from_min_size(pos2(inner.left(),y),vec2(inner.width(),36.)));
            y += 36.;
            gains_changed |= tune_strength(ui,s,Rect::from_min_size(pos2(inner.left(),y),vec2(inner.width(),52.)));
            y += 52.;
            gains_changed |= tune_modes(ui, s, Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(),30.)));
            y += 34. + 6.;
            let status_height = status_galley.size().y;
            painter.galley(pos2(inner.left(), y), status_galley, status_ink);
            y += status_height + 8.0;
            let middle = y + late_height / 2.0;
            painter.galley(pos2(inner.left(), middle - late.size().y / 2.0), late, TEXT);
            check = widgets::pill(ui, "monitor-menu-check", pos2(inner.right() - check_width, middle), 28.0, None, tr("检测耳返"), widgets::Pill::Frost, true).0.clicked();
            panel
        });
        if gains_changed {
            if let Some(song) = &self.song {
                song.apply_gains(&self.settings);
            }
        }
        // A click anywhere else closes it (the key's own click toggles).
        let panel = area.inner;
        let pressed_outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !panel.contains(p) && !anchor.contains(p)));
        if pressed_outside {
            self.close_monitor_menu(ctx);
        }
        if let Some(act) = act {
            self.apply(act, ctx);
        }
        if check {
            self.close_monitor_menu(ctx);
            self.audio_tab.open_check();
            self.show_settings = true;
        }
    }

    /// The monitor was turned down against feedback only just now.
    pub(crate) fn howled_lately(&self, ctx: &egui::Context) -> bool {
        self.howled.is_some_and(|at| ctx.input(|i| i.time) - at < 8.0)
    }

    /// Said while the microphone is open but hardly anything, or nothing at
    /// all, arrives from it. Pauses between lines are not a fault.
    pub(crate) fn mic_notice(&self) -> Option<&'static str> {
        signal_text(self.posed_signal().or_else(|| Some(self.song.as_ref()?.deck.mic_signal()))?)
    }

    /// Self-checks show the notices without a microphone.
    fn posed_signal(&self) -> Option<ams_engine::MicSignal> {
        self.launch.screenshot.as_ref()?;
        match self.launch.screen.as_deref()? {
            "mic-faint" | "stage-mic-faint" | "settings-audio-faint" => Some(ams_engine::MicSignal::Faint),
            "mic-nothing" | "stage-mic-nothing" => Some(ams_engine::MicSignal::Nothing),
            _ => None,
        }
    }

    /// What the singer has to know right now about the sound, one line.
    pub(crate) fn sound_notice(&self, ctx: &egui::Context) -> Option<&'static str> {
        if self.howled_lately(ctx) { return Some(tr("检测到声反馈，已暂时降低耳返音量。")); }
        self.mic_notice()
    }

    fn close_monitor_menu(&mut self, ctx: &egui::Context) {
        ctx.data_mut(|d| {
            d.insert_temp(open_id(), false);
            d.remove::<(Rect, u64)>(anchor_id());
        });
        self.settings.save(&self.env.library);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_live_tune_does_not_arm_the_microphone_or_change_the_preset() {
        let ctx=egui::Context::default();
        theme::setup(&ctx,crate::lang::current());
        let mut s:Settings=serde_json::from_str(r#"{"monitor":false,"monitor_preset":"ktv"}"#).unwrap();
        assert_eq!((s.monitor_tune,s.monitor_strength),(false,0.75));
        let pos=pos2(191.,42.);
        let frame=|s:&mut Settings,events|{
            let input=egui::RawInput{events,screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(330.,130.))),..Default::default()};
            let _=ctx.run(input,|ctx|{
                egui::CentralPanel::default().show(ctx,|ui|{
                    tune_switch(ui,s,Rect::from_center_size(pos2(121.,42.),vec2(182.,55.)));
                    tune_modes(ui, s, Rect::from_min_size(pos2(20.,78.), vec2(288.,30.)));
                });
            });
        };
        frame(&mut s,vec![]);
        for expected in [true,false] {
            frame(&mut s,vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true,false] {
                frame(&mut s,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:Modifiers::NONE}]);
            }
            assert_eq!(s.monitor_tune,expected);
            assert!(!s.monitor);
            assert_eq!(s.monitor_preset,"ktv");
            s=serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(s.monitor_tune,expected);
        }
        assert_eq!(s.monitor_style, 0);
        for expected in [2, 1, 0] {
            let pos = pos2(68.+96.*expected as f32, 93.);
            frame(&mut s, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(&mut s, vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:Modifiers::NONE}]);
            }
            s = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
            assert_eq!(s.monitor_style, expected);
            assert!(!s.monitor && !s.monitor_tune);
        }
    }

    #[test]
    fn a_notice_only_for_a_microphone_that_is_faint_or_silent() {
        use ams_engine::MicSignal::*;
        assert!(signal_text(Unknown).is_none() && signal_text(Working).is_none());
        assert!(signal_text(Faint).is_some() && signal_text(Nothing).is_some());
        assert_ne!(signal_text(Faint), signal_text(Nothing));
    }

    /// The range grew to 400 %; what was set before sounds as it did.
    #[test]
    fn the_level_goes_up_to_four_and_old_settings_keep_theirs() {
        let old: Settings = serde_json::from_str(r#"{"monitor_gain": 2.0}"#).unwrap();
        assert_eq!(old.monitor_gain, 2.0);
        assert_eq!(Settings::default().monitor_gain, 1.0);
        let ctx = egui::Context::default();
        theme::setup(&ctx, crate::lang::current());
        let mut gain = old.monitor_gain;
        let area = Rect::from_min_size(pos2(20.0, 20.0), vec2(298.0, 52.0));
        let frame = |gain: &mut f32, events| {
            let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(340.0, 100.0))), ..Default::default() };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    widgets::setting(ui, "gain", area, "", gain, 0.0..=MOST, 0.05, 1.0, "", "");
                });
            });
        };
        // Only looking at it changes nothing.
        for _ in 0..3 { frame(&mut gain, vec![]); }
        assert_eq!(gain, 2.0);
        // To the far end of the line.
        let end = pos2(area.right() - 1.0, area.top() + 38.0);
        frame(&mut gain, vec![egui::Event::PointerMoved(end)]);
        for pressed in [true, false] {
            frame(&mut gain, vec![egui::Event::PointerButton { pos: end, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
        }
        assert_eq!(gain, 4.0);
    }

    #[test]
    fn the_presets_shown_are_the_presets_heard() {
        let keys: Vec<&str> = PRESETS.iter().map(|p| p.0).collect();
        let engine: Vec<&str> = ams_engine::MONITOR_PRESETS.iter().map(|p| p.key).collect();
        assert_eq!(keys, engine);
        assert_eq!(Settings::default().monitor_preset, "dry");
        // Settings saved before the presets existed: dry, as it sounded.
        let old: Settings = serde_json::from_str(r#"{"monitor": true, "monitor_reverb": 0.35}"#).unwrap();
        assert_eq!((old.monitor_preset.as_str(), old.monitor_reverb), ("dry", 0.35));
        let mut s = Settings::default();
        s.use_monitor_preset("ktv");
        assert_eq!((s.monitor_preset.as_str(), s.monitor_reverb), ("ktv", 0.45));
        s.use_monitor_preset("no such preset");
        assert_eq!(s.monitor_preset, "ktv", "an unknown name changes nothing");
        ams_engine::choose_monitor_preset("dry");
    }
}
