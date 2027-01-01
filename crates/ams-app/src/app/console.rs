//! The settings, laid out like a small mixing console. What is heard while
//! singing sits on faders with level meters beside them (the meters show
//! what each track is really sending to the output right now); everything
//! else sits on tiles that show their current state at a glance.
//!
//! The console covers the page with a dark veil: a click on the veil or
//! Escape closes it. The window's own buttons and title row stay usable.

mod audio;
mod check;
pub(super) use audio::AudioTab;
use super::monitor;
use super::App;
use crate::chrome;
use crate::frame;
use crate::icons;
use crate::lang::{self, tr, Lang};
use crate::song::{BACKING, GUIDE};
use crate::theme::{self, alpha, lerp, white, BAD, DIM, ICE, PEACH, TEXT, WARN};
use crate::update;
use crate::widgets::{self, Moved, Pill};
use eframe::egui::epaint::Shadow;
use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, CursorIcon, Id, Key, Order, Painter, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::hash::Hash;

/// What the console asks for once it has been drawn.
#[derive(Default)]
struct Did {
    close: bool,
    realign: bool,
    restart: bool,
    language: bool,
    output: bool,
    input: bool,
    audio: bool,
    check: bool,
    stop_check: bool,
}

type Devices = (Vec<String>, Vec<String>, Option<String>, Option<String>);

struct Route {
    output: String,
    input: String,
    config: ams_engine::AudioConfig,
}

impl Route {
    fn read(s: &crate::env::Settings) -> Self {
        Self { output: s.output_device.clone(), input: s.input_device.clone(), config: s.audio_config() }
    }

    fn put(self, s: &mut crate::env::Settings) {
        s.output_device = self.output;
        s.input_device = self.input;
        s.audio_driver = self.config.driver;
        s.buffer_frames = self.config.frames;
        s.audio_way = self.config.way;
        s.asio_device = self.config.asio;
    }
}

pub(super) struct PendingRoute {
    requested: Route,
    had_mic: bool,
}

const SLOT: Color32 = Color32::from_rgb(4, 8, 22);
const TEAL: Color32 = Color32::from_rgb(98, 204, 172);

impl App {
    // A cross-rate rebuild can span many frames. Persist the old settings
    // until the new endpoint is actually running, even if the console closes.
    pub(super) fn settle_route(&mut self, success: bool) {
        let Some(pending) = self.pending_route.take() else { return };
        if success {
            pending.requested.put(&mut self.settings);
            if let Some(song) = &self.song {
                // A new endpoint can be speakers. Require an explicit opt-in.
                self.settings.monitor = false;
                song.apply_gains(&self.settings);
            }
        } else {
            ams_engine::choose_audio(self.settings.audio_config());
            ams_engine::choose_devices(Some(self.settings.output_device.clone()), Some(self.settings.input_device.clone()));
            self.audio_tab.reset();
            if let Some(song) = self.song.as_mut().filter(|s| pending.had_mic && s.deck.input_device().is_none()) {
                if let Err(e) = song.deck.open_input() {
                    self.settings.monitor = false;
                    song.apply_gains(&self.settings);
                    let mut msg = self.message.take().map(|(_, m)| m).unwrap_or_default();
                    msg.push_str(&format!("\n{}", tf!("无法打开麦克风：{e}", e = e)));
                    self.error(msg);
                }
            }
        }
        self.settings.save(&self.env.library);
    }

    fn heard(&self) -> (f32, f32, bool, f32, f32, bool, f32, u8, f32, crate::env::LiveControls) {
        let s = &self.settings;
        (s.backing_gain, s.guide_gain, s.monitor, s.monitor_gain, s.monitor_reverb, s.monitor_tune, s.monitor_strength, s.monitor_style, s.latency_trim_ms, s.live)
    }

    pub(super) fn settings_window(&mut self, ctx: &egui::Context) {
        let appear = ctx.animate_bool_with_time(Id::new("settings-appear"), self.show_settings, 0.2);
        if !self.show_settings {
            return;
        }
        let screen = ctx.screen_rect();
        let before = self.heard();
        let previous = Route::read(&self.settings);
        // The check of the ways holds the devices as a recording does.
        let recording = self.audio_tab.check.running() || self.song.as_ref().map_or(false, |s| s.is_recording());
        let devices: Devices = self
            .devices
            .get_or_insert_with(|| {
                let (out, inp) = ams_engine::default_devices();
                (ams_engine::output_devices(), ams_engine::input_devices(), out, inp)
            })
            .clone();

        // The meters fall back slowly so that a short peak can be seen.
        let live = match self.song.as_ref() {
            Some(song) => {
                let fresh = [song.deck.track_level(BACKING), song.deck.track_level(GUIDE), song.deck.monitor_level()];
                for (kept, fresh) in self.meters.iter_mut().zip(fresh) {
                    *kept = (*kept * 0.84).max(fresh);
                }
                song.deck.is_playing() || song.deck.input_device().is_some()
            }
            None => {
                self.meters = [0.0; 3];
                false
            }
        };
        if live || self.meters.iter().any(|m| *m > 0.002) {
            frame::animate(ctx);
        }

        let mut did = Did::default();
        let ease = 1.0 - (1.0 - appear).powi(3);
        let size = vec2((screen.width() - 48.0).min(960.0), (screen.height() - 110.0).clamp(520.0, 660.0));
        let panel = Rect::from_center_size(screen.center() + vec2(0.0, 14.0 * (1.0 - ease)), size);
        let quiet = !ctx.memory(|m| m.any_popup_open()) && self.ask.is_none() && !self.closing.prompt;
        egui::Area::new(Id::new("settings-console")).order(Order::Middle).fixed_pos(screen.min).constrain(false).show(ctx, |ui| {
            ui.set_opacity(ease);
            ui.allocate_rect(screen, Sense::hover());
            let veil = ui.interact(screen, ui.id().with("veil"), Sense::click());
            ui.painter().rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(4, 9, 24, 156));
            chrome::title_area(ui, Rect::from_min_size(screen.min, vec2(screen.width(), chrome::TITLE_HEIGHT)));
            ui.interact(panel, ui.id().with("panel"), Sense::click());
            if veil.clicked() || (quiet && ui.input(|i| i.key_pressed(Key::Escape))) {
                did.close = true;
            }
            self.console(ui, panel, recording, &devices, &mut did);
            chrome::window_buttons(ui, screen);
        });

        let changed = before != self.heard();
        if let Some(song) = self.song.as_mut() {
            if changed {
                song.apply_gains(&self.settings);
            }
            if did.realign && !song.is_recording() {
                song.stop_preview();
                if let Err(e) = song.realign(&self.settings) {
                    self.message = Some((true, tf!("重新对齐失败：{e}", e = e)));
                }
            }
        }
        if let Some(why) = if did.restart { self.song_unsaved() } else { None } {
            self.error(why);
        } else if did.restart {
            self.settings.save(&self.env.library);
            match self.updater.restart() {
                Ok(()) => self.exit_now(ctx),
                Err(e) => self.updater.state = update::State::Failed(e),
            }
        }
        if did.audio && !recording {
            ams_engine::choose_audio(self.settings.audio_config());
            did.output=true;
            did.input=false;
        }
        if did.output || did.input {
            ams_engine::choose_devices(Some(self.settings.output_device.clone()), Some(self.settings.input_device.clone()));
        }
        if did.output {
            self.player = None;
            self.pending_route = Some(PendingRoute {
                requested: Route::read(&self.settings),
                had_mic: self.song.as_ref().is_some_and(|s| s.deck.input_device().is_some()),
            });
            previous.put(&mut self.settings);
            let result = self.song.as_mut().map_or(Ok(()), |song| song.change_output(&self.settings));
            if let Err(e) = result {
                self.message = Some((true, tf!("无法打开音频输出设备：{e}", e = e)));
                self.settle_route(false);
            } else if !self.song.as_ref().is_some_and(|s| s.key_busy()) {
                self.settle_route(true);
            }
        } else if did.input {
            if let Some(song) = self.song.as_mut() {
                if song.deck.input_device().is_some() && !song.is_recording() {
                    song.deck.close_input();
                    if let Err(e) = song.deck.open_input() {
                        previous.put(&mut self.settings);
                        ams_engine::choose_devices(Some(self.settings.output_device.clone()), Some(self.settings.input_device.clone()));
                        let mut msg = tf!("无法打开麦克风：{e}", e = e);
                        if let Err(restore) = song.deck.open_input() {
                            msg.push_str(&format!("\n{}", tf!("无法打开麦克风：{e}", e = restore)));
                            self.settings.monitor = false;
                            song.apply_gains(&self.settings);
                        }
                        self.message = Some((true, msg));
                    }
                }
            }
            self.settings.save(&self.env.library);
        }
        if did.check {
            self.prepare_check(ctx.input(|i| i.time));
        }
        if did.stop_check {
            self.stop_measuring();
        }
        if did.language {
            lang::set(Lang::resolve(&self.settings.language));
            theme::set_fonts(ctx, lang::current());
            self.settings.save(&self.env.library);
        }
        if did.close {
            self.stop_measuring();
            self.audio_tab.reset();
            self.show_settings = false;
            self.devices = None;
            self.settings.save(&self.env.library);
        }
    }

    /// The headphones are about to be laid beside the microphone: nothing may
    /// sound from now on, and the monitoring, which would howl there, stays
    /// off until the singer turns it on again. Then some seconds to do it.
    fn prepare_check(&mut self, now: f64) {
        let Some(song) = self.song.as_ref() else { return };
        if let Err(e) = song.deck.check_ready() {
            return self.error(tf!("无法开始检测：{e}", e = e));
        }
        self.quiet_for_check(now);
    }

    fn quiet_for_check(&mut self, now: f64) {
        let Some(song) = self.song.as_mut() else { return };
        song.deck.pause();
        song.stop_preview();
        self.audio_tab.check.prepare(now, self.settings.monitor);
        self.settings.monitor = false;
        song.apply_gains(&self.settings);
        self.settings.save(&self.env.library);
    }

    /// Every way from the microphone to the headphones, one after the other.
    pub(super) fn start_check(&mut self) {
        // The exclusive ways need the devices for themselves.
        self.player = None;
        if let Some(clip) = &mut self.clip {
            clip.stop_preview();
        }
        self.writer.leave_output();
        let Some(song) = self.song.as_mut() else { return };
        song.stop_preview();
        match song.deck.start_check(Some(self.env.library.join("Sonatina audio check.txt"))) {
            Ok(()) => self.audio_tab.check.began(&self.settings),
            Err(e) => self.error(tf!("无法开始检测：{e}", e = e)),
        }
    }

    /// Stop whatever sounds for a measurement. `App::update` goes on asking
    /// the check until the devices are back.
    fn stop_measuring(&mut self) {
        self.audio_tab.check.call_off();
        if let Some(song) = &self.song {
            song.deck.cancel_probe();
            song.deck.cancel_check();
        }
    }

    fn console(&mut self, ui: &mut Ui, panel: Rect, recording: bool, devices: &Devices, did: &mut Did) {
        let painter = ui.painter().clone();
        painter.add(Shadow { offset: [0, 26], blur: 70, spread: 0, color: Color32::from_black_alpha(150) }.as_shape(panel, 24.0));
        theme::slab(&painter, panel, 24.0, Color32::from_rgb(30, 46, 90), Color32::from_rgb(15, 25, 55));
        painter.rect_stroke(panel, 24.0, Stroke::new(1.0_f32, white(30)), StrokeKind::Inside);
        // Light on the top edge, shade under the bottom one.
        painter.line_segment([pos2(panel.left() + 24.0, panel.top() + 1.0), pos2(panel.right() - 24.0, panel.top() + 1.0)], Stroke::new(1.0_f32, white(64)));
        painter.line_segment([pos2(panel.left() + 22.0, panel.bottom() - 1.5), pos2(panel.right() - 22.0, panel.bottom() - 1.5)], Stroke::new(2.0_f32, Color32::from_black_alpha(90)));

        let inner = panel.shrink2(vec2(24.0, 20.0));
        let head = inner.top() + 17.0;
        painter.text(pos2(inner.left() + 2.0, head), Align2::LEFT_CENTER, tr("控制台"), theme::bold(20.0), TEXT);
        // Keep this available without scrolling even at the minimum window size.
        #[cfg(all(windows, target_pointer_width = "64"))]
        {
            let choices = [("ask", tr("每次询问")), ("background", tr("后台运行")), ("exit", tr("直接退出"))];
            let widest = choices.iter().map(|(_, label)| widgets::text_width(&painter,label,theme::sans(14.))).fold(0.0_f32,f32::max);
            let width = (widest + 48.).max(146.);
            let left = inner.right() - 56. - width;
            painter.text(pos2(left - 12.,head), Align2::RIGHT_CENTER, tr("关闭窗口时"), theme::sans(13.), DIM);
            let rect = Rect::from_min_size(pos2(left,head-16.),vec2(width,28.));
            let ui = &mut super::child(ui,rect,"close-behavior-row");
            let current = choices.iter().find(|(k,_)| *k == self.settings.close_behavior).unwrap_or(&choices[0]).1;
            egui::ComboBox::from_id_salt("close-behavior").width(width-6.).selected_text(current).show_ui(ui, |ui| {
                for (key,label) in choices {
                    if ui.selectable_label(self.settings.close_behavior == key,label).clicked() {
                        self.settings.close_behavior = key.into();
                        self.settings.save(&self.env.library);
                    }
                }
            });
        }
        if widgets::round(ui, "settings-close", pos2(inner.right() - 17.0, head), 34.0, &icons::CLOSE, true, "").clicked() {
            did.close = true;
        }
        let body = Rect::from_min_max(pos2(inner.left(), inner.top() + 48.0), inner.max);

        // ── The desk: what is heard while singing ──────────────────────
        const STRIP: f32 = 104.0;
        const NOTE: f32 = 50.0;
        let well = Rect::from_min_size(body.min, vec2(14.0 + STRIP + 10.0 + STRIP + 14.0 + 212.0 + 14.0, body.height()));
        painter.rect_filled(well, 18.0, Color32::from_rgb(10, 17, 42));
        painter.rect_stroke(well, 18.0, Stroke::new(1.0_f32, white(14)), StrokeKind::Inside);
        painter.line_segment([pos2(well.left() + 18.0, well.top() + 1.0), pos2(well.right() - 18.0, well.top() + 1.0)], Stroke::new(2.0_f32, Color32::from_black_alpha(120)));

        let x=inner.left()+widgets::text_width(&painter,tr("控制台"),theme::bold(20.))+32.;
        let tabs=[tr("混音"),tr("修音参数"),tr("音频")];
        let selected=if self.audio_tab.active{2}else{self.tuning_detail as usize};
        let space=well.right()-x;
        // Longer translations can take the spare width of both short tabs.
        let usable=space-12.;
        let middle=(widgets::text_width(&painter,tabs[1],theme::bold(13.))+20.)
            .max(usable/3.).min((usable-144.).max(usable/3.));
        let side=(usable-middle)/2.;
        let mut left=x;
        for (i,title) in tabs.iter().enumerate(){
            let width=if i==1{middle}else{side};
            let rect=Rect::from_min_size(pos2(left,head-15.),vec2(width,30.));
            left+=width+6.;
            if audio::button(ui,rect,["mix-tab","tune-tab","audio-tab"][i],title,true,i==selected){
                if self.audio_tab.active && i!=2 {
                    self.stop_measuring();
                    self.audio_tab.reset();
                }
                self.tuning_detail=i==1;
                self.audio_tab.active=i==2;
            }
        }
        if self.audio_tab.active {
            let notice=self.mic_notice();
            let recording=self.song.as_ref().is_some_and(|s|s.is_recording());
            self.audio_tab.draw(ui,well,&mut self.settings,self.song.as_ref().map(|s|&s.deck),notice,
                recording||self.job.is_some()||self.stems.busy()||self.song.as_ref().is_some_and(|s| s.key_busy()),did);
        } else if self.tuning_detail {
            let auto=self.song.as_ref().and_then(|song|song.monitor_key.map(|s|s.shifted(song.key)));
            live_panel(ui,well,&mut self.settings,auto,recording);
        } else {
        let strips = Rect::from_min_max(pos2(well.left() + 14.0, well.top() + 14.0), pos2(well.right() - 14.0, well.bottom() - 10.0 - NOTE - 96.));
        let first = Rect::from_min_size(strips.min, vec2(STRIP, strips.height()));
        let second = first.translate(vec2(STRIP + 10.0, 0.0));
        let group = Rect::from_min_max(pos2(second.right() + 14.0, strips.top()), strips.max);
        let percent = |v: f32| format!("{:.0}%", v * 100.0);
        let s = &mut self.settings;

        strip(&painter, first);
        label(&painter, pos2(first.center().x, first.top() + 23.0), first.width() - 12.0, tr("伴奏"), TEXT);
        fader(ui, "backing", fader_rect(first, 42.0), &mut s.backing_gain, 1.5, 0.05, 1.0, self.meters[0], true, "");
        value(&painter, first, &percent(s.backing_gain), true);

        strip(&painter, second);
        label(&painter, pos2(second.center().x, second.top() + 23.0), second.width() - 12.0, tr("原唱提示"), TEXT);
        let old_guide = s.guide_gain;
        fader(ui, "guide", fader_rect(second, 42.0), &mut s.guide_gain, 1.0, 0.05, 0.25, self.meters[1], true, tr("原唱仅供演唱时监听，不混入成品。"));
        if old_guide > 0.0 && s.guide_gain == 0.0 {
            s.last_guide_gain = old_guide;
        }
        value(&painter, second, &percent(s.guide_gain), true);

        // Ear monitoring: one switch over its level, its effect and how
        // much of the effect's space is heard.
        strip(&painter, group);
        let on = s.monitor;
        painter.text(pos2(group.left() + 14.0, group.top() + 21.0), Align2::LEFT_CENTER, tr("耳返"), theme::bold(13.0), if on { ICE } else { TEXT });
        if widgets::toggle(ui, "monitor", pos2(group.right() - 35.0, group.top() + 21.0), on, true, tr("麦克风启用后，人声实时传送至耳机，录音期间也可监听。保留未经耳返处理的原始人声。")).clicked() {
            s.monitor = !on;
        }
        let level_col = Rect::from_min_max(group.min, pos2(group.left() + STRIP, group.bottom() - 76.));
        let room_col = Rect::from_min_max(pos2(level_col.right(), group.top()), group.max);
        painter.line_segment([pos2(level_col.right(), group.top() + 40.0), pos2(level_col.right(), group.bottom() - 14.0)], Stroke::new(1.0_f32, white(12)));
        let ink = if on { DIM } else { alpha(DIM, 0.45) };
        label(&painter, pos2(level_col.center().x, group.top() + 51.0), level_col.width() - 12.0, tr("音量"), ink);
        fader(ui, "monitor-gain", fader_rect(level_col, 64.0), &mut s.monitor_gain, monitor::MOST, 0.05, 1.0, if on { self.meters[2] } else { 0.0 }, on, tr("最高 400%。音量较高时自动限制峰值，录音不受影响。"));
        value(&painter, level_col, &percent(s.monitor_gain), on);

        label(&painter, pos2(room_col.center().x, group.top() + 51.0), room_col.width() - 12.0, tr("效果"), ink);
        let rack = Rect::from_min_size(pos2(room_col.left() + 10.0, group.top() + 68.0), vec2(room_col.width() - 20.0, monitor::RACK_HEIGHT));
        if let Some(key) = monitor::rack(ui, rack, &s.monitor_preset, on) {
            s.use_monitor_preset(key);
        }
        let below = rack.bottom() + 14.0;
        painter.line_segment([pos2(room_col.left() + 18.0, below), pos2(room_col.right() - 18.0, below)], Stroke::new(1.0_f32, white(12)));
        label(&painter, pos2(room_col.center().x, below + 18.0), room_col.width() - 12.0, tr("混响"), ink);
        let centre = pos2(room_col.center().x, (below + 64.0).min(group.bottom() - 47.));
        let rest = ams_engine::monitor_preset(&s.monitor_preset).map_or(0.2, |p| p.ambience);
        knob(ui, "monitor-reverb", centre, 27.0, &mut s.monitor_reverb, 0.05, rest, on, tr("调节耳返混响和回声量。设为 0 时关闭，双击恢复预设值。录音不含耳返效果。"));
        painter.text(pos2(centre.x, centre.y + 48.0), Align2::CENTER_CENTER, percent(s.monitor_reverb), theme::bold(15.0), if on { Color32::WHITE } else { alpha(TEXT, 0.4) });

        // Driver timestamps and audio queue estimates, not a physical loopback.
        let measured = self.song.as_ref().filter(|_| on).and_then(|s| s.deck.monitor_latency_secs().map(|secs| (secs, s.deck.monitor_gaps())));
        let foot = group.bottom() - 10.;
        painter.line_segment([pos2(level_col.left() + 18.0, foot - 66.0), pos2(level_col.right() - 18.0, foot - 66.0)], Stroke::new(1.0_f32, white(12)));
        label(&painter, pos2(level_col.center().x, foot - 46.0), level_col.width() - 12.0, tr("延迟"), ink);
        let shown = measured.map_or("—".to_string(), |(secs, _)| format!("{:.0} ms", secs * 1000.0));
        painter.text(pos2(level_col.center().x, foot - 24.0), Align2::CENTER_CENTER, shown, theme::bold(15.0), if measured.is_some() { Color32::WHITE } else { alpha(TEXT, 0.4) });
        if let Some(parts) = self.song.as_ref().filter(|_| on).and_then(|s| s.deck.monitor_latency_parts()) {
            let zone = Rect::from_min_max(pos2(level_col.left(), foot - 64.), pos2(level_col.right(), foot + 5.));
            let rows = [tr("输入设备（麦克风）"), tr("耳返缓冲"), tr("实时修音"), tr("输出设备")];
            let details = rows.iter().zip(parts).map(|(label, seconds)| format!("{label}   {:.1} ms", seconds * 1000.)).collect::<Vec<_>>().join("\n");
            let gaps = measured.map_or(0, |m| m.1);
            let summary = format!("{}   ≈ {:.1} ms", tr("延迟"), parts.iter().sum::<f64>() * 1000.);
            ui.interact(zone, ui.id().with("monitor-delay-breakdown"), Sense::hover())
                .on_hover_text(format!("{details}\n{summary}\n{}", tf!("断过 {n} 次", n = gaps)));
        }
        if let Some((_, gaps)) = measured.filter(|m| m.1 > 0) {
            label(&painter, pos2(level_col.center().x, foot - 4.0), level_col.width() - 12.0, &tf!("断过 {n} 次", n = gaps), WARN);
        }

        let row = Rect::from_min_size(pos2(strips.left(), strips.bottom()+7.), vec2(strips.width(), 55.));
        painter.rect_filled(row, 13., alpha(ICE, if s.monitor_tune { 0.12 } else { 0.055 }));
        monitor::tune_switch(ui, s, Rect::from_min_size(row.min + vec2(14.,0.), vec2(182.,row.height())));
        monitor::tune_strength(ui, s, Rect::from_min_max(row.min + vec2(216.,3.),row.max-vec2(12.,0.)));

        let modes = Rect::from_min_size(pos2(strips.left(), row.bottom()+4.), vec2(strips.width(), 30.));
        monitor::tune_modes(ui, s, modes);

        // One line under the desk says what matters about monitoring; the
        // whole explanation is one hover away.
        let note = Rect::from_min_max(pos2(strips.left() + 2.0, modes.bottom() + 8.0), pos2(strips.right() - 2.0, well.bottom() - 8.0));
        let (text, colour, full) = match (on, measured) {
            (false, _) if s.monitor_tune => (tr("实时修音已就绪。开启耳返和麦克风后生效。").to_string(), ICE, if s.live.dual {tr("整段录音结束后生成静音副轨，可在多轨中独听。评分使用原声。")} else {tr("仅校正耳返，录音和评分保留原声。")}.to_string()),
            (false, _) => (tr("开启耳返和麦克风后，可通过耳机实时监听人声。").to_string(), DIM, tr("麦克风启用后，人声实时传送至耳机，录音期间也可监听。保留未经耳返处理的原始人声。").to_string()),
            (true, None) => (tr("请用耳机监听，扬声器会引起声反馈。打开麦克风后，此处显示测得的监听延迟。").to_string(), WARN, tr("打开麦克风后生效（包括录音时），此处会显示测得的监听延迟。请用耳机监听：使用扬声器时，麦克风会拾取扬声器的声音，形成声反馈。蓝牙耳机延迟较大，建议使用有线耳机。").to_string()),
            (true, Some((secs, 0))) => (
                tr("请用耳机监听，扬声器会引起声反馈。蓝牙耳机另有 100–300 毫秒延迟，建议使用有线耳机。").to_string(),
                WARN,
                tf!("当前监听延迟约 {n} 毫秒（输入、输出设备报告的缓冲延迟加上处理等待）。蓝牙耳机另有 100–300 毫秒延迟，建议使用有线耳机。请用耳机监听：使用扬声器时，麦克风会拾取扬声器的声音，形成声反馈。", n = format!("{:.0}", secs * 1000.0)),
            ),
            (true, Some((secs, gaps))) => (
                tr("请用耳机监听，扬声器会引起声反馈。蓝牙耳机另有 100–300 毫秒延迟，建议使用有线耳机。").to_string(),
                WARN,
                tf!("当前监听延迟约 {n} 毫秒；出现过 {gaps} 次缓冲欠载（声音断续，多因电脑负载过高）。建议使用有线耳机；扬声器监听会引起声反馈。", n = format!("{:.0}", secs * 1000.0), gaps = gaps),
            ),
        };
        ui.interact(note, ui.id().with("monitor-note"), Sense::hover()).on_hover_text(full);
        widgets::fit_paragraph(&painter, note, &text, 12.0, 11.0, alpha(colour, 0.9));

        }
        // ── Everything else, on tiles ──────────────────────────────────
        let right = Rect::from_min_max(pos2(well.right() + 16.0, body.top()), body.max);
        // What this computer has: one strip of lights under the tiles, the
        // details a hover away, so the tiles above fit without scrolling.
        let lights = self.lights();
        let strip = Rect::from_min_max(pos2(right.left(), right.bottom() - light_rows(&painter, right.width(), &lights).1), right.max);
        if status_strip(ui, strip, &lights) {
            self.ask = Some(super::Ask::About);
        }
        let right = Rect::from_min_max(right.min, pos2(right.right(), strip.top() - 12.0));
        let mut tiles = super::child(ui, right, "settings-tiles");
        let scrolled = egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut tiles, |ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 12.0);
            let width = right.width();
            ui.set_width(width);
            self.tiles(ui, width, recording, devices, did);
        });
        // More below: the tiles fade into the panel instead of being cut.
        let below = scrolled.content_size.y - scrolled.inner_rect.height() - scrolled.state.offset.y;
        if below > 2.0 {
            // The panel's own colour at that height (see the slab above).
            let at = |y: f32| {
                let t = ((y - panel.top()) / panel.height()).clamp(0.0, 1.0);
                let mix = |a: f32, b: f32| (a + (b - a) * t).round() as u8;
                Color32::from_rgb(mix(30.0, 15.0), mix(46.0, 25.0), mix(90.0, 55.0))
            };
            let (top, bottom) = (right.bottom() - 34.0, right.bottom() + 1.0);
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(pos2(right.left(), top), Color32::TRANSPARENT);
            mesh.colored_vertex(pos2(right.right(), top), Color32::TRANSPARENT);
            mesh.colored_vertex(pos2(right.left(), bottom), at(bottom));
            mesh.colored_vertex(pos2(right.right(), bottom), at(bottom));
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(1, 2, 3);
            painter.add(egui::Shape::mesh(mesh));
        }
    }

    fn tiles(&mut self, ui: &mut Ui, width: f32, recording: bool, devices: &Devices, did: &mut Did) {
        let half = (width - 12.0) / 2.0;
        let pair = |ui: &mut Ui, height: f32| {
            let (row, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            (Rect::from_min_size(row.min, vec2(half, height)), Rect::from_min_max(pos2(row.right() - half, row.top()), row.max))
        };

        // How far the take is moved against the backing.
        let (row, _) = ui.allocate_exact_size(vec2(width, 88.0), Sense::hover());
        let painter = ui.painter().clone();
        tile(&painter, row, 0.0);
        painter.text(pos2(row.left() + 16.0, row.top() + 21.0), Align2::LEFT_CENTER, tr("对齐校正"), theme::sans(13.0), DIM);
        let trim = &mut self.settings.latency_trim_ms;
        let y = row.top() + 21.0;
        let plus = pos2(row.right() - 22.0, y);
        let shown = format!("{:.0} ms", *trim);
        let font = theme::bold(15.0);
        let shown_width = widgets::text_width(&painter, &shown, font.clone()).max(widgets::text_width(&painter, "-300 ms", font.clone()));
        painter.text(pos2(plus.x - 16.0, y), Align2::RIGHT_CENTER, &shown, font, Color32::WHITE);
        if widgets::glyph(ui, "trim-minus", pos2(plus.x - 30.0 - shown_width, y), 11.0, &icons::MINUS, false, *trim > -300.0, DIM, "").clicked() {
            *trim = (*trim - 5.0).max(-300.0);
            did.realign = true;
        }
        if widgets::glyph(ui, "trim-plus", plus, 11.0, &icons::PLUS, false, *trim < 500.0, DIM, "").clicked() {
            *trim = (*trim + 5.0).min(500.0);
            did.realign = true;
        }
        let scale = Rect::from_min_max(pos2(row.left() + 16.0, row.top() + 42.0), pos2(row.right() - 16.0, row.bottom() - 14.0));
        did.realign |= ruler(ui, "trim", scale, trim, -300.0, 500.0, 5.0, 0.0, tr("补偿录音设备延迟。正值使人声提前，负值使人声延后。校准值自动用于后续录音。")).settled;

        // Devices: a row each, so that their names have room. The bars show
        // what is being sent out and what the microphone hears right now.
        let (outputs, inputs, default_out, default_in) = devices;
        let (row, _) = ui.allocate_exact_size(vec2(width, 150.0), Sense::hover());
        tile(ui.painter(), row, 0.0);
        let (top, bottom) = (Rect::from_min_max(row.min, pos2(row.right(), row.center().y)), Rect::from_min_max(pos2(row.left(), row.center().y), row.max));
        let sent = self.song.as_ref().map(|_| self.meters.iter().fold(0.0f32, |a, b| a.max(*b)));
        let locked = recording || self.job.is_some() || self.song.as_ref().is_some_and(|s|
            s.key_busy() || s.deck.probe_state()==ams_engine::ProbeState::Running || s.deck.audio_status().0==3);
        did.output = device(ui, top.translate(vec2(0.0, 3.0)), "output-device", tr("输出设备"), &mut self.settings.output_device, outputs, default_out, !locked, sent);
        let mic = self.song.as_ref().and_then(|s| s.deck.input_device().map(|_| self.mic_level));
        did.input = device(ui, bottom.translate(vec2(0.0, -3.0)), "input-device", tr("输入设备（麦克风）"), &mut self.settings.input_device, inputs, default_in, !locked, mic);
        for (current, names) in [(&self.settings.output_device, outputs), (&self.settings.input_device, inputs)] {
            if !current.is_empty() && !names.contains(current) {
                ui.add(egui::Label::new(RichText::new(tf!("没有找到「{name}」，正在使用系统默认设备。", name = current.clone())).color(WARN).small()).wrap());
            }
        }
        if self.song.as_ref().is_some_and(|s| s.is_recording()) {
            ui.label(RichText::new(tr("录音时不能切换设备。")).color(DIM).small());
        }

        // Language and motion.
        let (a, b) = pair(ui, 80.0);
        let painter = ui.painter().clone();
        tile(&painter, a, 0.0);
        painter.text(pos2(a.left() + 16.0, a.top() + 21.0), Align2::LEFT_CENTER, tr("界面语言"), theme::sans(13.0), DIM);
        let shown = match Lang::from_code(&self.settings.language) {
            Some(lang) => lang.name().to_string(),
            None => tr("跟随系统").to_string(),
        };
        {
            let ui = &mut super::child(ui, Rect::from_min_max(pos2(a.left() + 12.0, a.top() + 38.0), pos2(a.right() - 12.0, a.bottom() - 8.0)), "language-box");
            egui::ComboBox::from_id_salt("language").width(a.width() - 24.0).selected_text(shown).show_ui(ui, |ui| {
                let mut pick = |ui: &mut Ui, value: &str, text: &str| {
                    if ui.selectable_label(self.settings.language == value, text).clicked() {
                        self.settings.language = value.to_string();
                        did.language = true;
                    }
                };
                pick(ui, "auto", &tf!("跟随系统（{name}）", name = Lang::system().name()));
                for lang in Lang::ALL {
                    pick(ui, lang.code(), lang.name());
                }
            });
        }
        let whole = widgets::click(ui, b, "motion-tile", true).on_hover_text(tr("停用后，窗口空闲时停止背景动画以降低功耗。"));
        let hot = ui.ctx().animate_bool_with_time(whole.id.with("hot"), whole.hovered(), 0.14);
        tile(&painter, b, hot);
        let motion = self.settings.motion;
        let name = Rect::from_min_max(pos2(b.left() + 16.0, b.top() + 11.0), pos2(b.right() - 70.0, b.top() + 46.0));
        widgets::fit_paragraph(&painter, name, tr("背景缓慢流动"), 13.0, 11.5, DIM);
        let switch = widgets::toggle(ui, "motion", pos2(b.right() - 37.0, b.top() + 21.0), motion, true, "");
        if whole.clicked() || switch.clicked() {
            self.settings.motion = !motion;
        }
        painter.text(pos2(b.left() + 16.0, b.top() + 60.0), Align2::LEFT_CENTER, if motion { tr("开") } else { tr("关") }, theme::bold(16.0), if motion { TEXT } else { DIM });

        // Updates: what runs now, and the key that looks for a newer one.
        let check = tr("检查更新");
        let key = widgets::pill_width(&painter, check, false, 32.0);
        let named = key <= width * 0.5;
        let key = if named { key } else { 32.0 };
        let (state, colour) = match &self.updater.state {
            update::State::Idle => (String::new(), DIM),
            update::State::Checking => (tr("正在检查…").to_string(), DIM),
            update::State::Latest => (tr("已是最新版本。").to_string(), ICE),
            update::State::Newer(release) => (tf!("有新版本 {ver}（{date} 发布）。", ver = release.version, date = release.date), PEACH),
            update::State::Downloading { .. } => (tr("正在下载…").to_string(), DIM),
            update::State::Ready { .. } => (tr("重启后完成更新").to_string(), ICE),
            update::State::Failed(_) => (tr("没有成功，见下方").to_string(), WARN),
        };
        // Two or three short texts, centred as a block.
        let room = width - key - 46.0;
        let mut texts = vec![
            (0.0, painter.layout(tr("更新").to_string(), theme::sans(13.0), DIM, room)),
            (0.0, painter.layout(tf!("当前版本 {ver}", ver = update::Version::current()), theme::bold(14.5), TEXT, room)),
        ];
        if !state.is_empty() {
            texts.push((12.0, painter.layout(state, theme::sans(12.0), colour, room - 12.0)));
        }
        let height = texts.iter().map(|(_, g)| g.size().y + 4.0).sum::<f32>() - 4.0;
        let (b, _) = ui.allocate_exact_size(vec2(width, (height + 28.0).max(84.0)), Sense::hover());
        tile(&painter, b, 0.0);
        if self.scroll_to_update {
            ui.scroll_to_rect(b, Some(Align::Center));
        }
        let mut y = b.center().y - height / 2.0;
        for (indent, galley) in texts {
            if indent > 0.0 {
                painter.circle_filled(pos2(b.left() + 20.0, y + 8.0), 3.5, colour);
            }
            let height = galley.size().y;
            painter.galley(pos2(b.left() + 16.0 + indent, y), galley, TEXT);
            y += height + 4.0;
        }
        let idle = !self.updater.busy();
        let pressed = if named {
            widgets::pill(ui, "check-update", pos2(b.right() - 16.0 - key, b.center().y), 32.0, None, check, Pill::Frost, idle).0
        } else {
            widgets::round(ui, "check-update", pos2(b.right() - 32.0, b.center().y), 32.0, &icons::RESTART, idle, check)
        };
        if pressed.on_hover_text(tr("只在你点「检查更新」时联网：从 limburgite.com 读取版本信息并核对签名，下载的安装包会先核对 SHA-256 和组件清单。不会发送你的歌曲、录音或设置。")).clicked() {
            self.updater.check(ui.ctx());
        }
        if matches!(self.updater.state, update::State::Newer(_) | update::State::Downloading { .. } | update::State::Ready { .. } | update::State::Failed(_)) {
            sheet(ui, width, |ui, inner| did.restart |= self.update_detail(ui, inner, recording));
        }
        // A damaged part of the program, and how to repair it.
        if self.env.damage_text().is_some() || self.repairing.is_some() {
            sheet(ui, width, |ui, _| self.repair_sheet(ui));
        }

    }
}

/// The plate one channel sits on.
fn strip(painter: &Painter, rect: Rect) {
    painter.rect_filled(rect, 14.0, white(9));
    painter.rect_stroke(rect, 14.0, Stroke::new(1.0_f32, white(15)), StrokeKind::Inside);
    painter.line_segment([pos2(rect.left() + 14.0, rect.top() + 1.0), pos2(rect.right() - 14.0, rect.top() + 1.0)], Stroke::new(1.0_f32, white(26)));
}

/// A tile of the right-hand side; `hot` is 0..1 while the pointer is on one
/// that can be clicked.
fn tile(painter: &Painter, rect: Rect, hot: f32) {
    painter.rect_filled(rect, 16.0, white(lerp(11.0, 19.0, hot) as u8));
    let edge = if hot > 0.0 { alpha(ICE, lerp(0.10, 0.45, hot)) } else { white(20) };
    painter.rect_stroke(rect, 16.0, Stroke::new(1.0_f32, edge), StrokeKind::Inside);
    painter.line_segment([pos2(rect.left() + 16.0, rect.top() + 1.0), pos2(rect.right() - 16.0, rect.top() + 1.0)], Stroke::new(1.0_f32, white(30)));
}

/// A tile as tall as what is put in it, laid out by egui. The closure gets
/// the width it can use.
fn sheet(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui, f32)) {
    let inner = width - 32.0;
    let drawn = egui::Frame::new().fill(white(11)).stroke(Stroke::new(1.0_f32, white(20))).corner_radius(16.0).inner_margin(egui::Margin::symmetric(16, 12)).show(ui, |ui| {
        ui.set_width(inner);
        add(ui, inner);
    });
    let rect = drawn.response.rect;
    ui.painter().line_segment([pos2(rect.left() + 16.0, rect.top() + 1.0), pos2(rect.right() - 16.0, rect.top() + 1.0)], Stroke::new(1.0_f32, white(30)));
}

/// A channel's name, centred on `centre`: on one line if it fits, else set
/// a little smaller on two.
fn label(painter: &Painter, centre: Pos2, width: f32, text: &str, colour: Color32) {
    let mut size = 12.5;
    loop {
        let font = theme::bold(size);
        let galley = painter.layout(text.to_string(), font.clone(), colour, width);
        // A word wider than the strip would be broken in the middle.
        let fits = galley.rows.len() <= 2 && text.split_whitespace().all(|word| widgets::text_width(painter, word, font.clone()) <= width);
        if fits || size <= 10.0 {
            let mut y = centre.y - galley.size().y / 2.0;
            for row in &galley.rows {
                let line: String = row.glyphs.iter().map(|g| g.chr).collect();
                let height = row.rect.height();
                painter.text(pos2(centre.x, y + height / 2.0), Align2::CENTER_CENTER, widgets::elide(painter, line.trim(), font.clone(), width), font.clone(), colour);
                y += height;
            }
            return;
        }
        size -= 0.5;
    }
}

/// Where the fader of a strip goes: below its labels (`top` from the
/// strip's top edge), above its value.
fn fader_rect(strip: Rect, top: f32) -> Rect {
    Rect::from_min_max(pos2(strip.center().x - 30.0, strip.top() + top), pos2(strip.center().x + 30.0, strip.bottom() - 38.0))
}

/// A channel's value, under its fader.
fn value(painter: &Painter, strip: Rect, text: &str, enabled: bool) {
    painter.text(pos2(strip.center().x, strip.bottom() - 20.0), Align2::CENTER_CENTER, text, theme::bold(15.0), if enabled { Color32::WHITE } else { alpha(TEXT, 0.4) });
}

/// How much of a meter a level lights: 0 at −54 dB and below, 1 at full
/// scale.
fn lit(level: f32) -> f32 {
    if level <= 0.002 {
        0.0
    } else {
        ((20.0 * level.log10() + 54.0) / 54.0).clamp(0.0, 1.0)
    }
}

/// A fader: a cap on a slot, 0 at the bottom and `hi` at the top, with a
/// level meter beside it. Dragging or clicking sets the value, the wheel
/// and the arrow keys (while the pointer is on it) move it by `step`, a
/// double click puts it back to `rest`, which is marked beside the slot.
#[allow(clippy::too_many_arguments)]
fn fader(ui: &Ui, id: impl Hash + Copy, rect: Rect, value: &mut f32, hi: f32, step: f32, rest: f32, level: f32, enabled: bool, tip: &str) -> Moved {
    let before = *value;
    let mut settled = false;
    let (top, bottom) = (rect.top() + 16.0, rect.bottom() - 16.0);
    let x = rect.left() + 28.0;
    let snap = |v: f32| ((v / step).round() * step).clamp(0.0, hi);
    let y_of = |v: f32| bottom - (v / hi).clamp(0.0, 1.0) * (bottom - top);
    let response = ui.interact(rect, ui.id().with((id, "fader")), if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let response = if tip.is_empty() { response } else { response.on_hover_text(tip) };
    if response.double_clicked() {
        *value = rest;
        settled = true;
    } else if let Some(pointer) = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked()) {
        *value = snap((bottom - pointer.y) / (bottom - top) * hi);
        settled |= response.clicked();
    }
    if response.drag_stopped() {
        settled = true;
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        let (down, up, wheel) = ui.input(|i| (i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::ArrowRight), i.raw_scroll_delta.y));
        let steps = up as i32 - down as i32 + if wheel > 0.0 { 1 } else if wheel < 0.0 { -1 } else { 0 };
        if steps != 0 {
            *value = snap(*value + steps as f32 * step);
            settled = true;
        }
    }

    let mut painter = ui.painter().clone();
    if !enabled {
        painter.multiply_opacity(0.38);
    }
    // Scale, with the resting value marked.
    for i in 0..=8 {
        let y = y_of(hi * i as f32 / 8.0);
        let long = i % 2 == 0;
        painter.line_segment([pos2(x - if long { 20.0 } else { 16.0 }, y), pos2(x - 11.0, y)], Stroke::new(1.0_f32, white(if long { 58 } else { 28 })));
    }
    let y_rest = y_of(rest);
    painter.line_segment([pos2(x - 22.0, y_rest), pos2(x - 11.0, y_rest)], Stroke::new(1.6_f32, alpha(ICE, 0.85)));

    let slot = Rect::from_min_max(pos2(x - 3.0, top - 8.0), pos2(x + 3.0, bottom + 8.0));
    painter.rect_filled(slot, 3.0, SLOT);
    painter.rect_stroke(slot.expand(1.0), 4.0, Stroke::new(1.0_f32, white(16)), StrokeKind::Outside);
    let y = y_of(*value);
    painter.rect_filled(Rect::from_min_max(pos2(slot.left(), y), slot.max), 3.0, ICE);

    let hot = ui.ctx().animate_bool_with_time(response.id.with("hot"), enabled && (response.hovered() || response.dragged()), 0.12);
    let cap = Rect::from_center_size(pos2(x, y), vec2(34.0, 20.0));
    painter.rect_filled(cap.translate(vec2(0.0, 3.0)).expand2(vec2(1.0, 0.0)), 6.0, Color32::from_black_alpha(120));
    if response.dragged() {
        painter.rect_filled(cap.expand(5.0), 10.0, alpha(ICE, 0.22));
    }
    let shade = lerp(0.0, 14.0, hot) as u8;
    theme::slab(&painter, cap, 5.0, Color32::from_rgb(241, 246, 250), Color32::from_rgb(146 + shade, 160 + shade, 180 + shade));
    painter.line_segment([pos2(cap.left() + 4.0, cap.top() + 1.0), pos2(cap.right() - 4.0, cap.top() + 1.0)], Stroke::new(1.0_f32, Color32::WHITE));
    painter.line_segment([pos2(cap.left() + 5.0, y), pos2(cap.right() - 5.0, y)], Stroke::new(1.6_f32, Color32::from_rgb(44, 58, 86)));

    // Level: small lamps from the bottom up, peach near the top and red at
    // full scale.
    let meter = Rect::from_min_max(pos2(rect.right() - 12.0, top - 8.0), pos2(rect.right() - 5.0, bottom + 8.0));
    painter.rect_filled(meter, 3.0, SLOT);
    let lamps = ((meter.height() - 4.0) / 4.5).floor().max(1.0) as usize;
    let on = (lit(level) * lamps as f32).round() as usize;
    for k in 0..lamps {
        let at = (k as f32 + 0.5) / lamps as f32;
        let bottom_edge = meter.bottom() - 2.0 - k as f32 * 4.5;
        let lamp = Rect::from_min_max(pos2(meter.left() + 1.5, bottom_edge - 3.0), pos2(meter.right() - 1.5, bottom_edge));
        let colour = if k >= on {
            white(9)
        } else if k + 1 == lamps && level >= 1.0 {
            BAD
        } else if at > 0.86 {
            PEACH
        } else if at > 0.62 {
            ICE
        } else {
            TEAL
        };
        painter.rect_filled(lamp, 1.0, colour);
    }
    Moved { changed: *value != before, settled }
}

/// A rotary control for a value from 0 to 1: drag up and down (or use the
/// wheel or the arrow keys) to turn it, double-click for `rest`.
#[allow(clippy::too_many_arguments)]
fn knob(ui: &Ui, id: impl Hash + Copy, centre: Pos2, radius: f32, value: &mut f32, step: f32, rest: f32, enabled: bool, tip: &str) -> Moved {
    let before = *value;
    let mut settled = false;
    let snap = |v: f32| ((v / step).round() * step).clamp(0.0, 1.0);
    let rect = Rect::from_center_size(centre, vec2(radius * 2.0 + 16.0, radius * 2.0 + 16.0));
    let response = ui.interact(rect, ui.id().with((id, "knob")), if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let response = if tip.is_empty() { response } else { response.on_hover_text(tip) };
    // The exact position of the hand while dragging: the value itself moves
    // in steps.
    let raw_id = response.id.with("raw");
    if response.double_clicked() {
        *value = rest;
        settled = true;
    } else if response.drag_started() {
        ui.ctx().data_mut(|d| d.insert_temp(raw_id, *value));
    } else if response.dragged() {
        let raw = ui.ctx().data_mut(|d| {
            let raw = d.get_temp_mut_or(raw_id, *value);
            *raw = (*raw - response.drag_delta().y * 0.007).clamp(0.0, 1.0);
            *raw
        });
        *value = snap(raw);
    }
    if response.drag_stopped() {
        settled = true;
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        let (down, up, wheel) = ui.input(|i| (i.key_pressed(Key::ArrowDown) || i.key_pressed(Key::ArrowLeft), i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::ArrowRight), i.raw_scroll_delta.y));
        let steps = up as i32 - down as i32 + if wheel > 0.0 { 1 } else if wheel < 0.0 { -1 } else { 0 };
        if steps != 0 {
            *value = snap(*value + steps as f32 * step);
            settled = true;
        }
    }

    let mut painter = ui.painter().clone();
    if !enabled {
        painter.multiply_opacity(0.38);
    }
    // 0 at seven o'clock, 1 at five o'clock.
    let angle = |v: f32| (-135.0 + 270.0 * v.clamp(0.0, 1.0)).to_radians();
    let at = |a: f32, r: f32| centre + vec2(a.sin(), -a.cos()) * r;
    let arc = |from: f32, to: f32, r: f32| -> Vec<Pos2> {
        let steps = (((to - from).abs() / 0.12).ceil() as usize).max(1);
        (0..=steps).map(|i| at(lerp(from, to, i as f32 / steps as f32), r)).collect()
    };
    painter.circle_filled(centre, radius + 8.0, SLOT);
    painter.circle_stroke(centre, radius + 8.0, Stroke::new(1.0_f32, white(18)));
    painter.add(egui::Shape::line(arc(angle(0.0), angle(1.0), radius + 4.5), Stroke::new(2.5_f32, white(26))));
    if *value > 0.0 {
        painter.add(egui::Shape::line(arc(angle(0.0), angle(*value), radius + 4.5), Stroke::new(2.5_f32, ICE)));
    }
    let tick = at(angle(rest), radius + 4.5);
    painter.circle_filled(tick, 1.8, Color32::WHITE);
    let hot = ui.ctx().animate_bool_with_time(response.id.with("hot"), enabled && (response.hovered() || response.dragged()), 0.12);
    painter.circle_filled(centre + vec2(0.0, 3.0), radius, Color32::from_black_alpha(110));
    painter.circle_filled(centre, radius, Color32::from_rgb(34, 48, 88));
    painter.circle_filled(centre - vec2(radius * 0.16, radius * 0.2), radius * 0.72, Color32::from_rgb(52 + (hot * 12.0) as u8, 68 + (hot * 12.0) as u8, 110 + (hot * 12.0) as u8));
    painter.circle_stroke(centre, radius - 0.5, Stroke::new(1.0_f32, white(54)));
    if response.dragged() {
        painter.circle_stroke(centre, radius + 11.0, Stroke::new(4.0_f32, alpha(ICE, 0.2)));
    }
    let a = angle(*value);
    painter.line_segment([at(a, radius * 0.34), at(a, radius * 0.84)], Stroke::new(3.0_f32, ICE));
    Moved { changed: *value != before, settled }
}

/// A scale with a needle, for a value that is a distance (milliseconds):
/// drag or click to set it, double-click for `rest`, arrow keys and the
/// wheel move it by `step`.
#[allow(clippy::too_many_arguments)]
fn ruler(ui: &Ui, id: impl Hash + Copy, rect: Rect, value: &mut f32, lo: f32, hi: f32, step: f32, rest: f32, tip: &str) -> Moved {
    let before = *value;
    let mut settled = false;
    let snap = |v: f32| ((v / step).round() * step).clamp(lo, hi);
    let (left, right) = (rect.left() + 8.0, rect.right() - 8.0);
    let x_of = |v: f32| left + (v - lo) / (hi - lo) * (right - left);
    let response = ui.interact(rect, ui.id().with((id, "ruler")), Sense::click_and_drag()).on_hover_text(tip);
    if response.double_clicked() {
        *value = rest;
        settled = true;
    } else if let Some(pointer) = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked()) {
        *value = snap(lo + (pointer.x - left) / (right - left) * (hi - lo));
        settled |= response.clicked();
    }
    if response.drag_stopped() {
        settled = true;
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        let (back, on, wheel) = ui.input(|i| (i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::ArrowUp), i.raw_scroll_delta.y));
        let steps = on as i32 - back as i32 + if wheel > 0.0 { 1 } else if wheel < 0.0 { -1 } else { 0 };
        if steps != 0 {
            *value = snap(*value + steps as f32 * step);
            settled = true;
        }
    }

    let painter = ui.painter();
    painter.rect_filled(rect, 8.0, SLOT);
    painter.rect_stroke(rect, 8.0, Stroke::new(1.0_f32, white(14)), StrokeKind::Inside);
    let mut mark = lo;
    while mark <= hi + 0.5 {
        let x = x_of(mark);
        let hundred = (mark / 100.0).round() * 100.0 == mark;
        let length = if hundred { rect.height() * 0.42 } else { rect.height() * 0.22 };
        painter.line_segment([pos2(x, rect.top() + 3.0), pos2(x, rect.top() + 3.0 + length)], Stroke::new(1.0_f32, white(if hundred { 70 } else { 34 })));
        mark += 50.0;
    }
    let (x_rest, x) = (x_of(rest), x_of(*value));
    painter.line_segment([pos2(x_rest, rect.top() + 2.0), pos2(x_rest, rect.bottom() - 2.0)], Stroke::new(1.2_f32, white(120)));
    let (a, b) = if x < x_rest { (x, x_rest) } else { (x_rest, x) };
    if b - a > 0.5 {
        painter.rect_filled(Rect::from_min_max(pos2(a, rect.top() + 2.0), pos2(b, rect.bottom() - 2.0)), 0.0, alpha(PEACH, 0.16));
    }
    let hot = ui.ctx().animate_bool_with_time(response.id.with("hot"), response.hovered() || response.dragged(), 0.12);
    painter.rect_filled(Rect::from_center_size(pos2(x, rect.center().y), vec2(lerp(9.0, 13.0, hot), rect.height() + 6.0)), 5.0, alpha(PEACH, 0.2));
    painter.rect_filled(Rect::from_center_size(pos2(x, rect.center().y), vec2(3.0, rect.height() + 6.0)), 1.5, PEACH);
    Moved { changed: *value != before, settled }
}

/// Seven rising bars for a level, their right edge at `right`; all dark
/// when there is nothing to measure.
fn bars(painter: &Painter, right: Pos2, level: Option<f32>) {
    let on = level.map_or(0, |l| (lit(l) * 7.0).round() as usize);
    for k in 0..7 {
        let x = right.x - (6 - k) as f32 * 5.0;
        let height = 5.0 + k as f32 * 1.8;
        let colour = if k >= on {
            white(if level.is_some() { 30 } else { 16 })
        } else if k == 6 {
            BAD
        } else {
            ICE
        };
        painter.rect_filled(Rect::from_min_max(pos2(x - 3.0, right.y + 7.0 - height), pos2(x, right.y + 7.0)), 1.0, colour);
    }
}

/// One half of the devices tile: its name with the level beside it (`None`:
/// nothing is playing, or the microphone is off), and the choice across the
/// whole width below. A device's own name can still be longer than that: it
/// is then cut short there and shown whole on hover.
#[allow(clippy::too_many_arguments)]
fn device(ui: &mut Ui, row: Rect, id: &str, name: &str, current: &mut String, names: &[String], default: &Option<String>, enabled: bool, level: Option<f32>) -> bool {
    let painter = ui.painter().clone();
    let missing = !current.is_empty() && !names.contains(current);
    let top = row.center().y - 31.0;
    painter.text(pos2(row.left() + 16.0, top + 9.0), Align2::LEFT_CENTER, name, theme::sans(13.0), if missing { WARN } else { DIM });
    bars(&painter, pos2(row.right() - 16.0, top + 9.0), level);
    let mut changed = false;
    let system = tf!("系统默认（{name}）", name = default.clone().unwrap_or_else(|| "—".into()));
    let shown = if current.is_empty() { system.clone() } else { current.clone() };
    let slot = Rect::from_min_max(pos2(row.left() + 12.0, top + 24.0), pos2(row.right() - 12.0, top + 60.0));
    // Keep driver suffixes visible when a localised system-default prefix is long.
    // The full unmodified name remains available on hover for unusual device names.
    let mut size=14.;
    while size>11.5 && widgets::text_width(&painter,&shown,theme::sans(size))>slot.width()-48. {
        size-=0.5;
    }
    let mut inner = super::child(ui, slot, id);
    inner.add_enabled_ui(enabled, |ui| {
        ui.spacing_mut().interact_size.y = 32.;
        egui::ComboBox::from_id_salt(id)
            .width(slot.width())
            .selected_text(RichText::new(&shown).font(theme::sans(size)))
            .truncate()
            .show_ui(ui, |ui| {
                if ui.selectable_label(current.is_empty(), &system).clicked() && !current.is_empty() {
                    current.clear();
                    changed = true;
                }
                for name in names {
                    if ui.selectable_label(current == name, name).clicked() && current != name {
                        *current = name.clone();
                        changed = true;
                    }
                }
            })
            .response
            .on_hover_text(shown);
    });
    changed
}

/// One light of the status strip: a short name, its colour (ice: ready;
/// amber: works with limits; red: missing) and what a hover tells.
struct Light {
    name: String,
    colour: Color32,
    detail: String,
}

impl App {
    /// The parts of the work this computer has, one light each.
    fn lights(&self) -> Vec<Light> {
        if ams_core::channel::is_stable() {
            return vec![Light{name:tr("导入分轨").into(),colour:ICE,
                detail:tr("分别选择同一起点的独立人声和伴奏，无需分离模型。").into()}];
        }
        let separation = tr("人声分离").to_string();
        let runtime = tr("AI 运行库").to_string();
        let (writes, writing) = self.writer.status();
        use crate::env::Part;
        let damaged = |part: Part| self.env.is_damaged(part).then(|| part.damaged_text().to_string());
        vec![
            match (&self.env.model, damaged(Part::Model)) {
                (_, Some(detail)) => Light { name: separation, colour: BAD, detail },
                (Ok(model), None) => Light { name: separation, colour: ICE, detail: tf!("人声分离模型：{name}", name = model.manifest.name) },
                (Err(_), None) => Light { name: separation, colour: BAD, detail: tr("未找到人声分离模型，无法分离人声。").to_string() },
            },
            match (&self.env.runtime, damaged(Part::Runtime)) {
                (_, Some(detail)) => Light { name: runtime, colour: BAD, detail },
                (Ok(_), None) => Light { name: runtime, colour: ICE, detail: tr("AI 运行库（ONNX Runtime）：已就绪，使用 CPU").to_string() },
                (Err(_), None) => Light { name: runtime, colour: BAD, detail: tr("未找到 AI 运行库，无法分离人声。").to_string() },
            },
            match (&self.env.ffmpeg, damaged(Part::Ffmpeg)) {
                (_, Some(detail)) => Light { name: "FFmpeg".to_string(), colour: WARN, detail },
                // Its version is known once it has been used.
                (Some(_), None) => Light { name: "FFmpeg".to_string(), colour: ICE, detail: ams_media::ffmpeg::known().map_or_else(|| "FFmpeg".to_string(), |t| format!("FFmpeg {}", t.version)) },
                (None, None) => Light { name: "FFmpeg".to_string(), colour: WARN, detail: tr("未检测到 FFmpeg。部分导入格式及 MP3、AAC、ALAC 和 192 kHz FLAC 导出不可用。").to_string() },
            },
            Light {
                name: tr("作曲").to_string(),
                colour: if writes { ICE } else { WARN },
                detail: format!("{writing}\n{}", tf!("作曲程序的日志：{path}", path = crate::write::Writer::log_path().display())),
            },
        ]
    }
}

const LIGHTS_ROW: f32 = 24.0;

/// Where the lights go: rows of (light, offset from the strip's left text
/// edge), and the strip's height. When one row is not wide enough they form
/// an even grid (two by two rather than three and one), never cut; the 关于
/// key keeps the first row's right end.
fn light_rows(painter: &Painter, width: f32, lights: &[Light]) -> (Vec<Vec<(usize, f32)>>, f32) {
    const GAP: f32 = 18.0;
    let about = widgets::pill_width(painter, tr("关于"), false, 26.0);
    let room = width - 32.0 - about - 12.0;
    let widths: Vec<f32> = lights.iter().map(|l| 16.0 + widgets::text_width(painter, &l.name, theme::sans(12.5))).collect();
    let n = widths.len().max(1);
    let mut columns = n;
    let mut lefts = Vec::new();
    for rows in 1..=n {
        columns = n.div_ceil(rows);
        let wide: Vec<f32> = (0..columns).map(|c| widths.iter().skip(c).step_by(columns).fold(0.0_f32, |a, &w| a.max(w))).collect();
        lefts = wide.iter().scan(0.0, |x, w| {
            let left = *x;
            *x += w + GAP;
            Some(left)
        }).collect();
        if wide.iter().sum::<f32>() + GAP * (columns - 1) as f32 <= room {
            break;
        }
    }
    let rows: Vec<Vec<(usize, f32)>> = (0..widths.len()).collect::<Vec<_>>().chunks(columns).map(|row| row.iter().map(|&i| (i, lefts[i % columns])).collect()).collect();
    let height = 44.0 + (rows.len().max(1) - 1) as f32 * LIGHTS_ROW;
    (rows, height)
}

/// The strip of lights, with the 关于 key at its right end. Returns whether
/// 关于 was clicked.
fn status_strip(ui: &mut Ui, rect: Rect, lights: &[Light]) -> bool {
    let painter = ui.painter().clone();
    tile(&painter, rect, 0.0);
    let font = theme::sans(12.5);
    for (r, row) in light_rows(&painter, rect.width(), lights).0.iter().enumerate() {
        let y = rect.top() + 22.0 + r as f32 * LIGHTS_ROW;
        for &(i, dx) in row {
            let light = &lights[i];
            let x = rect.left() + 16.0 + dx;
            let centre = pos2(x + 4.0, y);
            painter.circle_filled(centre, 7.5, alpha(light.colour, 0.16));
            painter.circle_filled(centre, 3.6, light.colour);
            let name = painter.layout_no_wrap(light.name.clone(), font.clone(), alpha(TEXT, 0.86));
            let hit = Rect::from_min_max(pos2(x - 4.0, y - 11.0), pos2(x + 20.0 + name.size().x, y + 11.0));
            painter.galley(pos2(x + 16.0, y - name.size().y / 2.0), name, TEXT);
            ui.interact(hit, ui.id().with(("status-light", i)), Sense::hover()).on_hover_text(light.detail.as_str());
        }
    }
    let about = tr("关于");
    let left = rect.right() - 12.0 - widgets::pill_width(&painter, about, false, 26.0);
    widgets::pill(ui, "status-about", pos2(left, rect.top() + 22.0), 26.0, None, about, Pill::Frost, true).0.clicked()
}

fn live_panel(ui:&mut Ui, well:Rect, s:&mut crate::env::Settings, detected:Option<ams_sing::session::Scale>, recording:bool) {
    let area=well.shrink2(vec2(16.,13.));
    let mut child=super::child(ui,area,"live-parameters");
    egui::ScrollArea::vertical().auto_shrink([false,false]).show(&mut child,|ui|{
        ui.spacing_mut().item_spacing=vec2(0.,0.);
        let width=area.width()-9.;
        let reserve=|ui:&mut Ui,h:f32|ui.allocate_exact_size(vec2(width,h),Sense::hover()).0;
        let painter=ui.painter().clone();
        let column=(width-16.)*0.5;
        let top=reserve(ui,52.);
        monitor::tune_switch(ui,s,Rect::from_min_size(top.min,vec2(column,52.)));
        monitor::tune_strength(ui,s,Rect::from_min_max(top.min+vec2(column+16.,2.),top.max));
        let modes=reserve(ui,32.);
        monitor::tune_modes(ui,s,modes);
        ui.add_space(12.);
        let bank=reserve(ui,128.);
        painter.rect_filled(bank,12.,white(10));
        let cols=column-12.;
        painter.line_segment([bank.center_top()+vec2(0.,13.),bank.center_bottom()-vec2(0.,13.)], Stroke::new(1_f32,white(14)));
        let fast=s.monitor_style==1;
        let [retune,humanize,tolerance,transition]=if fast {
            let [a,b,c,d]=&mut s.live.quick;
            [a,b,c,d]
        } else {[&mut s.live.retune,&mut s.live.humanize,&mut s.live.tolerance,&mut s.live.transition]};
        for (i,(name,v,lo,hi,rest,unit,tip)) in [
            (tr("修音速度"),retune,1.,200.,if fast {4.} else {18.},"ms",
                tr("音高校正的响应时间。数值越小，校正越快。")),
            (tr("自然度"),humanize,0.,100.,if fast {0.} else {75.},"%",
                tr("控制颤音和滑音的保留程度。数值越高，对短时音高波动的校正越少。")),
            (tr("音准容差"),tolerance,0.,50.,0.,"ct",
                tr("不校正此范围内的偏差。100 音分等于一个半音。")),
            (tr("过渡时间"),transition,0.,150.,if fast {0.} else {18.},"ms",
                tr("切换至新目标音前的确认时间。增大此值可减少相邻音之间的反复切换。")),
        ].into_iter().enumerate() {
            let at=bank.min+vec2(12.+(i%2) as f32*(cols+16.),9.+(i/2) as f32*58.);
            let mut value=*v as f32;
            let shown=if unit=="%" {format!("{v}%")} else {format!("{v} {unit}")};
            if widgets::setting(ui,("tune-fader",i),Rect::from_min_size(at,vec2(cols,48.)),name,
                &mut value,lo..=hi,1.,rest,&shown,tip).changed {*v=value.round() as u8;}
        }
        ui.add_space(12.);
        let choices=reserve(ui,32.);
        let mode_width=(choices.width()-12.)/3.;
        for (i,title) in [tr("现场"),tr("低延迟"),tr("高质量")].iter().enumerate() {
            let part=Rect::from_min_size(choices.min+vec2(i as f32*(mode_width+6.),0.),vec2(mode_width,32.));
            let response=widgets::click(ui,part,("latency",i),true)
                .on_hover_text(tr("基准延迟不含设备缓冲。现场模式优先响应，高质量模式优先音色。"));
            if response.clicked(){s.live.stage=i==0;s.live.quality=i==2;}
            let active=i==if s.live.stage{0}else if s.live.quality{2}else{1};
            painter.rect_filled(part,10.,if active {ICE} else if response.hovered() {white(29)} else {white(15)});
            let text=format!("{title} · {} ms",[5,10,18][i]);
            let (label,font)=widgets::fit_title(&painter,&text,13.,11.,part.width()-12.);
            painter.text(part.center(),Align2::CENTER_CENTER,label,font,if active {SLOT} else {TEXT});
        }
        ui.add_space(7.);
        let pair=reserve(ui,40.);
        for (i,(title,on,enabled)) in [
            (tr("共振峰保护"),&mut s.live.formant,true),
            (tr("保留修音副轨"),&mut s.live.dual,!recording && s.monitor_tune)
        ].into_iter().enumerate() {
            let x=pair.left()+i as f32*(column+16.);
            let y=pair.center().y;
            let (label,font)=widgets::fit_title(&painter,title,13.,10.,column-50.);
            painter.text(pos2(x,y),Align2::LEFT_CENTER,label,font,if enabled {TEXT} else {DIM});
            if widgets::toggle(ui,("pro-check",i),pos2(x+column-21.,y),*on,enabled,title).clicked(){*on=!*on;}
        }
        let section=reserve(ui,34.);
        painter.line_segment([section.left_top(),section.right_top()],Stroke::new(1_f32,white(20)));
        painter.text(section.left_center(),Align2::LEFT_CENTER,tr("音阶"),theme::bold(14.),TEXT);
        let names=["C","C♯","D","D♯","E","F","F♯","G","G♯","A","A♯","B"];
        let labels=[tr("半音阶"),tr("自动"),tr("大调"),tr("小调"),tr("自定义")];
        let hint=if s.monitor_style==2 {tr("跟随原唱时停用音阶限制").to_owned()}
            else if s.live.scale==1 {detected.map(|v|format!("{} {}",names[v.root as usize],
                if v.kind==ams_sing::session::ScaleKind::Minor {labels[3]} else {labels[2]}))
                .unwrap_or_else(||tr("调性不明，使用半音阶").to_owned())}
            else {String::new()};
        let (hint,font)=widgets::fit_title(&painter,&hint,12.,10.,width-109.);
        painter.text(section.right_center(),Align2::RIGHT_CENTER,hint,font,ICE);
        if s.monitor_style!=2 {
            let r=reserve(ui,widgets::chips_height(&painter,width,&labels));
            if let Some(i)=widgets::chips(ui,"scale-style",r.min,width,&labels,s.live.scale as usize).0 {
                s.live.scale=i as u8;
            }
            ui.add_space(7.);
            let keys=reserve(ui,33.);
            let mask=s.live.options(detected).mask;
            for (i,name) in names.into_iter().enumerate() {
                let w=width/12.;
                let r=Rect::from_min_size(keys.min+vec2(i as f32*w,0.),vec2(w-2.,32.));
                let root=matches!(s.live.scale,2|3) && i==s.live.root as usize;
                if widgets::click(ui,r,("scale-key",i),s.live.scale>=2).clicked(){
                    if s.live.scale==4 {
                        let next=s.live.custom^(1<<i);
                        if next!=0 {s.live.custom=next;}
                    } else {s.live.root=i as u8;}
                }
                let allowed=mask&(1<<i)!=0;
                painter.rect_filled(r,6.,if root {TEAL} else if allowed {alpha(ICE,0.19)} else {white(9)});
                painter.text(r.center(),Align2::CENTER_CENTER,name,theme::bold(12.),if root {SLOT} else if allowed {ICE} else {DIM});
            }
        }
        ui.add_space(8.);
        let tip=reserve(ui,54.);
        let info=if s.live.dual && s.monitor_tune {tr("整段录音结束后生成静音副轨，可在多轨中独听。评分使用原声。")}
            else {tr("仅校正耳返，录音和评分保留原声。")};
        widgets::fit_paragraph(&painter,tip,info,12.,11.,DIM);
    });
}

#[test]
fn live_controls_preserve_banks_and_lock_print_while_recording() {
    use crate::env::Settings;
    let ctx=egui::Context::default();
    theme::setup(&ctx,crate::lang::current());
    let mut s=Settings::default();
    let frame=|s:&mut Settings,events,recording|{
        let input=egui::RawInput{events,screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(540.,590.))),..Default::default()};
        let _=ctx.run(input,|ctx|{
            egui::CentralPanel::default().show(ctx,|ui|{
                live_panel(ui,Rect::from_min_size(Pos2::ZERO,vec2(472.,568.)),s,None,recording);
            });
        });
    };
    let click=|s:&mut Settings,x:f32,y:f32,recording:bool|{
        let pos=pos2(x,y);
        frame(s,vec![egui::Event::PointerMoved(pos)],recording);
        for pressed in [true,false] {
            frame(s,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:Default::default()}],recording);
        }
    };
    frame(&mut s,vec![],false);
    click(&mut s,426.,296.,false);
    assert!(!s.live.dual);
    click(&mut s,202.,39.,false);
    assert!(s.monitor_tune && !s.monitor);
    click(&mut s,72.,264.,false);
    assert!(s.live.stage && !s.live.quality);
    click(&mut s,214.,264.,false);
    assert!(!s.live.stage && !s.live.quality);
    click(&mut s,362.,264.,false);
    click(&mut s,202.,296.,false);
    click(&mut s,426.,296.,false);
    assert!(s.live.quality && s.live.formant && s.live.dual);
    click(&mut s,426.,296.,true);
    assert!(s.live.dual);
    click(&mut s,120.,155.,false);
    let natural=s.live.retune;
    assert!((85..=110).contains(&natural),"{natural}");
    click(&mut s,228.,81.,false);
    assert_eq!(s.monitor_style,1);
    assert_eq!(s.live.quick,[4,0,0,0]);
    click(&mut s,170.,155.,false);
    assert!(s.live.quick[0]>120 && s.live.retune==natural);
    click(&mut s,70.,81.,false);
    assert_eq!(s.monitor_style,0);
    let stored:Settings=serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert!(stored.live==s.live && stored.monitor_tune && !stored.monitor);
}

#[test]
fn pending_output_settings_commit_only_after_open() {
    let mut s = crate::env::Settings::default();
    s.output_device = "headphones".into();
    let old = Route::read(&s);
    s.output_device = "other".into();
    s.audio_driver = 3;
    s.buffer_frames = 256;
    s.asio_device = "port".into();
    let request = Route::read(&s);
    old.put(&mut s);
    assert_eq!(s.output_device, "headphones");
    assert_eq!(s.audio_driver, 0);
    s.monitor_strength = 0.6;
    request.put(&mut s);
    assert_eq!(s.output_device, "other");
    assert_eq!((s.audio_driver, s.buffer_frames, s.asio_device.as_str()), (3, 256, "port"));
    assert_eq!(s.monitor_strength, 0.6);
}
