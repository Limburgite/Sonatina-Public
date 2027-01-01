//! Harmony and doubling in the tracks card of the professional console:
//! each voice switched on or off, the harmony's interval and key, and the
//! level and pan of each. Both start off. A change is built in the
//! background once it is let go, like every other setting there; the
//! voices themselves are made once and kept, so moving a level or a pan
//! afterwards only mixes again.

use crate::lang::{tk, tr};
use crate::pro::{block, chip_row, heading, note, pan_label, slider, stepper, switch};
use crate::sing::scale_name;
use crate::song::voices::{DOUBLE_DB, DOUBLE_PAN, HARMONY_DB, HARMONY_PAN};
use crate::song::Song;
use crate::theme::{self, alpha, DIM, TEXT};
use crate::widgets::Moved;
use ams_sing::session::ScaleKind;
use ams_sing::voices::Interval;
use eframe::egui::{pos2, Align2, Ui};

const INTERVALS: [(Interval, &str); 3] = [(Interval::ThirdAbove, tk("高三度")), (Interval::ThirdBelow, tk("低三度")), (Interval::FifthAbove, tk("高五度"))];
/// 自动, or a key chosen by hand as major or minor.
const KINDS: [(&str, &str); 3] = [("auto", tk("自动")), ("major", tk("大调")), ("minor", tk("小调"))];

/// A voice's name with its switch on the right; true when switched.
fn voice_row(ui: &mut Ui, width: f32, id: &str, name: &str, on: bool) -> bool {
    let r = block(ui, width, 30.0);
    ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, name, theme::sans(13.5), alpha(TEXT, 0.92));
    switch(ui, id, pos2(r.right(), r.center().y), on)
}

/// The section, between the vocal track and the backing track. Returns
/// what moved, and why the voices could not be kept with the project.
pub(crate) fn section(ui: &mut Ui, width: f32, song: &mut Song) -> (Moved, Option<String>) {
    let mut moved = Moved { changed: false, settled: false };
    heading(ui, width, tr("和声与叠唱"));

    if voice_row(ui, width, "pro-harmony", tr("和声"), song.voices.harmony) {
        song.voices.harmony = !song.voices.harmony;
        moved.settled = true;
    }
    if song.voices.harmony {
        let labels: Vec<&str> = INTERVALS.iter().map(|i| tr(i.1)).collect();
        let selected = INTERVALS.iter().position(|i| i.0 == song.voices.interval()).unwrap_or(0);
        if let Some(i) = chip_row(ui, "pro-harmony-interval", width, &labels, selected) {
            if i != selected {
                song.voices.interval = INTERVALS[i].0.key().to_string();
                moved.settled = true;
            }
        }
        // The key, in the key the take was sung in: what the harmony uses.
        // The chips below say whether it is estimated (自动) or chosen.
        let key = song.harmony_key();
        let shown = scale_name(key);
        // Leaving 自动 starts from the key it shows (kept in the song's
        // original key, like a key chosen by hand): a guess a semitone out
        // is one click away, and 大调/小调 fix a major read as minor.
        let sung_shift = song.take_key;
        let take_over = |voices: &mut crate::song::voices::Voices| {
            if voices.chosen_key().is_none() {
                voices.root = (key.root as i32 - sung_shift).rem_euclid(12);
                voices.kind = if key.kind == ScaleKind::Minor { "minor" } else { "major" }.into();
            }
        };
        let r = block(ui, width, 34.0);
        let step = stepper(ui, "pro-harmony-root", r, tr("调"), &shown, tr("和声只唱这个调里的音。自动：与修音后的人声同调；没有修音时，从原唱旋律估计（也会算进你选的升降调）。"));
        if step != 0 {
            take_over(&mut song.voices);
            song.voices.root = (song.voices.root + step).rem_euclid(12);
            moved.settled = true;
        }
        let labels: Vec<&str> = KINDS.iter().map(|k| tr(k.1)).collect();
        let selected = if song.voices.chosen_key().is_none() { 0 } else { KINDS.iter().position(|k| k.0 == song.voices.kind).unwrap_or(1) };
        if let Some(i) = chip_row(ui, "pro-harmony-kind", width, &labels, selected) {
            if i != selected {
                if i == 0 {
                    song.voices.root = -1;
                } else {
                    take_over(&mut song.voices);
                    song.voices.kind = KINDS[i].0.to_string();
                }
                moved.settled = true;
            }
        }
        let v = song.voices.harmony_db;
        let m = slider(ui, width, "pro-harmony-level", tr("音量"), &mut song.voices.harmony_db, -24.0..=3.0, 0.5, HARMONY_DB, &format!("{v:+.1} dB"), tr("相对你的人声：0 dB 时和它一样响。"));
        moved = merge(moved, m);
        let v = song.voices.harmony_pan;
        let m = slider(ui, width, "pro-harmony-pan", tr("声像"), &mut song.voices.harmony_pan, -1.0..=1.0, 0.05, HARMONY_PAN, &pan_label(v), "");
        moved = merge(moved, m);
    } else {
        note(ui, width, tr("在你的人声上方或下方加一条和声：按这首歌的调唱三度或五度，时间和音量带一点自然的出入。"), DIM);
    }
    ui.add_space(4.0);

    if voice_row(ui, width, "pro-double", tr("叠唱"), song.voices.double) {
        song.voices.double = !song.voices.double;
        moved.settled = true;
    }
    if song.voices.double {
        let v = song.voices.double_db;
        let m = slider(ui, width, "pro-double-level", tr("音量"), &mut song.voices.double_db, -24.0..=3.0, 0.5, DOUBLE_DB, &format!("{v:+.1} dB"), tr("相对你的人声：0 dB 时和它一样响。"));
        moved = merge(moved, m);
        let v = song.voices.double_pan;
        let m = slider(ui, width, "pro-double-pan", tr("声像"), &mut song.voices.double_pan, -1.0..=1.0, 0.05, DOUBLE_PAN, &pan_label(v), "");
        moved = merge(moved, m);
    } else {
        note(ui, width, tr("把你的演唱再叠一层：时间和音高差一点点，声音更厚、更宽。"), DIM);
    }

    let failed = if moved.settled { song.save_voices().err().map(|e| tf!("和声设置没有保存成功：{e}", e = e)) } else { None };
    (moved, failed)
}

fn merge(a: Moved, b: Moved) -> Moved {
    Moved { changed: a.changed || b.changed, settled: a.settled || b.settled }
}
