//! Repairing the program from its own download, shown in the settings only
//! when a part of the program is damaged.
//!
//! The user picks the zip of this very version (the download from the
//! website). Only the files on its components list that are missing or
//! damaged are put back; everything else in the program folder, songs,
//! settings and the monthly count stay as they are, and files that are not
//! Sonatina's are reported, never deleted (`ams_core::package::repair`).

use super::App;
use crate::lang::tr;
use crate::theme::{DIM, WARN};
use ams_core::package::{PackageError, Repair};
use eframe::egui::{self, RichText, Ui};
use std::sync::mpsc::Receiver;

/// A repair running in the background.
pub(crate) type Repairing = Receiver<Result<Repair, PackageError>>;

impl App {
    /// What is damaged and the key that repairs it; while a repair runs, that
    /// it runs. Takes in the result when it is done.
    pub(super) fn repair_sheet(&mut self, ui: &mut Ui) {
        if let Some(rx) = &self.repairing {
            match rx.try_recv() {
                Ok(result) => {
                    self.repairing = None;
                    self.repaired(result);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    ui.label(RichText::new(tr("正在修复…")).color(DIM));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.repairing = None,
            }
        }
        let Some(damage) = self.env.damage_text() else { return };
        ui.label(RichText::new(damage).color(WARN));
        ui.label(RichText::new(tr("可使用同一版本的 Sonatina 安装包（从官网下载的 zip）修复，仅替换损坏的文件，不影响歌曲和设置。")).color(DIM).small());
        if ui.button(tr("选择安装包并修复")).clicked() {
            self.start_repair(ui.ctx());
        }
    }

    fn start_repair(&mut self, ctx: &egui::Context) {
        let Some(zip) = rfd::FileDialog::new().add_filter("zip", &["zip"]).pick_file() else { return };
        let Some(program) = ams_core::integrity::program_dir() else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(ams_core::package::repair(&program, &zip, env!("CARGO_PKG_VERSION"), false));
            ctx.request_repaint();
        });
        self.repairing = Some(rx);
    }

    fn repaired(&mut self, result: Result<Repair, PackageError>) {
        match result {
            Ok(report) => {
                self.env.damaged = crate::env::damaged_components();
                let mut text = if report.restored.is_empty() {
                    tr("没有需要修复的文件。").to_string()
                } else {
                    tf!("已修复 {n} 个文件，重新打开 Sonatina 后生效。", n = report.restored.len())
                };
                if !report.strays.is_empty() {
                    text.push_str(&tf!("程序文件夹里另有 {n} 个不属于 Sonatina 的程序文件，没有删除。", n = report.strays.len()));
                }
                self.info(text);
            }
            Err(e) => self.error(crate::update::package_problem(&e, true)),
        }
    }
}
