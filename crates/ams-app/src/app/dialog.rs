//! Questions that stop everything until they are answered: a solid card
//! over a dark veil, its top edge coloured by what kind of question it is
//! (peach for something that cannot be undone, ice for a notice).
//!
//! Something that cannot be undone has to be held down for most of a
//! second, so a stray click never deletes anything. Escape or a click on
//! the veil always backs out; Enter answers a notice.

use super::App;
use crate::chrome;
use crate::env::scan_library;
use crate::icons;
use crate::lang::tr;
use crate::theme::{self, alpha, lerp, white, BAD, DIM, ICE, PEACH, TEXT};
use crate::widgets;
use eframe::egui::epaint::Shadow;
use eframe::egui::{self, pos2, vec2, Align2, Color32, Id, Key, Order, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui};
use std::path::PathBuf;

/// A question that is on screen.
pub(crate) enum Ask {
    /// Delete a song of the library, with everything recorded for it.
    DeleteSong { root: PathBuf, key: String, name: String },
    /// Who makes Sonatina, the licences of what it ships, where the songs are.
    About,
    /// The song-writing model's use terms, before the first song (its
    /// licence, section 5.2: users are bound to them before they use it).
    FlashTerms,
}

/// The sign in a card's round badge.
#[derive(Clone, Copy, PartialEq)]
enum Badge {
    Trash,
    Info,
}

#[derive(PartialEq)]
enum Answer {
    Waiting,
    Back,
    Yes,
}

struct Card<'a> {
    danger: bool,
    badge: Badge,
    title: &'a str,
    body: &'a str,
    yes: &'a str,
    /// The way out, when there is a choice to make.
    back: Option<&'a str>,
}

const HOLD_SECS: f64 = 0.8;
const INK: Color32 = Color32::from_rgb(10, 24, 48);

impl App {
    pub(super) fn ask_window(&mut self, ctx: &egui::Context) {
        let appear = ctx.animate_bool_with_time(Id::new("ask-appear"), self.ask.is_some(), 0.18);
        let Some(ask) = &self.ask else { return };
        let answer = match ask {
            Ask::DeleteSong { name, .. } => {
                let body = tf!("「{name}」的伴奏、录音和修音修改会一起删除，不能恢复。导出过的作品不受影响。", name = name.clone());
                card(ctx, appear, Card { danger: true, badge: Badge::Trash, title: tr("删除这首歌？"), body: &body, yes: tr("按住删除"), back: Some(tr("取消")) })
            }
            Ask::About => {
                let body = self.about();
                card(ctx, appear, Card { danger: false, badge: Badge::Info, title: tr("关于 Sonatina"), body: &body, yes: tr("知道了"), back: None })
            }
            Ask::FlashTerms => {
                let body = crate::write::terms_text();
                card(ctx, appear, Card { danger: false, badge: Badge::Info, title: tr("写歌前，请先同意使用条款"), body: &body, yes: tr("同意并继续"), back: Some(tr("取消")) })
            }
        };
        if answer == Answer::Waiting {
            return;
        }
        if matches!(self.ask, Some(Ask::FlashTerms)) {
            self.ask = None;
            if answer == Answer::Yes {
                self.terms_accepted(ctx);
            } else {
                self.writer.pending_retake = None;
                self.writer.pending = None;
            }
            return;
        }
        if let (Answer::Yes, Some(Ask::DeleteSong { root, key, name })) = (&answer, self.ask.take()) {
            match std::fs::remove_dir_all(&root) {
                Ok(()) => {
                    self.settings.favourites.retain(|k| k != &key);
                    self.settings.save(&self.env.library);
                    self.info(tf!("已删除「{name}」。", name = name));
                }
                Err(e) => self.error(tf!("无法删除「{name}」：{e}", name = name, e = e)),
            }
            self.library = scan_library(&self.env.library);
        }
        self.ask = None;
    }

    /// The About card's text: maker and contact, the separation model's
    /// licence, what happens to the user's audio, where the songs are kept.
    fn about(&self) -> String {
        let mut parts = vec![format!("Sonatina {}　© 2026 Limburgite Inc.\n{}", env!("CARGO_PKG_VERSION"), tr("联系：github.com/Limburgite/Sonatina-Public"))];
        if let Ok(model) = &self.env.model {
            let lic = &model.manifest.license;
            // The manifest writes a licence nobody has stated as "UNCLEAR".
            let weights = if lic.weights.trim().eq_ignore_ascii_case("unclear") { tr("未明确").to_string() } else { lic.weights.to_string() };
            parts.push(tf!("分离模型 {name}：代码 {code}；权重授权：{weights}。", name = model.manifest.name, code = lic.code, weights = weights));
        }
        parts.push(tr("所有处理都在本机完成，不上传任何内容。导出的作品仅供个人使用；公开发布或商用翻唱前，请确认已取得词曲与录音的相应授权。").to_string());
        if !ams_core::channel::is_stable() { parts.push(crate::write::flash_about()); }
        parts.push(tf!("歌曲库位置：{display}", display = self.env.library.display()));
        parts.join("\n\n")
    }
}

fn card(ctx: &egui::Context, appear: f32, card: Card) -> Answer {
    let screen = ctx.screen_rect();
    let ease = 1.0 - (1.0 - appear).powi(3);
    let colour = if card.danger { PEACH } else { ICE };
    const PAD: f32 = 26.0;
    // A long text (the use terms) reads as a page on a wider card; the
    // About card holds paragraphs: wider too, so lines end in whole phrases.
    let width = if card.body.lines().count() > 6 {
        640.0_f32.min(ctx.screen_rect().width() - 40.0)
    } else if card.badge == Badge::Info {
        520.0
    } else {
        440.0
    };
    let measure = ctx.layer_painter(egui::LayerId::background());
    let title = widgets::wrap(&measure, card.title, theme::bold(18.0), TEXT, width - PAD * 2.0);
    let body = widgets::wrap(&measure, card.body, theme::sans(13.5), DIM, width - PAD * 2.0);
    let height = PAD + 46.0 + 14.0 + title.size().y + 8.0 + body.size().y + 24.0 + 36.0 + 22.0;
    let rect = Rect::from_center_size(screen.center() + vec2(0.0, 12.0 * (1.0 - ease)), vec2(width, height));
    let mut answer = Answer::Waiting;
    egui::Area::new(Id::new("ask")).order(Order::Foreground).fixed_pos(screen.min).constrain(false).show(ctx, |ui| {
        ui.set_opacity(ease);
        ui.allocate_rect(screen, Sense::hover());
        let veil = ui.interact(screen, ui.id().with("veil"), Sense::click());
        let painter = ui.painter().clone();
        painter.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(4, 9, 24, 150));
        chrome::title_area(ui, Rect::from_min_size(screen.min, vec2(screen.width(), chrome::TITLE_HEIGHT)));
        ui.interact(rect, ui.id().with("card"), Sense::click());

        painter.add(Shadow { offset: [0, 26], blur: 70, spread: 0, color: Color32::from_black_alpha(160) }.as_shape(rect, 16.0));
        theme::slab(&painter, rect, 16.0, Color32::from_rgb(31, 47, 92), Color32::from_rgb(17, 27, 58));
        painter.rect_stroke(rect, 16.0, Stroke::new(1.0_f32, white(28)), StrokeKind::Inside);
        // The coloured top edge, and the shade under the bottom one.
        painter.with_clip_rect(Rect::from_min_max(rect.min, pos2(rect.right(), rect.top() + 3.0))).rect_filled(rect, 16.0, colour);
        painter.with_clip_rect(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 3.0), rect.max)).rect_filled(rect, 16.0, Color32::from_black_alpha(90));

        let mut y = rect.top() + PAD;
        let badge = pos2(rect.left() + PAD + 23.0, y + 23.0);
        painter.circle_filled(badge, 23.0, alpha(colour, 0.14));
        painter.circle_stroke(badge, 22.5, Stroke::new(1.0_f32, alpha(colour, 0.4)));
        match card.badge {
            Badge::Trash => icons::TRASH.stroke(&painter, badge, 22.0, colour, 1.7),
            Badge::Info => {
                painter.circle_filled(badge + vec2(0.0, -6.5), 1.9, colour);
                painter.line_segment([badge + vec2(0.0, -1.5), badge + vec2(0.0, 7.5)], Stroke::new(2.4_f32, colour));
            }
        }
        y += 46.0 + 14.0;
        painter.galley(pos2(rect.left() + PAD, y), title.clone(), TEXT);
        y += title.size().y + 8.0;
        painter.galley(pos2(rect.left() + PAD, y), body.clone(), DIM);

        let keys = rect.bottom() - 22.0 - 18.0;
        if card.badge==Badge::Info && card.back.is_none() && !ams_core::channel::is_stable() {
            let width=widgets::text_width(&painter,"ACE Music",theme::sans(14.0));
            crate::write::ace_music_link(ui,pos2(rect.left()+PAD+width+4.,keys),rect.left()+PAD);
        }
        let mut right = rect.right() - PAD;
        let escape = ui.input(|i| i.key_pressed(Key::Escape));
        if let (Some(back), false) = (card.back, card.danger) {
            // Something to agree to: Enter agrees, Escape backs out.
            let agree = key_pill(ui, "ask-yes", pos2(right, keys), card.yes, "Enter", true);
            right -= agree.rect.width() + 10.0;
            if agree.clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                answer = Answer::Yes;
            }
            if key_pill(ui, "ask-back", pos2(right, keys), back, "Esc", false).clicked() || escape || veil.clicked() {
                answer = Answer::Back;
            }
        } else if let Some(back) = card.back {
            // A choice: the way out has the key, the other one must be held.
            let (done, width) = hold_pill(ui, "ask-yes", pos2(right, keys), card.yes);
            if done {
                answer = Answer::Yes;
            }
            right -= width + 10.0;
            if key_pill(ui, "ask-back", pos2(right, keys), back, "Esc", false).clicked() || escape || veil.clicked() {
                answer = Answer::Back;
            }
        } else if key_pill(ui, "ask-yes", pos2(right, keys), card.yes, "Enter", true).clicked() || escape || veil.clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
            answer = Answer::Yes;
        }
        chrome::window_buttons(ui, screen);
    });
    answer
}

/// A key with the keyboard key that does the same written on it. `right` is
/// the middle of its right edge.
fn key_pill(ui: &Ui, id: &str, right: Pos2, text: &str, key: &str, solid: bool) -> Response {
    const HEIGHT: f32 = 36.0;
    let painter = ui.painter().clone();
    let (font, small) = (theme::sans(14.0), theme::sans(11.0));
    let key_width = widgets::text_width(&painter, key, small.clone()) + 12.0;
    let width = 16.0 + widgets::text_width(&painter, text, font.clone()) + 9.0 + key_width + 10.0;
    let rect = Rect::from_min_max(pos2(right.x - width, right.y - HEIGHT / 2.0), pos2(right.x, right.y + HEIGHT / 2.0));
    let response = widgets::click(ui, rect, id, true);
    let hot = ui.ctx().animate_bool_with_time(response.id.with("hot"), response.hovered(), 0.12);
    let rect = if response.is_pointer_button_down_on() { rect.shrink(1.0) } else { rect };
    let (fill, ink, chip) = if solid { (white(lerp(232.0, 255.0, hot) as u8), INK, Color32::from_black_alpha(36)) } else { (white(lerp(20.0, 40.0, hot) as u8), TEXT, Color32::from_black_alpha(80)) };
    painter.rect_filled(rect, HEIGHT / 2.0, fill);
    if !solid {
        painter.rect_stroke(rect, HEIGHT / 2.0, Stroke::new(1.0_f32, white(lerp(28.0, 50.0, hot) as u8)), StrokeKind::Inside);
    }
    painter.text(pos2(rect.left() + 16.0, right.y), Align2::LEFT_CENTER, text, font, ink);
    let cap = Rect::from_min_max(pos2(rect.right() - 10.0 - key_width, right.y - 9.0), pos2(rect.right() - 10.0, right.y + 9.0));
    painter.rect_filled(cap, 5.0, chip);
    painter.text(cap.center(), Align2::CENTER_CENTER, key, small, alpha(ink, 0.7));
    response
}

/// A key that has to be held down: it fills from the left while held and
/// answers when full. Returns whether it filled, and its width.
fn hold_pill(ui: &Ui, id: &str, right: Pos2, text: &str) -> (bool, f32) {
    const HEIGHT: f32 = 36.0;
    let painter = ui.painter().clone();
    let font = theme::sans(14.0);
    let width = widgets::text_width(&painter, text, font.clone()) + 36.0;
    let rect = Rect::from_min_max(pos2(right.x - width, right.y - HEIGHT / 2.0), pos2(right.x, right.y + HEIGHT / 2.0));
    let response = ui.interact(rect, ui.id().with(id), Sense::click_and_drag());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let since = response.id.with("since");
    let now = ui.input(|i| i.time);
    let held = if response.is_pointer_button_down_on() {
        let start = ui.ctx().data_mut(|d| *d.get_temp_mut_or(since, now));
        ui.ctx().request_repaint();
        ((now - start) / HOLD_SECS).clamp(0.0, 1.0) as f32
    } else {
        ui.ctx().data_mut(|d| d.remove::<f64>(since));
        0.0
    };
    let hot = ui.ctx().animate_bool_with_time(response.id.with("hot"), response.hovered(), 0.12);
    painter.rect_filled(rect, HEIGHT / 2.0, alpha(BAD, lerp(0.16, 0.24, hot)));
    if held > 0.0 {
        let filled = Rect::from_min_max(rect.min, pos2(rect.left() + rect.width() * held, rect.bottom()));
        painter.with_clip_rect(filled).rect_filled(rect, HEIGHT / 2.0, alpha(BAD, 0.62));
    }
    painter.rect_stroke(rect, HEIGHT / 2.0, Stroke::new(1.0_f32, alpha(BAD, 0.5)), StrokeKind::Inside);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, font, Color32::from_rgb(255, 222, 222));
    if held >= 1.0 {
        ui.ctx().data_mut(|d| d.remove::<f64>(since));
    }
    (held >= 1.0, width)
}
