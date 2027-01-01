//! Sonatina desktop app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[macro_use]
mod lang;
mod app;
mod backing_voices;
mod chinese;
mod chrome;
mod clip_view;
mod env;
mod frame;
mod icons;
mod ime;
mod jobs;
mod karaoke;
mod lyrics_edit;
mod lyric_language;
mod lyric_model;
mod lyric_run;
mod lyric_tools;
mod lyric_way;
mod midi_export;
mod model_queue;
mod notes_edit;
mod pro;
mod range;
mod river;
mod sing;
mod song;
mod stats;
mod studio;
mod theme;
mod update;
mod widgets;
mod works;
mod write;

use eframe::egui;
use std::path::PathBuf;

fn parse_args() -> app::Launch {
    let mut launch = app::Launch::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().map(PathBuf::from);
        match arg.as_str() {
            "--open" => launch.open = value(),
            "--import" => launch.import = value(),
            "--clip" => launch.clip = value(),
            "--clip-range" => {
                launch.clip_range = args.next().and_then(|v| {
                    let (a, b) = v.split_once(',')?;
                    Some((a.parse().ok()?, b.parse().ok()?))
                })
            }
            "--take" => launch.take = value(),
            "--lyrics" => launch.lyrics = value(),
            "--edit-lyrics" => launch.edit_lyrics = value(),
            "--write-caption" => launch.write_caption = args.next(),
            "--write-lyrics" => launch.write_lyrics = value(),
            "--write-generate" => launch.write_generate = true,
            "--auto-place" => launch.auto_place = true,
            // Self-checks: show the pronunciation line (not remembered).
            "--reading" => launch.reading = true,
            "--screenshot" => launch.screenshot = value(),
            "--screen" => launch.screen = args.next(),
            "--at" => launch.at_secs = args.next().and_then(|v| v.parse().ok()),
            "--pro-stage" => launch.pro_stage = args.next().and_then(|v| v.parse().ok()),
            "--note-move" => launch.note_move = args.next().and_then(|v| v.parse().ok()),
            "--trim-ms" => launch.trim_ms = args.next().and_then(|v| v.parse().ok()),
            "--key" => launch.key = args.next().and_then(|v| v.parse().ok()),
            "--range" => launch.range = args.next().and_then(|v| v.split_once('-').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)))),
            "--export" => launch.export = value(),
            "--format" => launch.format = args.next(),
            "--play" => launch.play = value(),
            "--lang" => launch.lang = args.next(),
            // Read in main(); skipped here so its value is not taken for a song.
            "--size" => {
                args.next();
            }
            "--selftest-play" => launch.selftest_play = args.next().and_then(|v| v.parse().ok()),
            "--play-muted" => launch.play_muted = true,
            // Given by the new version after it put itself in place.
            "--updated" => launch.updated = true,
            "--update-failed" => launch.update_failed = args.next(),
            "--check-update" => launch.check_update = true,
            // Check, download and install a newer version if there is one.
            "--update" => {
                launch.check_update = true;
                launch.auto_update = true;
            }
            other if !other.starts_with("--") && launch.open.is_none() => launch.open = Some(PathBuf::from(other)),
            _ => {}
        }
    }
    // A package must always ask for the writing terms through the UI.
    launch.write_generate &= cfg!(debug_assertions) && ams_core::channel::is_dev() && launch.screenshot.is_some();
    launch
}

/// The window and taskbar icon (the speech bubble, design A1). The .exe gets
/// the same picture from assets/icon.ico through build.rs.
fn window_icon() -> Option<egui::IconData> {
    let image = image::load_from_memory_with_format(include_bytes!("../assets/icon.png"), image::ImageFormat::Png).ok()?;
    let image = image.to_rgba8();
    Some(egui::IconData { width: image.width(), height: image.height(), rgba: image.into_raw() })
}

fn main() -> eframe::Result<()> {
    // A library left in the current folder (the folder a song was opened
    // from, say) must never load into this program.
    ams_core::integrity::harden_library_search();
    // An in-app update: this is the new version, started from the unpacked
    // package to copy itself over the program folder and start it there.
    // Only from the update folder of that very program folder: any other
    // use of --apply-update does nothing.
    let all: Vec<String> = std::env::args().collect();
    // Started by the app itself to ask an input method for readings (see
    // ime.rs): answers on standard output, no window.
    if let Some(at) = all.iter().position(|a| a == "--ime") {
        std::process::exit(ime::serve(all.get(at + 1).map_or("", String::as_str)));
    }
    if let Some(at) = all.iter().position(|a| a == "--apply-update") {
        if let (Some(to), Some(from)) = (all.get(at + 1).map(PathBuf::from), update::program_dir()) {
            if !update::is_staged(&from, &to) {
                return Ok(());
            }
            let result = update::apply(&from, &to);
            let mut start = std::process::Command::new(to.join("Sonatina.exe"));
            start.current_dir(&to);
            match result {
                Ok(()) => start.arg("--updated"),
                Err(e) => start.arg("--update-failed").arg(e),
            };
            let _ = start.spawn();
        }
        return Ok(());
    }
    if all.len() == 1 && chrome::tray::reopen() {
        return Ok(());
    }
    // An update the computer was turned off in is finished or undone
    // before the program folder is used.
    let recovered = update::recover();
    update::clean_up();
    if let Some(dir) = update::program_dir() {
        ams_core::package::remove_old_copies(&dir);
    }
    let mut launch = parse_args();
    match recovered {
        Some(true) => launch.updated = true,
        Some(false) => launch.update_failed = Some(update::INTERRUPTED.to_string()),
        None => {}
    }
    let offscreen = launch.screenshot.is_some()
        || (cfg!(debug_assertions) && launch.screen.as_deref() == Some("tray-check"));
    if offscreen {
        ams_engine::silent_output_only();
    }
    // --size WxH (self-checks only): open at another size, e.g. the minimum.
    let size = std::env::args()
        .skip_while(|a| a != "--size")
        .nth(1)
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some([w.parse::<f32>().ok()?.max(1120.0), h.parse::<f32>().ok()?.max(720.0)])
        })
        .unwrap_or([1320.0, 840.0]);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Sonatina")
        .with_inner_size(size)
        .with_min_inner_size([1120.0, 720.0]);
    // Self-check screenshots must not get in the way of whoever is using the
    // computer: the window opens off-screen, does not take the focus and has
    // no taskbar button. It still draws, so the picture is the same.
    if offscreen {
        viewport = viewport.with_position([-20000.0, -20000.0]).with_active(false).with_taskbar(false);
    }
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "Sonatina",
        options,
        Box::new(move |cc| {
            chrome::install(&cc.egui_ctx);
            if launch.screenshot.is_none() { chrome::tray::install(); }
            let app = app::App::new(launch);
            theme::setup(&cc.egui_ctx, lang::current());
            Ok(Box::new(app))
        }),
    )
}
