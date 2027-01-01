//! The keys and small parts every screen is built from. All of them are
//! placed at explicit positions: the screens are laid out by hand.

use crate::lang::tr;
use crate::icons::Icon;
use crate::theme::{self, alpha, lerp, white, DIM, ICE, PEACH, TEXT};
use eframe::egui::{pos2, vec2, Align2, Color32, CursorIcon, FontId, Galley, Key, Painter, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2};
use eframe::egui;
use std::hash::Hash;
use std::sync::Arc;
use std::ops::RangeInclusive;

const INK: Color32 = Color32::from_rgb(10, 24, 48);

/// A clickable area with a pointing-hand cursor.
pub fn click(ui: &Ui, rect: Rect, id: impl Hash, enabled: bool) -> Response {
    let response = ui.interact(rect, ui.id().with(id), if enabled { Sense::click() } else { Sense::hover() });
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    response
}

/// 0..1, easing towards 1 while hovered.
fn hover(ui: &Ui, response: &Response) -> f32 {
    ui.ctx().animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.12)
}

fn press_scale(response: &Response) -> f32 {
    if response.is_pointer_button_down_on() {
        0.9
    } else {
        1.0
    }
}

/// A bare glyph key, the way a music player draws its transport: no ring,
/// no disc; a faint halo appears only under the pointer.
pub fn glyph(ui: &Ui, id: impl Hash, centre: Pos2, size: f32, icon: &Icon, solid: bool, enabled: bool, tint: Color32, tip: &str) -> Response {
    let response = click(ui, Rect::from_center_size(centre, Vec2::splat(size * 1.75)), id, enabled);
    let t = hover(ui, &response);
    let painter = ui.painter();
    if t > 0.0 {
        painter.circle_filled(centre, size * 0.88, white((20.0 * t) as u8));
    }
    let colour = alpha(tint, if enabled { lerp(0.88, 1.0, t) } else { 0.28 });
    let drawn = size * press_scale(&response);
    if solid {
        icon.fill(painter, centre, drawn, colour);
    } else {
        icon.stroke(painter, centre, drawn, colour, (size / 13.0).clamp(1.4, 2.4));
    }
    if tip.is_empty() {
        response
    } else {
        response.on_hover_text(tip)
    }
}

/// A frosted round key with a line icon.
pub fn round(ui: &Ui, id: impl Hash, centre: Pos2, diameter: f32, icon: &Icon, enabled: bool, tip: &str) -> Response {
    let response = click(ui, Rect::from_center_size(centre, Vec2::splat(diameter)), id, enabled);
    let t = hover(ui, &response);
    let painter = ui.painter();
    let radius = diameter / 2.0 * press_scale(&response);
    painter.circle_filled(centre, radius, white(lerp(18.0, 38.0, t) as u8));
    painter.circle_stroke(centre, radius - 0.5, Stroke::new(1.0_f32, white(lerp(26.0, 48.0, t) as u8)));
    icon.stroke(painter, centre, diameter * 0.46, alpha(TEXT, if enabled { 0.95 } else { 0.3 }), 1.6);
    if tip.is_empty() {
        response
    } else {
        response.on_hover_text(tip)
    }
}

/// A round key that stays lit while what it switches is on.
pub fn round_switch(ui: &Ui, id: impl Hash, centre: Pos2, diameter: f32, icon: &Icon, on: bool, enabled: bool, tip: &str) -> Response {
    let response = round(ui, id, centre, diameter, icon, enabled, tip);
    if on {
        let painter = ui.painter();
        painter.circle_filled(centre, diameter / 2.0, alpha(ICE, 0.22));
        painter.circle_stroke(centre, diameter / 2.0 - 0.5, Stroke::new(1.4_f32, alpha(ICE, 0.9)));
        icon.stroke(painter, centre, diameter * 0.46, ICE, 1.6);
    }
    response
}

/// An on / off switch, 42 × 24, centred on `centre`.
pub fn toggle(ui: &Ui, id: impl Hash, centre: Pos2, on: bool, enabled: bool, tip: &str) -> Response {
    let rect = Rect::from_center_size(centre, vec2(42.0, 24.0));
    let response = click(ui, rect, id, enabled);
    let response = if tip.is_empty() { response } else { response.on_hover_text(tip) };
    let t = ui.ctx().animate_bool_with_time(response.id.with("on"), on, 0.16);
    let hot = hover(ui, &response);
    let fade = if enabled { 1.0 } else { 0.4 };
    let painter = ui.painter();
    let track = Color32::from_rgb(lerp(46.0, ICE.r() as f32, t) as u8, lerp(58.0, ICE.g() as f32, t) as u8, lerp(92.0, ICE.b() as f32, t) as u8);
    painter.rect_filled(rect, 12.0, alpha(track, fade));
    painter.rect_stroke(rect, 12.0, Stroke::new(1.0_f32, white(lerp(26.0, 60.0, hot) as u8)), StrokeKind::Inside);
    let x = lerp(rect.left() + 12.0, rect.right() - 12.0, t);
    painter.circle_filled(pos2(x, centre.y + 1.0), 9.5, Color32::from_black_alpha(50));
    let knob = Color32::from_rgb(lerp(223.0, INK.r() as f32, t) as u8, lerp(232.0, INK.g() as f32, t) as u8, lerp(240.0, INK.b() as f32, t) as u8);
    painter.circle_filled(pos2(x, centre.y), lerp(9.0, 9.6, hot), alpha(knob, fade));
    response
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pill {
    /// Translucent white: the default key.
    Frost,
    /// Solid white with dark text: the one main action.
    Solid,
    /// Peach: recording and other "live" actions.
    Peach,
    /// A selected chip.
    On,
    /// Text only.
    Ghost,
}

pub fn text_width(painter: &Painter, text: &str, font: FontId) -> f32 {
    painter.layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x
}

pub fn pill_width(painter: &Painter, text: &str, icon: bool, height: f32) -> f32 {
    let font = theme::sans((height * 0.40).clamp(12.0, 15.0));
    text_width(painter, text, font) + height * 0.9 + if icon { height * 0.56 } else { 0.0 }
}

/// A rounded text key (optionally with an icon), `height` tall, with its
/// left edge centred on `left`. Returns the response and the width used.
pub fn pill(ui: &Ui, id: impl Hash, left: Pos2, height: f32, icon: Option<&Icon>, text: &str, style: Pill, enabled: bool) -> (Response, f32) {
    let font = theme::sans((height * 0.40).clamp(12.0, 15.0));
    let width = pill_width(ui.painter(), text, icon.is_some(), height);
    let rect = Rect::from_min_size(pos2(left.x, left.y - height / 2.0), vec2(width, height));
    let response = click(ui, rect, id, enabled);
    let t = hover(ui, &response);
    let painter = ui.painter();
    let radius = height / 2.0;
    let (fill, stroke, ink) = match style {
        Pill::Frost => (white(lerp(18.0, 36.0, t) as u8), white(lerp(26.0, 46.0, t) as u8), TEXT),
        Pill::Solid | Pill::On => (white(lerp(232.0, 255.0, t) as u8), Color32::TRANSPARENT, INK),
        Pill::Peach => (alpha(PEACH, lerp(0.92, 1.0, t)), Color32::TRANSPARENT, INK),
        Pill::Ghost => (white((16.0 * t) as u8), Color32::TRANSPARENT, alpha(TEXT, lerp(0.72, 1.0, t))),
    };
    let fade = if enabled { 1.0 } else { 0.38 };
    let rect = if response.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
    painter.rect_filled(rect, radius, alpha(fill, fade));
    if stroke != Color32::TRANSPARENT {
        painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, alpha(stroke, fade)), StrokeKind::Inside);
    }
    let mut x = rect.left() + height * 0.45;
    if let Some(icon) = icon {
        icon.stroke(painter, pos2(x + height * 0.2, rect.center().y), height * 0.46, alpha(ink, fade), 1.5);
        x += height * 0.56;
    }
    painter.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, text, font, alpha(ink, fade));
    (response, width)
}

/// A navigation word: bright with an underline when selected.
pub fn tab(ui: &Ui, id: impl Hash, left: Pos2, text: &str, on: bool) -> (Response, f32) {
    let font = if on { theme::bold(15.0) } else { theme::sans(15.0) };
    let width = text_width(ui.painter(), text, font.clone());
    let rect = Rect::from_min_size(pos2(left.x - 8.0, left.y - 18.0), vec2(width + 16.0, 36.0));
    let response = click(ui, rect, id, true);
    let t = hover(ui, &response);
    let painter = ui.painter();
    painter.text(left, Align2::LEFT_CENTER, text, font, if on { Color32::WHITE } else { alpha(TEXT, lerp(0.55, 0.9, t)) });
    let line = ui.ctx().animate_bool_with_time(response.id.with("on"), on, 0.18);
    if line > 0.0 {
        let half = width / 2.0 * line;
        let (cx, y) = (left.x + width / 2.0, left.y + 15.0);
        painter.line_segment([pos2(cx - half, y), pos2(cx + half, y)], Stroke::new(2.0_f32, alpha(Color32::WHITE, line)));
    }
    (response, width)
}

/// Room the names of the measured dimensions need, so the bars line up.
pub fn metric_label_width(painter: &Painter, labels: &[&str]) -> f32 {
    labels.iter().map(|l| text_width(painter, l, theme::sans(13.0))).fold(0.0, f32::max) + 14.0
}

/// One measured dimension: name, bar and number. `value` is 0..=100, or
/// `None` when there was nothing to measure. `label_width` comes from
/// [`metric_label_width`].
pub fn metric(painter: &Painter, rect: Rect, label: &str, label_width: f32, value: Option<f32>, lit: f32) {
    let y = rect.center().y;
    painter.text(pos2(rect.left(), y), Align2::LEFT_CENTER, label, theme::sans(13.0), DIM);
    let left = (rect.left() + label_width).min(rect.right() - 90.0);
    let track = Rect::from_min_max(pos2(left, y - 2.5), pos2(rect.right() - 36.0, y + 2.5));
    painter.rect_filled(track, 2.5, white(20));
    match value {
        Some(value) => {
            let filled = Rect::from_min_max(track.min, pos2(track.left() + track.width() * (value / 100.0).clamp(0.0, 1.0) * lit, track.bottom()));
            if filled.width() > 0.5 {
                painter.rect_filled(filled, 2.5, ICE);
                painter.circle_filled(pos2(filled.right(), y), 3.5, Color32::WHITE);
            }
            painter.text(pos2(rect.right(), y), Align2::RIGHT_CENTER, format!("{value:.0}"), theme::bold(14.0), TEXT);
        }
        None => {
            painter.text(pos2(rect.right(), y), Align2::RIGHT_CENTER, "—", theme::sans(14.0), theme::FAINT);
        }
    }
}

/// A thin position line with a knob. Returns the fraction the user moved
/// it to, if they did.
pub fn scrub(ui: &Ui, id: impl Hash, rect: Rect, fraction: f32, enabled: bool) -> Option<f32> {
    let hit = rect.expand2(vec2(0.0, 9.0));
    let response = ui.interact(hit, ui.id().with(id), if enabled { Sense::click_and_drag() } else { Sense::hover() });
    let t = ui.ctx().animate_bool_with_time(response.id.with("hover"), response.hovered() || response.dragged(), 0.12);
    let painter = ui.painter();
    let y = rect.center().y;
    let thickness = lerp(3.0, 5.0, t);
    let track = Rect::from_min_max(pos2(rect.left(), y - thickness / 2.0), pos2(rect.right(), y + thickness / 2.0));
    painter.rect_filled(track, thickness / 2.0, white(30));
    let x = rect.left() + rect.width() * fraction.clamp(0.0, 1.0);
    painter.rect_filled(Rect::from_min_max(track.min, pos2(x, track.bottom())), thickness / 2.0, white(if enabled { 225 } else { 90 }));
    if t > 0.0 && enabled {
        painter.circle_filled(pos2(x, y), 6.0 * t, Color32::WHITE);
    }
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let pointer = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked())?;
    Some(((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0))
}

/// What a [`setting`] did this frame.
pub struct Moved {
    /// The value changed.
    pub changed: bool,
    /// The user let go: a drag ended, or a click, a key or a step button
    /// set the value. Slow work waits for this.
    pub settled: bool,
}

/// A setting with a value along a range: its name and value on one line,
/// a thin track below. Dragging or clicking the track sets the value, the
/// − and + keys and the arrow keys (while the pointer is on it) move it by
/// `step`, and a double click puts it back to `rest`, which is marked on
/// the track. `rect` should be about 52 points tall.
#[allow(clippy::too_many_arguments)]
pub fn setting(ui: &Ui, id: impl Hash + Copy, rect: Rect, label: &str, value: &mut f32, range: RangeInclusive<f32>, step: f32, rest: f32, shown: &str, tip: &str) -> Moved {
    let (lo, hi) = (*range.start(), *range.end());
    let before = *value;
    let mut settled = false;
    let painter = ui.painter().clone();
    let top = rect.top() + 11.0;

    // Value with − and + beside it.
    let plus = pos2(rect.right() - 10.0, top);
    let value_font = theme::bold(13.5);
    let value_width = text_width(&painter, shown, value_font.clone()).max(text_width(&painter, "+00.0 dB", value_font.clone()) - 6.0);
    let value_right = plus.x - 16.0;
    let minus = pos2(value_right - value_width - 14.0, top);
    // The number and step buttons reserve their actual width, even after
    // switching language or changing a one-digit value to three digits.
    let room = (minus.x - 13. - rect.left()).max(0.);
    let mut size = 13.5;
    while size > 11. && text_width(&painter,label,theme::sans(size)) > room { size -= 0.5; }
    let name = elide(&painter,label,theme::sans(size),room);
    let bounds = painter.text(pos2(rect.left(), top), Align2::LEFT_CENTER, &name, theme::sans(size), alpha(TEXT, 0.92));
    if !tip.is_empty() || name != label {
        ui.interact(bounds, ui.id().with((id,"explain")), Sense::hover())
            .on_hover_text(if tip.is_empty() { label } else { tip });
    }
    painter.text(pos2(value_right, top), Align2::RIGHT_CENTER, shown, value_font, Color32::WHITE);
    let snap = |v: f32| ((v / step).round() * step).clamp(lo, hi);
    if glyph(ui, (id, "minus"), minus, 11.0, &crate::icons::MINUS, false, *value > lo, DIM, "").clicked() {
        *value = snap(*value - step);
        settled = true;
    }
    if glyph(ui, (id, "plus"), plus, 11.0, &crate::icons::PLUS, false, *value < hi, DIM, "").clicked() {
        *value = snap(*value + step);
        settled = true;
    }

    // Track.
    let y = rect.top() + 37.0;
    let track = Rect::from_min_max(pos2(rect.left() + 2.0, y - 2.0), pos2(rect.right() - 2.0, y + 2.0));
    let response = ui.interact(track.expand2(vec2(8.0, 11.0)), ui.id().with((id, "track")), Sense::click_and_drag());
    let response = if tip.is_empty() { response } else { response.on_hover_text(tip) };
    let fraction_at = |x: f32| ((x - track.left()) / track.width()).clamp(0.0, 1.0);
    if response.double_clicked() {
        *value = rest.clamp(lo, hi);
        settled = true;
    } else if let Some(pointer) = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked()) {
        *value = snap(lo + (hi - lo) * fraction_at(pointer.x));
        settled |= response.clicked();
    }
    if response.drag_stopped() {
        settled = true;
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        let (left, right) = ui.input(|i| (i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowDown), i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::ArrowUp)));
        if left || right {
            *value = snap(*value + if right { step } else { -step });
            settled = true;
        }
    }
    let t = ui.ctx().animate_bool_with_time(response.id.with("hot"), response.hovered() || response.dragged(), 0.12);
    let x_of = |v: f32| track.left() + track.width() * ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    painter.rect_filled(track, 2.0, white(26));
    let (rest_x, x) = (x_of(rest), x_of(*value));
    if rest > lo && rest < hi {
        painter.line_segment([pos2(rest_x, y - 6.0), pos2(rest_x, y + 6.0)], Stroke::new(1.5_f32, white(70)));
    }
    let (a, b) = if x < rest_x { (x, rest_x) } else { (rest_x, x) };
    if b - a > 0.5 {
        painter.rect_filled(Rect::from_min_max(pos2(a, track.top()), pos2(b, track.bottom())), 2.0, ICE);
    }
    let radius = lerp(7.0, 8.5, t);
    painter.circle_filled(pos2(x, y + 1.5), radius + 2.0, Color32::from_black_alpha(55));
    if response.dragged() {
        painter.circle_filled(pos2(x, y), radius + 5.0, alpha(ICE, 0.22));
    }
    painter.circle_filled(pos2(x, y), radius, Color32::WHITE);
    Moved { changed: *value != before, settled }
}

/// A row of choices that wraps onto more lines when it runs out of width.
/// Returns the index clicked, if any, and the height used.
pub fn chips(ui: &Ui, id: impl Hash + Copy, top_left: Pos2, width: f32, labels: &[&str], selected: usize) -> (Option<usize>, f32) {
    const HEIGHT: f32 = 30.0;
    const GAP: f32 = 8.0;
    let mut clicked = None;
    let (mut x, mut y) = (0.0, 0.0);
    for (i, label) in labels.iter().enumerate() {
        let w = pill_width(ui.painter(), label, false, HEIGHT);
        if x > 0.0 && x + w > width {
            x = 0.0;
            y += HEIGHT + GAP;
        }
        let style = if i == selected { Pill::On } else { Pill::Frost };
        if pill(ui, (id, i), pos2(top_left.x + x, top_left.y + y + HEIGHT / 2.0), HEIGHT, None, label, style, true).0.clicked() {
            clicked = Some(i);
        }
        x += w + GAP;
    }
    (clicked, y + HEIGHT)
}

/// Height [`chips`] will take, for laying out before drawing.
pub fn chips_height(painter: &Painter, width: f32, labels: &[&str]) -> f32 {
    const HEIGHT: f32 = 30.0;
    const GAP: f32 = 8.0;
    let (mut x, mut y) = (0.0, 0.0);
    for label in labels {
        let w = pill_width(painter, label, false, HEIGHT);
        if x > 0.0 && x + w > width {
            x = 0.0;
            y += HEIGHT + GAP;
        }
        x += w + GAP;
    }
    y + HEIGHT
}

/// Export formats by kind; for the lossless kinds, the resolutions. Keys
/// are those of `app::FORMATS`.
const FORMAT_FAMILIES: [(&str, &[(&str, &str)]); 5] = [
    ("MP3", &[("mp3", "320 kbps")]),
    ("AAC", &[("m4a", "M4A · 256 kbps")]),
    ("ALAC", &[("alac", "24-bit · 48 kHz"), ("alac441s", "16-bit · 44.1 kHz"), ("alac441", "24-bit · 44.1 kHz"), ("alac96", "24-bit · 96 kHz"), ("alac192", "24-bit · 192 kHz")]),
    ("FLAC", &[("flac", "24-bit · 48 kHz"), ("flac96", "24-bit · 96 kHz"), ("flac441s", "16-bit · 44.1 kHz"), ("flac441", "24-bit · 44.1 kHz"), ("flac192", "24-bit · 192 kHz")]),
    ("WAV", &[("wav", "24-bit · 48 kHz"), ("wav96", "32-bit float · 96 kHz"), ("wav441s", "16-bit · 44.1 kHz"), ("wav441", "24-bit · 44.1 kHz"), ("wav192", "24-bit · 192 kHz")]),
];

// Use a stable two-row dock. Switching between a fixed bitrate and
// selectable lossless resolutions must not shift the buttons mid-click.
fn format_columns(width: f32) -> usize {
    if width >= 216. { 5 } else if width >= 132. { 3 } else { 2 }
}

pub fn format_choice_height(_painter: &Painter, width: f32, _key: &str) -> f32 {
    FORMAT_FAMILIES.len().div_ceil(format_columns(width)) as f32 * 34. + 38.
}

pub fn format_choice(ui: &mut Ui, id: &str, width: f32, key: &mut String) -> bool {
    let family_of = |key: &str| FORMAT_FAMILIES.iter()
        .position(|(_, v)| v.iter().any(|(k, _)| *k == key)).unwrap_or(0);
    let family = family_of(key);
    let mut changed = false;
    let cols = format_columns(width);
    let height = format_choice_height(ui.painter(), width, key);
    let dock = ui.allocate_exact_size(vec2(width, height), Sense::hover()).0;
    for (row, group) in FORMAT_FAMILIES.chunks(cols).enumerate() {
        let line = Rect::from_min_size(dock.min + vec2(0., row as f32 * 34.), vec2(width, 31.));
        ui.painter().rect_filled(line, 11., Color32::from_black_alpha(54));
        let span = (width - 4.) / group.len() as f32;
        for (i, &(label, variants)) in group.iter().enumerate() {
            let index = row * cols + i;
            let part = Rect::from_min_size(line.min + vec2(2. + span * i as f32, 2.), vec2(span, 27.));
            let hit = click(ui, part, ((id, "kind"), index), true);
            if hit.clicked() && family != index {
                *key = variants[0].0.to_owned();
                changed = true;
            }
            let active = family == index;
            if active || hit.hovered() {
                ui.painter().rect_filled(part.shrink2(vec2(0.5, 0.)), 9., if active { ICE } else { white(23) });
            }
            let (name, font) = fit_title(ui.painter(), label, 12., 10., span - 5.);
            ui.painter().text(part.center(), Align2::CENTER_CENTER, name, font, if active { INK } else { TEXT });
        }
    }

    let (codec, variants) = FORMAT_FAMILIES[family_of(key)];
    let slot = Rect::from_min_size(pos2(dock.left(), dock.bottom() - 34.), vec2(width, 31.));
    if variants.len() > 1 {
        let selected = variants.iter().position(|v| v.0 == key.as_str()).unwrap_or(0);
        let resolution = variants[selected].1;
        let mut picker = ui.new_child(egui::UiBuilder::new().id_salt((id, "resolution-row"))
            .max_rect(slot).layout(egui::Layout::top_down(egui::Align::Min)));
        picker.spacing_mut().interact_size.y = 31.;
        picker.spacing_mut().item_spacing.y = 4.;
        // The container is shared by AAC and ALAC. Show M4A on both.
        let shown = if codec=="ALAC" && width>=205. {
            format!("M4A · {resolution}")
        } else {resolution.to_owned()};
        egui::ComboBox::from_id_salt((id,"resolution")).width(width)
            .selected_text(egui::RichText::new(shown).font(theme::sans(12.5))).truncate()
            .show_ui(&mut picker, |ui| {
                for &(code, label) in variants {
                    if ui.selectable_label(key == code, label).clicked() && key != code {
                        *key = code.to_owned();
                        changed = true;
                    }
                }
            });
    } else {
        ui.painter().rect_filled(slot, 10., white(11));
        ui.painter().text(slot.left_center() + vec2(12., 0.), Align2::LEFT_CENTER, variants[0].1, theme::sans(12.5), TEXT);
    }
    changed
}

/// Punctuation that must not begin a line in Chinese or Japanese text.
/// egui already knows the half-width forms and 、。 but will still start a
/// line with the full-width ones (，：；？！）and so on).
const NO_LINE_START: &str = "。，．：；？！）］｝」』】〉》〕…‥";

/// Keep short labels and explanations from leaving just a word, unit or
/// punctuation on a line of its own. Only accept native soft-break layouts
/// that preserve the line count and keep the original string intact.
fn balance_tail(painter: &Painter, text: &str, font: &FontId, colour: Color32, width: f32, original: Arc<Galley>) -> Arc<Galley> {
    let n=original.rows.len();
    if !(2..=4).contains(&n) || text.contains('\n') || !width.is_finite()
        || width < 9.*font.size || original.rows[n-1].rect.width() > width*0.32 {
        return original;
    }
    for ratio in [0.80, 0.68, 0.9] {
        let candidate=painter.layout(text.to_owned(),font.clone(),colour,width*ratio);
        if candidate.rows.len()!=n || candidate.rows[n-1].rect.width()<width*0.36 {continue;}
        // Preserve word boundaries in Latin text, as well as CJK punctuation.
        let no_mid_word=candidate.rows.windows(2).all(|pair|{
            let last=pair[0].glyphs.last().map(|g|g.chr).unwrap_or(' ');
            let first=pair[1].glyphs.first().map(|g|g.chr).unwrap_or(' ');
            let latin=|c:char| c<='\u{024f}' && c.is_alphanumeric();
            !NO_LINE_START.contains(first) && !(latin(last) && latin(first))
        });
        if no_mid_word {return candidate;}
    }
    original
}

/// Text laid out to wrap at `width`. When a wrapped line would start with
/// closing punctuation, the character before it moves down with it, as
/// typesetting in Chinese and Japanese expects.
pub fn wrap(painter: &Painter, text: &str, font: FontId, colour: Color32, width: f32) -> Arc<Galley> {
    let mut text = text.to_owned();
    for _ in 0..8 {
        let galley = painter.layout(text.clone(), font.clone(), colour, width);
        let mut start = 0;
        let mut carry = None;
        for (i, row) in galley.rows.iter().enumerate() {
            let previous = i.checked_sub(1).map(|p| &galley.rows[p]);
            let wrapped = previous.is_some_and(|p| !p.ends_with_newline && p.glyphs.len() >= 2);
            if wrapped && row.glyphs.first().is_some_and(|g| NO_LINE_START.contains(g.chr)) {
                carry = Some(start - 1);
                break;
            }
            start += row.char_count_including_newline();
        }
        let Some(at) = carry else { return balance_tail(painter,&text,&font,colour,width,galley) };
        let Some((byte, _)) = text.char_indices().nth(at) else { return galley };
        text.insert(byte, '\n');
    }
    painter.layout(text, font, colour, width)
}

/// Text wrapped to `width`; returns the height it took.
pub fn paragraph(painter: &Painter, top_left: Pos2, width: f32, text: &str, font: FontId, colour: Color32) -> f32 {
    let galley = wrap(painter, text, font, colour, width);
    let height = galley.size().y;
    painter.galley(top_left, galley, colour);
    height
}

/// A lyric line centred on `centre`, shrunk to fit `max_width`, with the
/// first `fraction` of its width lit: the line's progress.
pub fn lyric(painter: &Painter, centre: Pos2, max_width: f32, text: &str, size: f32, base: Color32, lit: Color32, fraction: f32) {
    let mut size = size;
    let mut galley = painter.layout_no_wrap(text.to_owned(), theme::lyric(size), base);
    while galley.size().x > max_width && size > 13.0 {
        size *= (max_width / galley.size().x).clamp(0.6, 0.97);
        galley = painter.layout_no_wrap(text.to_owned(), theme::lyric(size), base);
    }
    let rect = Rect::from_center_size(centre, galley.size());
    painter.galley(rect.min, galley, base);
    if fraction > 0.0 {
        let lit_galley = painter.layout_no_wrap(text.to_owned(), theme::lyric(size), lit);
        let clip = Rect::from_min_max(rect.min - vec2(0.0, 8.0), pos2(rect.left() + rect.width() * fraction.min(1.0), rect.bottom() + 8.0));
        painter.with_clip_rect(clip.intersect(painter.clip_rect())).galley(rect.min, lit_galley, lit);
    }
}

/// The microphone as a pill: device name and a live level. Returns whether
/// it was clicked.
pub fn mic_pill(ui: &Ui, id: impl Hash, right: Pos2, height: f32, device: Option<&str>, level: f32, recording: bool) -> Response {
    let name = match device {
        Some(name) => {
            let short: String = name.chars().take(18).collect();
            if short.len() < name.len() { format!("{short}…") } else { short }
        }
        None => tr("麦克风未打开").to_string(),
    };
    let font = theme::sans(12.5);
    let width = text_width(ui.painter(), &name, font.clone()) + height * 1.5 + 44.0;
    let rect = Rect::from_min_size(pos2(right.x - width, right.y - height / 2.0), vec2(width, height));
    let response = click(ui, rect, id, !recording);
    let t = hover(ui, &response);
    let painter = ui.painter();
    painter.rect_filled(rect, height / 2.0, white(lerp(16.0, 32.0, t) as u8));
    painter.rect_stroke(rect, height / 2.0, Stroke::new(1.0_f32, white(26)), StrokeKind::Inside);
    let lit = device.is_some();
    crate::icons::MIC.stroke(painter, pos2(rect.left() + height * 0.55, rect.center().y), height * 0.5, if recording { PEACH } else { alpha(TEXT, if lit { 0.95 } else { 0.5 }) }, 1.5);
    painter.text(pos2(rect.left() + height, rect.center().y), Align2::LEFT_CENTER, name, font, alpha(TEXT, if lit { 0.92 } else { 0.55 }));
    // Level: five small bars, lit by the real input level in decibels.
    let db = (20.0 * level.max(1e-4).log10()).clamp(-50.0, 0.0);
    let filled = if lit { ((db + 50.0) / 50.0 * 5.0).round() as usize } else { 0 };
    for i in 0..5 {
        let x = rect.right() - height * 0.5 - 30.0 + i as f32 * 6.0;
        let h = 4.0 + i as f32 * 2.2;
        let colour = if i < filled { if i == 4 { theme::BAD } else { ICE } } else { white(34) };
        painter.rect_filled(Rect::from_min_max(pos2(x, rect.center().y + 6.0 - h), pos2(x + 3.0, rect.center().y + 6.0)), 1.5, colour);
    }
    response.on_hover_text(if recording {
        tr("正在录音")
    } else if lit {
        tr("麦克风已打开，显示音准和电平，不保存录音。点击关闭。")
    } else {
        tr("点击打开麦克风查看音准和电平，不保存录音。")
    })
}

/// What became of a [`toast`] this frame.
#[derive(PartialEq, Eq)]
pub enum Toasted {
    Shown,
    Dismissed,
    /// Its extra key (such as "undo") was pressed.
    Acted,
}

/// A message that floats over everything near the bottom of `area`. A
/// notice goes away by itself after a few seconds (a line along its bottom
/// edge shows how long is left; the pointer resting on it holds it), an
/// error stays until it is dismissed. `action` adds one more key.
pub fn toast(ctx: &egui::Context, area: Rect, is_error: bool, text: &str, action: Option<&str>) -> Toasted {
    use std::hash::Hasher;
    let measure = ctx.layer_painter(egui::LayerId::background());
    let colour = if is_error { theme::BAD } else { ICE };
    let ok = tr("好");
    let keys = pill_width(&measure, ok, false, 28.0) + action.map_or(0.0, |a| pill_width(&measure, a, false, 28.0) + 8.0);
    let room = (area.width() - 80.0).min(760.0) - 62.0 - keys;
    let galley = wrap(&measure, text, theme::sans(13.5), TEXT, room);
    let size = vec2((galley.size().x + 62.0 + keys).max(300.0), galley.size().y + 26.0);

    // When this text first came up.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let (stamp, now) = (hasher.finish(), ctx.input(|i| i.time));
    let memory = egui::Id::new("toast-since");
    let mut since = ctx.data_mut(|d| {
        let kept = d.get_temp_mut_or(memory, (stamp, now));
        if kept.0 != stamp {
            *kept = (stamp, now);
        }
        kept.1
    });
    let rise: f32 = ((now - since) / 0.22).clamp(0.0, 1.0) as f32;
    let rise = 1.0 - (1.0 - rise).powi(3);
    let rect = Rect::from_min_size(pos2(area.center().x - size.x / 2.0, area.bottom() - size.y - 22.0 + 18.0 * (1.0 - rise)), size);
    let life = (4.5 + text.chars().count() as f64 * 0.05).min(12.0);
    let mut result = Toasted::Shown;
    egui::Area::new(egui::Id::new("toast")).order(egui::Order::Tooltip).fixed_pos(rect.min).constrain(false).show(ctx, |ui| {
        ui.set_opacity(rise);
        ui.allocate_rect(rect, Sense::hover());
        // Swallow clicks so they do not reach what is underneath.
        let body = ui.interact(rect, ui.id().with("toast-body"), Sense::click());
        if body.hovered() && !is_error {
            since = now;
            ctx.data_mut(|d| d.insert_temp(memory, (stamp, now)));
        }
        let painter = ui.painter().clone();
        painter.add(egui::epaint::Shadow { offset: [0, 14], blur: 40, spread: 0, color: Color32::from_black_alpha(130) }.as_shape(rect, 14.0));
        theme::slab(&painter, rect, 14.0, Color32::from_rgb(30, 46, 90), Color32::from_rgb(17, 27, 58));
        painter.rect_stroke(rect, 14.0, Stroke::new(1.0_f32, alpha(colour, 0.5)), StrokeKind::Inside);
        painter.circle_filled(pos2(rect.left() + 22.0, rect.top() + 22.0), 4.0, colour);
        painter.galley(pos2(rect.left() + 38.0, rect.top() + 13.0), galley.clone(), TEXT);
        let mut x = rect.right() - 12.0 - keys;
        if let Some(action) = action {
            let (response, width) = pill(ui, "toast-act", pos2(x, rect.top() + 22.0), 28.0, None, action, Pill::Solid, true);
            if response.clicked() {
                result = Toasted::Acted;
            }
            x += width + 8.0;
        }
        if pill(ui, "toast-ok", pos2(x, rect.top() + 22.0), 28.0, None, ok, Pill::Frost, true).0.clicked() {
            result = Toasted::Dismissed;
        }
        if !is_error {
            let left = (1.0 - (now - since) / life).clamp(0.0_f64, 1.0) as f32;
            let line = Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.5), pos2(rect.left() + rect.width() * left, rect.bottom()));
            painter.with_clip_rect(line).rect_filled(rect, 14.0, alpha(ICE, 0.85));
            if left <= 0.0 && result == Toasted::Shown {
                result = Toasted::Dismissed;
            }
            crate::frame::after(ctx, std::time::Duration::from_millis(30));
        } else if rise < 1.0 {
            ctx.request_repaint();
        }
    });
    result
}

/// `text` cut down with an ellipsis until it fits `max_width`.
/// A paragraph that must stay inside `rect`: set smaller if need be (down
/// to `min_size`), then cut short with "…" after the last line that fits.
/// Returns the height used.
pub fn fit_paragraph(painter: &Painter, rect: Rect, text: &str, size: f32, min_size: f32, colour: Color32) -> f32 {
    let mut s = size;
    loop {
        let galley = wrap(painter, text, theme::sans(s), colour, rect.width());
        let height = galley.size().y;
        if height <= rect.height() {
            painter.galley(rect.min, galley, colour);
            return height;
        }
        if s - 0.5 >= min_size {
            s -= 0.5;
            continue;
        }
        was_cut(text);
        let row_height = height / galley.rows.len().max(1) as f32;
        let rows = ((rect.height() / row_height).floor() as usize).max(1);
        let mut cut: Vec<char> = text.chars().take(galley.rows.iter().take(rows).map(|r| r.char_count_including_newline()).sum()).collect();
        loop {
            let candidate = format!("{}…", cut.iter().collect::<String>().trim_end());
            let laid = wrap(painter, &candidate, theme::sans(s), colour, rect.width());
            if laid.rows.len() <= rows || cut.is_empty() {
                let height = laid.size().y;
                painter.galley(rect.min, laid, colour);
                return height;
            }
            cut.pop();
        }
    }
}

/// Texts that had to be cut short with "…" since the program started. No
/// text of the interface itself should ever be in here, in any language:
/// the self-check (`--screenshot`) lists them so that a label that does
/// not fit is noticed. Names from outside (songs, files) may be.
static CUT: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

fn was_cut(text: &str) {
    if let Ok(mut cut) = CUT.lock() {
        cut.insert(text.to_string());
    }
}

pub fn cut_texts() -> Vec<String> {
    CUT.lock().map(|cut| cut.iter().cloned().collect()).unwrap_or_default()
}

/// `text` in `font` within `room`, whole: on as many rows as fit there, set
/// smaller if need be (down to `min_size`). `None` when even that has no
/// room for all of it; it is never cut.
pub fn whole(painter: &Painter, text: &str, font: FontId, min_size: f32, colour: Color32, room: egui::Vec2) -> Option<Arc<Galley>> {
    let mut size = font.size;
    loop {
        let galley = wrap(painter, text, FontId::new(size, font.family.clone()), colour, room.x);
        if galley.size().x <= room.x + 0.5 && galley.size().y <= room.y { return Some(galley); }
        if size <= min_size { return None; }
        size = (size - 0.5).max(min_size);
    }
}

/// A one-line title in bold: smaller (down to `min_size`) when it is wider
/// than `width`, then cut short. Returns the text to draw and its font.
pub fn fit_title(painter: &Painter, text: &str, size: f32, min_size: f32, width: f32) -> (String, FontId) {
    let full = text_width(painter, text, theme::bold(size));
    let mut s = if full <= width { size } else { (size * width / full).floor().max(min_size) };
    // Glyph advances are rounded at the active DPI. The proportional
    // estimate can still overflow even though a smaller whole title fits.
    while s > min_size && text_width(painter,text,theme::bold(s)) > width {
        s = (s - 0.5).max(min_size);
    }
    (elide(painter, text, theme::bold(s), width), theme::bold(s))
}

pub fn elide(painter: &Painter, text: &str, font: FontId, max_width: f32) -> String {
    if text_width(painter, text, font.clone()) <= max_width {
        return text.to_string();
    }
    was_cut(text);
    let mut chars: Vec<char> = text.chars().collect();
    while chars.len() > 1 {
        chars.pop();
        let candidate: String = chars.iter().collect::<String>() + "…";
        if text_width(painter, &candidate, font.clone()) <= max_width {
            return candidate;
        }
    }
    "…".to_string()
}

#[cfg(test)]
mod presentation_tests {
    use super::*;
    #[test]
    fn format_dock_keeps_bounds_and_switches_encoders() {
        let ctx=egui::Context::default();
        theme::setup(&ctx,crate::lang::current());
        for width in [190.,295.,384.] {
            let mut selected=String::from("mp3");
            let mut origin=Pos2::ZERO;
            let mut frame=|key:&mut String,events|{
                let input=egui::RawInput{events,screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(520.,220.))),..Default::default()};
                let _=ctx.run(input,|ctx|{
                    egui::CentralPanel::default().show(ctx,|ui|{
                        ui.spacing_mut().item_spacing=Vec2::ZERO;
                        origin=ui.cursor().min;
                        let height=format_choice_height(ui.painter(),width,key);
                        format_choice(ui,"export-test",width,key);
                        assert_eq!(height,format_choice_height(ui.painter(),width,key));
                        assert!((ui.cursor().top()-origin.y-height).abs()<0.5);
                    });
                });
                origin
            };
            let start=frame(&mut selected,vec![]);
            let cols=format_columns(width);
            let mut idx=0;
            for (row,group) in FORMAT_FAMILIES.chunks(cols).enumerate() {
                for (i,(_,variants)) in group.iter().enumerate() {
                    let pos=start+vec2(width*(i as f32+0.5)/group.len() as f32,15.+row as f32*34.);
                    frame(&mut selected,vec![egui::Event::PointerMoved(pos)]);
                    for pressed in [true,false] {
                        frame(&mut selected,vec![egui::Event::PointerButton{pos,button:egui::PointerButton::Primary,pressed,modifiers:egui::Modifiers::NONE}]);
                    }
                    assert_eq!(selected,variants[0].0,"width={width}, codec={idx}");
                    idx+=1;
                }
            }
        }
    }

    #[test]
    fn short_tails_reflow_without_added_rows_or_content_edits() {
        let ctx=egui::Context::default();
        theme::setup(&ctx,crate::lang::current());
        let _=ctx.run(egui::RawInput::default(),|ctx|{
            let p=ctx.layer_painter(egui::LayerId::background());
            let font=theme::sans(13.);
            for (head,tail) in [
                ("This parameter preserves pitch in the"," mix."),
                ("Resampling from 48 to 192 kHz adds no detail to the"," source."),
                ("Die Tonhöhe weicht um mehrere"," Cent ab."),
                ("La hauteur est ajustée à chaque"," note."),
                ("按原唱旋律修音。有声段音高偏差中位数 45 → 25 ","音分。")
            ] {
                let text=format!("{head}{tail}");
                let width=text_width(&p,head,font.clone())+2.;
                let raw=p.layout(text.clone(),font.clone(),TEXT,width);
                let final_text=wrap(&p,&text,font.clone(),TEXT,width);
                assert_eq!(raw.rows.len(),final_text.rows.len(),"{text}");
                assert_eq!(final_text.text(),text);
                assert!(final_text.rows.last().unwrap().rect.width()>=width*0.32,"{text}");
            }
            let deliberate="A title with a unit\nHz";
            let kept=wrap(&p,deliberate,font,TEXT,220.);
            assert_eq!(kept.rows.len(),2);
            assert_eq!(kept.text(),deliberate);
        });
    }
}
