//! Window close policy, kept separate from update and screenshot exits.
use super::{App, DIM, ICE, TEXT, WARN, Pill, theme, tr, widgets};
use crate::chrome::tray;
use eframe::egui::{self, pos2, vec2, Color32, RichText, Sense};

#[derive(Default)]
pub(super) struct CloseState {
    pub(super) prompt: bool,
    pub(super) remember: bool,
    pub(super) exiting: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action { Ask, Hide, Exit }

fn choice(value: &str, from_tray: bool, at_risk: bool) -> Action {
    match (value, from_tray, at_risk) {
        ("background", false, _) if cfg!(all(windows, target_pointer_width = "64")) => Action::Hide,
        ("exit", _, false) | (_, true, false) => Action::Exit,
        _ => Action::Ask,
    }
}

impl App {
    /// Update and screenshot exits are internal, never minimize those.
    pub(super) fn exit_now(&mut self, ctx: &egui::Context) {
        self.closing.exiting = true;
        self.closing.prompt = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }

    fn unfinished(&self) -> bool {
        self.job.is_some() || self.export_job.is_some() || self.writer.busy_on_exit() || self.stems.busy()
            || self.sharing.as_ref().is_some_and(|s| s.moving())
            || self.clip.as_ref().is_some_and(|c| c.exporting())
            || self.lyrics.as_ref().is_some_and(|ed| ed.unsaved())
            || self.song.as_ref().is_some_and(|s| s.punch_recording() || s.closing_loses().is_some())
    }

    fn remember_close(&mut self, value: &str) {
        if self.closing.remember {
            self.settings.close_behavior = value.to_owned();
            self.settings.save(&self.env.library);
        }
        self.closing = CloseState::default();
    }

    fn hide_window(&mut self) {
        if tray::hide() {
            // Out of sight only what is on its way goes on.
            if !self.sharing.as_ref().is_some_and(|s| s.moving()) { self.close_sharing(); }
            self.remember_close("background");
        } else {
            // No tray, no hiding. Leave a working route to exit.
            self.closing = CloseState::default();
            self.settings.close_behavior = "ask".into();
            self.settings.save(&self.env.library);
            self.error(tr("无法创建通知区域图标，窗口已保留。"));
        }
    }

    fn finish_before_exit(&mut self) -> bool {
        // The last chance for what could not be stored before.
        self.song_unsaved();
        if let Some(song) = self.song.as_mut().filter(|s| s.is_recording()) {
            match song.finish_recording(&self.settings) {
                Ok(true) => self.take_finished(),
                Ok(false) => {}
                Err(err) => {
                    self.closing = CloseState::default();
                    self.error(tf!("保存录音失败，已取消退出。{e}", e = err));
                    return false;
                }
            }
        }
        self.remember_close("exit");
        self.closing.exiting = true;
        true
    }

    /// The title-bar button and Windows (Alt+F4, taskbar, system menu)
    /// both lead to the same viewport event. Cancel it in this frame
    /// whenever we need a response, even on repeated requests.
    pub(super) fn close_request(&mut self, ctx: &egui::Context) {
        if self.launch.screenshot.is_some() || self.closing.exiting
            || !ctx.input(|i| i.viewport().close_requested()) { return; }
        let from_tray = tray::take_quit();
        let decision = choice(&self.settings.close_behavior, from_tray, self.unfinished());
        if !self.closing.prompt && decision == Action::Exit && self.finish_before_exit() { return; }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        if self.closing.prompt { return; }
        match decision {
            Action::Ask => {
                if tray::hidden() { tray::restore(); }
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                self.closing.prompt = true;
                ctx.request_repaint();
            }
            Action::Hide => self.hide_window(),
            Action::Exit => {} // recording could not be saved
        }
    }

    pub(super) fn close_dialog(&mut self, ctx: &egui::Context) {
        if !self.closing.prompt { return; }
        let recording = self.song.as_ref().is_some_and(|s| s.is_recording() && !s.practising() && !s.punch_recording());
        let unfinished = self.unfinished();
        let mut action = None;
        let mut cancel = false;
        let frame = egui::Frame::new().fill(Color32::from_rgb(25, 41, 74))
            .stroke(egui::Stroke::new(1.0_f32, theme::white(42))).corner_radius(22).inner_margin(26);
        egui::Modal::new(egui::Id::new("window-close")).frame(frame)
            .backdrop_color(Color32::from_rgba_unmultiplied(3, 10, 25, 165)).show(ctx, |ui| {
                ui.set_width(484.);
                ui.label(RichText::new(tr("关闭 Sonatina？")).font(theme::bold(21.)).color(TEXT));
                ui.add_space(10.);
                ui.label(RichText::new(tr("后台运行会保留当前任务。单击通知区域图标可恢复窗口，右键可退出。")).font(theme::sans(14.)).color(ICE));
                if recording {
                    ui.add_space(6.);
                    ui.label(RichText::new(tr("后台运行时录音继续，退出前会保存当前录音。")).color(WARN));
                }
                if let Some(why) = self.song.as_ref().and_then(|s| s.closing_loses()) {
                    ui.add_space(6.);
                    ui.label(RichText::new(why).color(WARN));
                }
                if unfinished {
                    ui.add_space(6.);
                    ui.label(RichText::new(tr("退出将停止未完成的任务，并放弃未保存的编辑。")).color(WARN));
                }
                ui.add_space(12.);
                let label = RichText::new(tr("记住此选择，可在控制台中更改")).font(theme::sans(13.)).color(DIM);
                ui.checkbox(&mut self.closing.remember, label);
                ui.add_space(16.);
                let bg = tr("后台运行");
                let quit = tr("直接退出");
                let back = tr("取消");
                let w = |s| widgets::pill_width(ui.painter(), s, false, 36.);
                let (bg_w, quit_w, back_w) = (w(bg), w(quit), w(back));
                let two = bg_w + quit_w + back_w + 26. > ui.available_width();
                let row = ui.allocate_exact_size(vec2(ui.available_width(), if two {82.} else {36.}), Sense::hover()).0;
                let y = row.bottom() - 18.;
                cancel = widgets::pill(ui, "close-cancel", pos2(row.left(),row.top()+18.), 36., None, back, Pill::Ghost, true).0.clicked();
                let left = row.right() - bg_w;
                if widgets::pill(ui, "close-quit", pos2(left-quit_w-10.,y), 36., None, quit, Pill::Frost, true).0.clicked() {
                    action = Some(Action::Exit);
                }
                if widgets::pill(ui, "close-hide", pos2(left,y), 36., None, bg, Pill::Solid, true).0.clicked() {
                    action = Some(Action::Hide);
                }
            });
        if cancel { self.closing = CloseState::default(); return; }
        match action {
            Some(Action::Hide) => self.hide_window(),
            Some(Action::Exit) if self.finish_before_exit() => self.exit_now(ctx),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn close_modes_and_unsaved_work() {
        assert_eq!(choice("ask", false, false), Action::Ask);
        assert_eq!(choice("bad preference", false, false), Action::Ask);
        assert_eq!(choice("exit", false, false), Action::Exit);
        assert_eq!(choice("exit", false, true), Action::Ask);
        assert_eq!(choice("background", true, false), Action::Exit);
        assert_eq!(choice("background", true, true), Action::Ask);
        #[cfg(all(windows, target_pointer_width = "64"))]
        assert_eq!(choice("background", false, true), Action::Hide);
    }
    #[test]
    fn old_settings_default_to_ask_and_remember_a_new_choice() {
        let dir = tempfile::tempdir().unwrap();
        let mut pref: crate::env::Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(pref.close_behavior,"ask");
        for choice in ["background","exit","ask"] {
            pref.close_behavior = choice.into();
            pref.save(dir.path());
            assert_eq!(crate::env::Settings::load(dir.path()).close_behavior,choice);
        }
    }
}
