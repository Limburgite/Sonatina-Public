//! "MIDI" beside the export of the finished song: the sung melody as a
//! Standard MIDI File, with the original melody as a second track if
//! wanted (a choice kept in the settings, like the audio format). A panel
//! over the card says what goes into the file (tempo, lyrics) before the
//! file is chosen.

use crate::env::Settings;
use crate::icons::{self, Icon};
use crate::lang::tr;
use crate::pro::{block, note, switch};
use crate::song::Song;
use crate::theme::{self, alpha, DIM, FAINT, TEXT};
use crate::widgets::{self, Pill};
use eframe::egui::{self, pos2, Align2, Color32, Id, Pos2, Rect, Ui};
use std::path::Path;

/// Two quavers: the button's icon (alone when there is no room for its name).
static NOTE: Icon = Icon::new("M9 18V5l10-2v12M9 18a3 3 0 1 1-6 0 3 3 0 0 1 6 0zM19 15a3 3 0 1 1-6 0 3 3 0 0 1 6 0zM9 9l10-2");

fn popup_id() -> Id {
    Id::new("midi-export")
}

/// The button, its left edge at `left` (vertical centre), as a pill when it
/// fits in `room` and as a round icon otherwise. Its panel opens above it
/// as a sheet over `over` (the card's content, title included), growing
/// past it only when its text needs more room. Returns the width the
/// button took and the requested destination, if any.
#[allow(clippy::too_many_arguments)]
pub(crate) fn button(ui: &mut Ui, song: &mut Song, left: Pos2, room: f32, over: Rect, library: &Path, settings: &mut Settings, screen: Option<&str>, busy: bool) -> (f32, Option<std::path::PathBuf>) {
    let id = popup_id();
    let enabled = song.take.is_some() && !busy;
    let tip = tr("把你唱的旋律导出成 MIDI 文件");
    let pill = widgets::pill_width(ui.painter(), "MIDI", true, 38.0);
    let (response, width) = if pill <= room {
        let (response, width) = widgets::pill(ui, "midi", left, 38.0, Some(&NOTE), "MIDI", Pill::Ghost, enabled);
        (response.on_hover_text(tip), width)
    } else {
        (widgets::round(ui, "midi", pos2(left.x + 19.0, left.y), 38.0, &NOTE, enabled, &format!("MIDI
{tip}")), 38.0)
    };
    let open_key = id.with("open");
    let mut open = ui.data(|d| d.get_temp::<bool>(open_key)).unwrap_or(false);
    if response.clicked() {
        open = !open;
    }
    // Self-check (`--screen tune-midi`): the panel open.
    open = enabled && (open || screen == Some("tune-midi"));
    let mut with_original = settings.midi_with_original;
    let mut save = false;
    if open {
        // A sheet over the whole card, a little wider and taller than its
        // content, down to 6 px above the button (over the format choice):
        // nothing of the card is left half covered at its edges. Opaque, on
        // the deep blue of dialogs and toasts. The background is drawn at
        // the size measured last frame (the first frame of an area only
        // measures and is not drawn); the text lines up with the card's.
        let sheet = Rect::from_min_max(pos2(over.left() - 12.0, over.top() - 8.0), pos2(over.right() + 12.0, response.rect.top() - 6.0));
        let frame = egui::Frame::popup(ui.style()).inner_margin(egui::Margin::symmetric(12, 10)).fill(Color32::TRANSPARENT).shadow(egui::Shadow::NONE);
        let radius = ui.visuals().menu_corner_radius.nw as f32;
        let shadow = ui.visuals().popup_shadow;
        let size = egui::AreaState::load(ui.ctx(), id).and_then(|s| s.size);
        let margin = frame.total_margin().sum();
        let (inner, height) = (sheet.width() - margin.x, sheet.height() - margin.y);
        let shown = egui::Area::new(id)
            .kind(egui::UiKind::Popup)
            .order(egui::Order::Foreground)
            .fixed_pos(sheet.left_bottom())
            .pivot(Align2::LEFT_BOTTOM)
            .show(ui.ctx(), |ui| {
                if let Some(size) = size {
                    let back = Rect::from_min_size(ui.max_rect().min, size);
                    ui.painter().add(shadow.as_shape(back, radius));
                    theme::slab(ui.painter(), back, radius, Color32::from_rgb(31, 47, 92), Color32::from_rgb(17, 27, 58));
                }
                frame.show(ui, |ui| {
                    ui.set_width(inner);
                    save = panel(ui, song, library, inner, height, &mut with_original);
                });
            });
        // A click anywhere else, or Escape, closes it.
        let away = shown.response.clicked_elsewhere() && response.clicked_elsewhere();
        if away || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
    }
    ui.data_mut(|d| d.insert_temp(open_key, open && !save));
    if with_original != settings.midi_with_original {
        settings.midi_with_original = with_original;
        settings.save(library);
    }
    if !save {
        return (width, None);
    }
    let name = tf!("{name} - 我的演唱.{extension}", name = song.name(), extension = "mid");
    let folder = crate::works::Works::folder(library);
    let _ = std::fs::create_dir_all(&folder);
    let Some(path) = rfd::FileDialog::new().set_directory(&folder).set_file_name(name).add_filter("MIDI", &["mid"]).save_file() else { return (width, None) };
    (width, Some(path))
}

/// What the file will hold, the choice of a second track, and the key that
/// writes it, at the bottom of at least `height`. True when that was
/// clicked.
fn panel(ui: &mut Ui, song: &Song, library: &Path, width: f32, height: f32, with_original: &mut bool) -> bool {
    ui.spacing_mut().item_spacing.y = 4.0;
    let top = ui.cursor().top();
    let r = block(ui, width, 26.0);
    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, tr("导出 MIDI"), theme::bold(15.0), TEXT);
    let about = if song.tuned.is_some() {
        tr("把修音后的旋律存成 MIDI 文件，力度跟着你唱的轻重，可以在编曲或打谱软件里接着用。")
    } else {
        tr("把你唱的旋律存成 MIDI 文件，力度跟着你唱的轻重，可以在编曲或打谱软件里接着用。")
    };
    note(ui, width, about, DIM);
    ui.add_space(2.0);
    let r = block(ui, width, 30.0);
    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, tr("加上原唱旋律"), theme::sans(13.5), alpha(TEXT, 0.92));
    if switch(ui, "midi-original", pos2(r.right(), r.center().y), *with_original) {
        *with_original = !*with_original;
    }
    note(ui, width, tr("作为第二轨，和你唱的在同一个调上。"), FAINT);
    ui.add_space(2.0);
    let tempo = match song.written_tempo(library) {
        Some(bpm) => tf!("速度 {bpm} BPM：写歌时定的速度，音符落在拍子上。", bpm = bpm),
        None => tr("这首歌的速度未知，按 120 BPM 写入：音符仍在你唱的时间上，只是和小节线对不上。").to_string(),
    };
    note(ui, width, &tempo, DIM);
    let lines = song.dir.project.lyrics.as_ref().map_or(0, |l| l.lines.iter().filter(|l| !l.text.trim().is_empty()).count());
    if lines > 0 {
        note(ui, width, tr("歌词按句写入，放在每句开始的地方。"), DIM);
    }
    ui.add_space(4.0);
    // The key sits at the bottom, right above the button that opened it.
    ui.add_space((height - (ui.cursor().top() - top) - 36.0).max(0.0));
    let r = block(ui, width, 36.0);
    widgets::pill(ui, "midi-save", pos2(r.left(), r.center().y), 34.0, Some(&icons::SHARE), tr("导出 MIDI"), Pill::Solid, true).0.clicked()
}
