//! Practice tools on the karaoke page and the stage: choosing what to loop
//! (on the pitch river, on the lyrics, or with L for the line at hand), the
//! strip above the river that says what is going on and offers the next
//! step, the loop key, the tempo control, and the self-check pictures.

use crate::app::{Act, App, Tab};
use crate::icons::{self, Icon};
use crate::lang::tr;
use crate::song::{Song, Stage, MAX_TEMPO, MIN_TEMPO, PREROLL_SECS, TEMPO_STEP};
use crate::theme::{self, alpha, white, DIM, ICE, PEACH, TEXT, WARN};
use crate::widgets::{self, Pill};
use eframe::egui::{pos2, vec2, Align2, Color32, CursorIcon, FontId, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, Ui};

/// A dial with its needle: the tempo.
pub(crate) static TEMPO: Icon = Icon::new("M12 14l4-4M3.3 19a10 10 0 1 1 17.4 0");

/// Two arrows going round.
pub(crate) static LOOP: Icon = Icon::new("M17 2.5l3.5 3.5-3.5 3.5M3.5 11.5V10a4 4 0 0 1 4-4h13M7 21.5 3.5 18 7 14.5M20.5 12.5V14a4 4 0 0 1-4 4h-13");

/// What the singer asked for.
#[derive(Clone, Copy, Debug)]
pub enum Do {
    /// Loop judged lines first..=last.
    Lines(usize, usize),
    /// Loop a stretch of a song without lines (song seconds).
    Range(f64, f64),
    /// The loop key or L: loop the line at hand, or stop looping.
    Toggle,
    /// The record key while practising or singing a line again.
    Record,
    /// Sing the looped lines again into the take.
    Punch,
    /// Hear the new version of the line (true) or the old one.
    Hear(bool),
    Keep,
    Undo,
    /// ✕ or Esc: leave the innermost practice state.
    Escape,
    /// Tempo up or down a step.
    Tempo(i32),
    /// Back to the original tempo.
    TempoBack,
}

/// "第 3 句", "第 3–5 句", or the times of a stretch without lines.
fn lines_label(song: &Song) -> String {
    let Some(looped) = &song.practice.looped else { return String::new() };
    match looped.lines {
        Some((a, b)) if a == b => tf!("第 {n} 句", n = a + 1),
        Some((a, b)) => tf!("第 {a}–{b} 句", a = a + 1, b = b + 1),
        None => format!("{}–{}", crate::app::clock(looped.from), crate::app::clock(looped.to)),
    }
}

/// "速度 85%".
pub(crate) fn tempo_label(percent: u32) -> String {
    tf!("速度 {n}%", n = percent)
}

/// How a line sung in practice compares with the same line of the take.
pub(crate) fn delta_text(delta: f32) -> (String, Color32) {
    if delta.round() == 0.0 {
        (tr("和现有录音持平").into(), DIM)
    } else {
        (tf!("比现有录音 {delta}", delta = format!("{:+.0}", delta)), if delta > 0.0 { ICE } else { DIM })
    }
}

/// The line under the song's name: its length (when given), the key and
/// what is going on, in `room`. When that does not fit, the length goes
/// first (the progress line shows it too), then practice only says that it
/// is practice, or the key goes; nothing is cut.
pub(crate) fn meta_text(painter: &Painter, song: &Song, length: Option<String>, key: String, status: String, room: f32, font: FontId) -> String {
    let mut options = Vec::new();
    if let Some(length) = length {
        options.push(format!("{length} · {key} · {status}"));
    }
    options.push(format!("{key} · {status}"));
    if song.practising() {
        options.push(format!("{key} · {}", tr("练唱中")));
    } else {
        // The key stands beside its own keys as well.
        options.push(status);
    }
    let last = options.len() - 1;
    options.into_iter().enumerate().find(|(i, text)| *i == last || widgets::text_width(painter, text, font.clone()) <= room).map(|(_, text)| text).unwrap_or_default()
}

/// Shared by the record target and its reserved space in the score row.
pub(crate) fn record_size(play: f32) -> f32 { play * 0.62 * 1.26 }

/// Left edge of the transport's first key (the record key, with the ring
/// it shows under the pointer) when the transport is centred on
/// `centre_x` with a play key of size `play`.
pub(crate) fn transport_left(centre_x: f32, play: f32) -> f32 {
    centre_x - play * 1.75 * 2.5 - record_size(play) * 0.88
}

/// A score's change, beside the score: wrapped to `room` (two lines in the
/// long languages) and centred on `at.y`, so that it runs neither into the
/// transport nor out of its card.
pub(crate) fn side_note(painter: &Painter, at: Pos2, room: f32, text: &str, size: f32, colour: Color32) {
    let galley = widgets::wrap(painter, text, theme::sans(size), colour, room.max(40.0));
    let top = at.y - galley.size().y / 2.0;
    painter.galley(pos2(at.x, top), galley, colour);
}

/// Whether the river and the lyrics take clicks to choose a loop.
fn can_choose(song: &Song) -> bool {
    !song.is_recording() && song.practice.punch.is_none()
}

/// The judged line under song time `t`: the one it falls in, or the
/// nearest when it is between lines.
fn line_under(song: &Song, t: f64) -> Option<usize> {
    if song.spans.is_empty() {
        return None;
    }
    if let Some(i) = song.spans.iter().position(|(a, b, _)| t >= *a && t < *b) {
        return Some(i);
    }
    let distance = |i: usize| {
        let (a, b, _) = &song.spans[i];
        if t < *a { a - t } else { t - b }
    };
    (0..song.spans.len()).min_by(|x, y| distance(*x).total_cmp(&distance(*y)))
}

/// The record key: icon, colour and what it does, for the state at hand.
pub(crate) fn record_key(song: &Song) -> (&'static Icon, Color32, &'static str, Act) {
    let practice = Act::Practice(Do::Record);
    match song.practice.punch.as_ref().map(|p| &p.stage) {
        Some(Stage::Recording) => return (&icons::STOP, PEACH, tr("停止重录（唱完这一句会自动停）"), practice),
        Some(Stage::Ready) => return (&icons::DOT, PEACH, tr("开始重录：先放几秒预备，唱完这一句自动停"), practice),
        Some(Stage::Review(_)) => return (&icons::DOT, PEACH, tr("再录一次这一句"), practice),
        None => {}
    }
    if song.practising() {
        return (&icons::STOP, ICE, tr("结束练唱"), practice);
    }
    if song.is_recording() {
        return (&icons::STOP, PEACH, tr("结束录音并评分"), Act::Record);
    }
    if song.records_practice() {
        let tip = if song.practice.looped.is_some() { tr("练唱：跟着循环一遍遍唱，每遍打分，不保存录音") } else { tr("练唱：变速时唱的只打分，不保存录音（录音要在 100% 速度下）") };
        return (&icons::DOT, ICE, tip, practice);
    }
    (&icons::DOT, PEACH, tr("开始录音：从当前位置边放伴奏边录你的声音，建议戴耳机"), Act::Record)
}

/// A key on the strip: label, icon, look, what it does, enabled, tip.
type StripKey = (&'static str, Option<&'static Icon>, Pill, Do, bool, String);

/// What the strip above the river says and offers.
struct Strip {
    icon: &'static Icon,
    tint: Color32,
    title: String,
    title_colour: Color32,
    detail: String,
    detail_colour: Color32,
    keys: Vec<StripKey>,
    /// The A/B switch while a line sung again is compared: new heard?
    toggle: Option<bool>,
    /// Tip of the close key; empty: no close key.
    close_tip: &'static str,
}

/// How the strip fits a width: on one row, or words over keys.
struct StripFit {
    /// Width the detail wraps to (infinite on one row).
    words: f32,
    /// Keys on a row of their own under the words.
    keys_below: bool,
    width: f32,
    height: f32,
    /// Height of the words' row.
    first: f32,
    key_h: f32,
}

const STRIP_PAD: f32 = 14.0;
const STRIP_GAP: f32 = 10.0;
const STRIP_ICON: f32 = 24.0;

fn strip_fonts(row_h: f32) -> (FontId, FontId) {
    let size = (row_h * 0.32).clamp(12.5, 14.5);
    (theme::sans(size), theme::bold(size))
}

/// The strip for the state at hand, if there is anything to say.
fn strip(song: &Song) -> Option<Strip> {
    let p = &song.practice;
    let whole = |v: Option<f32>| v.map_or("—".to_string(), |v| format!("{v:.0}"));
    if let Some(punch) = &p.punch {
        let lines = lines_label(song);
        let (icon, tint) = (&icons::DOT, PEACH);
        return Some(match &punch.stage {
            Stage::Ready => Strip {
                icon,
                tint,
                title: tf!("重录{lines}", lines = lines),
                title_colour: TEXT,
                detail: punch.note.clone().unwrap_or_else(|| tf!("提前 {n} 秒开始放；这一句里原来的声音会静音，唱完自动停", n = format!("{PREROLL_SECS:.0}"))),
                detail_colour: if punch.note.is_some() { WARN } else { DIM },
                keys: vec![(tr("开始重录"), Some(&icons::DOT), Pill::Peach, Do::Record, true, String::new())],
                toggle: None,
                close_tip: tr("不重录了，回到循环（Esc）"),
            },
            Stage::Recording => {
                let now = song.deck.position_secs();
                let detail = if now < punch.from {
                    tf!("还有 {n} 秒开唱", n = format!("{:.0}", (punch.from - now).ceil()))
                } else if now < punch.to {
                    tr("唱吧").to_string()
                } else {
                    tr("收尾，马上停").to_string()
                };
                Strip {
                    icon,
                    tint,
                    title: tf!("正在重录{lines}", lines = lines),
                    title_colour: PEACH,
                    detail,
                    detail_colour: TEXT,
                    keys: vec![(tr("停止"), Some(&icons::STOP), Pill::Frost, Do::Record, true, String::new())],
                    toggle: None,
                    close_tip: tr("取消这次重录（Esc），原来的录音不变"),
                }
            }
            Stage::Review(review) => Strip {
                icon,
                tint,
                title: lines,
                title_colour: TEXT,
                detail: tf!("原来 {before} → 新录 {after}", before = whole(review.line_before), after = whole(review.line_after)),
                detail_colour: if review.line_after.unwrap_or(0.0) >= review.line_before.unwrap_or(0.0) { PEACH } else { DIM },
                keys: vec![
                    (tr("保留新录的"), None, Pill::Solid, Do::Keep, true, tr("用新录的这一句替换原来的，重新评分").into()),
                    (tr("再录"), Some(&icons::DOT), Pill::Frost, Do::Record, true, tr("再录一次这一句").into()),
                    (tr("撤销"), Some(&icons::UNDO), Pill::Ghost, Do::Undo, true, tr("不要新录的，录音保持原样").into()),
                ],
                toggle: Some(review.hearing_new),
                close_tip: tr("不要新录的，回到循环（Esc）"),
            },
        });
    }
    if let Some(looped) = &p.looped {
        let passes = &looped.passes;
        let (title, title_colour) = if song.practising() {
            (tf!("练唱{lines} · 第 {n} 遍", lines = lines_label(song), n = passes.len() + 1), ICE)
        } else {
            (tf!("循环{lines}", lines = lines_label(song)), TEXT)
        };
        let detail = if passes.is_empty() {
            if song.practising() { tr("唱完一遍就打分") } else { tr("按录音键跟着练：每遍打分，不保存录音") }.to_string()
        } else {
            let recent: Vec<String> = passes.iter().rev().take(4).rev().map(|s| whole(*s)).collect();
            tf!("最近几遍 {scores}", scores = recent.join(" · "))
        };
        let mut keys = Vec::new();
        if !song.practising() {
            let blocked = song.punch_blocked();
            let several = looped.lines.is_some_and(|(a, b)| a != b);
            let tip = blocked.clone().unwrap_or_else(|| tr("只重录循环的这几句，换进现有录音").into());
            keys.push((if several { tr("重录这几句") } else { tr("重录这一句") }, Some(&icons::DOT), Pill::Frost, Do::Punch, blocked.is_none(), tip));
        }
        return Some(Strip {
            icon: &LOOP,
            tint: PEACH,
            title,
            title_colour,
            detail,
            detail_colour: DIM,
            keys,
            toggle: None,
            close_tip: if song.practising() { tr("结束练唱（Esc）") } else { tr("结束循环（Esc 或 L）") },
        });
    }
    if p.tempo != 100 || p.tempo_wanted != 100 {
        let busy = song.key_busy() && p.tempo_wanted != p.tempo;
        return Some(Strip {
            icon: &TEMPO,
            tint: PEACH,
            title: tempo_label(if busy { p.tempo_wanted } else { p.tempo }),
            title_colour: if busy { ICE } else { PEACH },
            detail: if busy { tr("正在变速，音高不变") } else { tr("音高不变；这时唱的只打分，不保存录音") }.to_string(),
            detail_colour: DIM,
            keys: vec![(tr("恢复 100%"), None, Pill::Frost, Do::TempoBack, !song.is_recording() && !busy, String::new())],
            toggle: None,
            close_tip: "",
        });
    }
    None
}

fn toggle_labels() -> [&'static str; 2] {
    [tr("原来的"), tr("新录的")]
}

/// Space between the A/B switch and the keys after it: what is only
/// listened to stays apart from what changes the take.
const TOGGLE_GAP: f32 = 18.0;
/// Inset of the A/B switch's halves in its frame.
const TOGGLE_INSET: f32 = 3.0;

/// Width of one half of the A/B switch, and its font, for keys `key_h` high.
fn toggle_half(painter: &Painter, label: &str, key_h: f32) -> (f32, FontId) {
    let font = theme::sans((key_h * 0.40).clamp(12.0, 15.0));
    (widgets::text_width(painter, label, font.clone()) + (key_h - 2.0 * TOGGLE_INSET) * 0.9, font)
}

/// Width of the whole A/B switch.
fn toggle_width(painter: &Painter, key_h: f32) -> f32 {
    toggle_labels().iter().map(|l| toggle_half(painter, l, key_h).0).sum::<f32>() + 2.0 * TOGGLE_INSET
}

/// Which version of the line is heard: one framed switch of two halves
/// (not keys), the half heard lit in the colour the river marks it with,
/// ending at `right`. Returns whether the other half was chosen.
fn toggle(ui: &Ui, id: &str, right: f32, y: f32, key_h: f32, hearing_new: bool) -> bool {
    let painter = ui.painter();
    let frame = Rect::from_min_max(pos2(right - toggle_width(painter, key_h), y - key_h / 2.0), pos2(right, y + key_h / 2.0));
    painter.rect_filled(frame, key_h / 2.0, white(12));
    painter.rect_stroke(frame, key_h / 2.0, Stroke::new(1.0_f32, white(36)), StrokeKind::Inside);
    let mut x = frame.left() + TOGGLE_INSET;
    let mut chosen = false;
    for (i, label) in toggle_labels().iter().enumerate() {
        let new = i == 1;
        let (width, font) = toggle_half(painter, label, key_h);
        let half = Rect::from_min_size(pos2(x, frame.top() + TOGGLE_INSET), vec2(width, key_h - 2.0 * TOGGLE_INSET));
        let on = hearing_new == new;
        let response = widgets::click(ui, half, (id, "practice-ab", i), !on);
        let lit = ui.ctx().animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.12);
        let tint = if new { PEACH } else { ICE };
        if on {
            painter.rect_filled(half, half.height() / 2.0, alpha(tint, 0.32));
            painter.rect_stroke(half, half.height() / 2.0, Stroke::new(1.0_f32, alpha(tint, 0.7)), StrokeKind::Inside);
        } else if lit > 0.0 {
            painter.rect_filled(half, half.height() / 2.0, white((18.0 * lit) as u8));
        }
        painter.text(half.center(), Align2::CENTER_CENTER, *label, font, if on { TEXT } else { alpha(TEXT, 0.62 + 0.3 * lit) });
        let tip = if new { tr("听新录的这一句") } else { tr("听原来的这一句") };
        chosen |= response.on_hover_text(tip).clicked();
        x += width;
    }
    chosen
}

/// Fit `strip` into `width`, rows `row_h` high.
fn fit_strip(painter: &Painter, strip: &Strip, width: f32, row_h: f32) -> StripFit {
    let (font, bold) = strip_fonts(row_h);
    let key_h = (row_h - 12.0).clamp(26.0, 32.0);
    let toggle_w = strip.toggle.map_or(0.0, |_| toggle_width(painter, key_h) + TOGGLE_GAP);
    let close_w = if strip.close_tip.is_empty() { 0.0 } else { key_h + 6.0 };
    let keys_w: f32 = strip.keys.iter().map(|k| widgets::pill_width(painter, k.0, k.1.is_some(), key_h) + 6.0).sum::<f32>() + toggle_w + close_w;
    let title_w = widgets::text_width(painter, &strip.title, bold.clone());
    let detail_w = widgets::text_width(painter, &strip.detail, font.clone());
    let full = STRIP_PAD * 2.0 + STRIP_ICON + title_w + STRIP_GAP + detail_w + STRIP_GAP + keys_w;
    if full <= width {
        return StripFit { words: f32::INFINITY, keys_below: false, width: full, height: row_h, first: row_h, key_h };
    }
    // The keys still beside the words when the detail fits in two lines
    // between them.
    let words_h = |room: f32| widgets::wrap(painter, &strip.detail, font.clone(), DIM, room).size().y;
    let between = width - STRIP_PAD * 2.0 - STRIP_ICON - title_w - STRIP_GAP * 2.0 - keys_w;
    if between >= 160.0 {
        let height = words_h(between);
        if height <= bold.size * 2.0 * 1.45 {
            let first = row_h.max(height + 14.0);
            return StripFit { words: between, keys_below: false, width, height: first, first, key_h };
        }
    }
    // Words over keys; the detail wraps beside the title.
    let room = (width - STRIP_PAD * 2.0 - STRIP_ICON - title_w - STRIP_GAP).max(60.0);
    let first = row_h.max(words_h(room) + 14.0);
    StripFit { words: room, keys_below: true, width, height: first + key_h + 10.0, first, key_h }
}

/// Room the strip needs above the river (0 when there is none).
pub(crate) fn strip_room(painter: &Painter, song: &Song, width: f32, row_h: f32) -> f32 {
    strip(song).map_or(0.0, |s| fit_strip(painter, &s, width, row_h).height + 6.0)
}

impl App {
    /// Carry out a practice request.
    pub(crate) fn practise(&mut self, what: Do) {
        let Some(song) = self.song.as_mut() else { return };
        let settings = &self.settings;
        let mut error: Option<String> = None;
        let mut info: Option<String> = None;
        match what {
            Do::Lines(a, b) => song.loop_lines(a, b),
            Do::Range(a, b) => song.loop_range(a, b),
            Do::Toggle if song.is_recording() || song.practice.punch.is_some() => {}
            Do::Toggle if song.practice.looped.is_some() => song.loop_off(),
            Do::Toggle => song.loop_here(),
            Do::Record => {
                if song.practising() {
                    song.finish_practice();
                } else if song.punch_recording() {
                    song.finish_punch(settings);
                } else if song.practice.punch.is_some() {
                    if let Err(e) = song.punch_record(settings) {
                        error = Some(tf!("无法开始录音：{e}", e = e));
                    }
                } else if song.records_practice() {
                    if let Err(e) = song.start_practice(settings) {
                        error = Some(tf!("无法开始练唱：{e}", e = e));
                    }
                }
            }
            Do::Punch => {
                if let Err(e) = song.begin_punch(settings) {
                    error = Some(e.to_string());
                }
            }
            Do::Hear(new) => song.hear_punch(new),
            Do::Keep => match song.keep_punch(settings) {
                Ok(note) if !note.is_empty() => info = Some(note),
                Ok(_) => {}
                Err(e) => error = Some(tf!("保存录音失败：{e}", e = e)),
            },
            Do::Undo => match song.undo_punch(settings) {
                Ok(()) => info = Some(tr("原来的录音没有改动。").into()),
                Err(e) => error = Some(e.to_string()),
            },
            Do::Escape => {
                if song.punch_recording() {
                    song.cancel_punch_recording();
                } else if song.practice.punch.is_some() {
                    if let Err(e) = song.undo_punch(settings) {
                        error = Some(e.to_string());
                    }
                } else if song.practising() {
                    song.finish_practice();
                } else if song.practice.looped.is_some() {
                    song.loop_off();
                } else {
                    self.stage = false;
                }
            }
            Do::Tempo(step) => {
                let wanted = song.practice.tempo_wanted as i32 + step * TEMPO_STEP as i32;
                song.set_tempo(wanted.clamp(MIN_TEMPO as i32, MAX_TEMPO as i32) as u32);
            }
            Do::TempoBack => song.set_tempo(100),
        }
        if let Some(note) = song.practice.note.take() {
            info = Some(note);
        }
        if let Some(e) = error {
            self.error(e);
        } else if let Some(text) = info {
            self.info(text);
        }
    }

    /// Whether Esc belongs to practice (before it closes the stage): only
    /// where the practice state is on screen.
    pub(crate) fn practice_has_escape(&self) -> bool {
        self.practice_takes_l() && self.song.as_ref().is_some_and(|s| s.practice.looped.is_some() || s.practice.punch.is_some() || s.practising())
    }

    /// L belongs to practice on the karaoke page and the stage, unless a
    /// dialog (which takes its own keys) is open.
    pub(crate) fn practice_takes_l(&self) -> bool {
        self.song.is_some() && (self.stage || self.tab == Tab::Sing) && self.ask.is_none()
    }

    /// The loop key at the end of the transport.
    pub(crate) fn loop_key(&self, ui: &Ui, id: &str, centre: Pos2, size: f32, song: &Song, acts: &mut Vec<Act>) {
        let on = song.practice.looped.is_some();
        if on {
            ui.painter().circle_filled(centre, size * 0.88, alpha(PEACH, 0.16));
        }
        let tip = if on { tr("结束循环（L）") } else { tr("循环这一句（L）：也可以在音高河或歌词上点一句，拖动可选几句") };
        let enabled = can_choose(song);
        if widgets::glyph(ui, (id, "loop"), centre, size, &LOOP, false, enabled, if on { PEACH } else { Color32::WHITE }, tip).clicked() {
            acts.push(Act::Practice(Do::Toggle));
        }
    }

    /// Tempo down, the tempo, tempo up; laid out like the key control,
    /// with the same `half` width so the two line up.
    pub(crate) fn tempo_control(&self, ui: &Ui, id: &str, centre: Pos2, half: f32, song: &Song, acts: &mut Vec<Act>) {
        let p = &song.practice;
        let enabled = !song.is_recording() && p.punch.is_none();
        let busy = song.key_busy() && p.tempo_wanted != p.tempo;
        let label = if busy { format!("{} …", tempo_label(p.tempo_wanted)) } else { tempo_label(p.tempo) };
        let colour = if busy { ICE } else if p.tempo != 100 { PEACH } else { TEXT };
        let shown = ui.painter().text(centre, Align2::CENTER_CENTER, label, theme::sans(13.5), colour);
        ui.interact(shown, ui.id().with((id, "tempo-label")), Sense::hover())
            .on_hover_text(tr("练唱速度：音高不变。不是 100% 时，录音键只练唱打分，不保存录音。"));
        if widgets::glyph(ui, (id, "tempo-down"), centre - vec2(half, 0.0), 17.0, &icons::MINUS, false, enabled && p.tempo_wanted > MIN_TEMPO, Color32::WHITE, tr("慢一点（每次 5%，音高不变）")).clicked() {
            acts.push(Act::Practice(Do::Tempo(-1)));
        }
        if widgets::glyph(ui, (id, "tempo-up"), centre + vec2(half, 0.0), 17.0, &icons::PLUS, false, enabled && p.tempo_wanted < MAX_TEMPO, Color32::WHITE, tr("快一点（每次 5%，音高不变）")).clicked() {
            acts.push(Act::Practice(Do::Tempo(1)));
        }
    }

    /// Over the river, after it is drawn: the loop or the line being sung
    /// again, and choosing a loop with the pointer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn practice_river(&self, ui: &Ui, rect: Rect, song: &Song, now: f64, before: f64, after: f64, id: &str, acts: &mut Vec<Act>) {
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.painter().clip_rect()));
        let span = before + after;
        let x_of = |t: f64| rect.left() + ((t - (now - before)) / span) as f32 * rect.width();
        let t_of = |x: f32| now - before + ((x - rect.left()) / rect.width()) as f64 * span;
        let duration = song.deck.duration_secs();
        let band = |a: f64, b: f64| Rect::from_min_max(pos2(x_of(a).max(rect.left()), rect.top()), pos2(x_of(b).min(rect.right()), rect.bottom()));
        let brackets = |a: f64, b: f64, colour: Color32| {
            for (t, inward) in [(a, 1.0f32), (b, -1.0)] {
                let x = x_of(t);
                if x < rect.left() - 1.0 || x > rect.right() + 1.0 {
                    continue;
                }
                let stroke = Stroke::new(1.6_f32, colour);
                painter.line_segment([pos2(x, rect.top() + 6.0), pos2(x, rect.bottom() - 6.0)], stroke);
                for y in [rect.top() + 6.0, rect.bottom() - 6.0] {
                    painter.line_segment([pos2(x, y), pos2(x + 7.0 * inward, y)], stroke);
                }
            }
        };

        // The loop: outside it dimmed, the lines lightly tinted, brackets
        // at their ends.
        let p = &song.practice;
        if let Some(looped) = &p.looped {
            let (a, b) = looped.span(duration);
            let shade = Color32::from_black_alpha(80);
            let left = Rect::from_min_max(rect.min, pos2(x_of(a).clamp(rect.left(), rect.right()), rect.bottom()));
            let right = Rect::from_min_max(pos2(x_of(b).clamp(rect.left(), rect.right()), rect.top()), rect.max);
            for part in [left, right] {
                if part.width() > 0.5 {
                    painter.rect_filled(part, 0.0, shade);
                }
            }
            let (from, to) = (looped.from, looped.to);
            match p.punch.as_ref().map(|punch| &punch.stage) {
                None => {
                    painter.rect_filled(band(from, to), 0.0, alpha(PEACH, 0.05));
                    brackets(from, to, alpha(PEACH, 0.8));
                }
                Some(Stage::Ready) => brackets(from, to, alpha(PEACH, 0.8)),
                Some(Stage::Recording) => {
                    painter.rect_filled(band(from, to), 0.0, alpha(PEACH, 0.10));
                    brackets(from, to, PEACH);
                }
                Some(Stage::Review(review)) => {
                    let colour = if review.hearing_new { PEACH } else { ICE };
                    painter.rect_filled(band(review.cut.0, review.cut.1), 0.0, alpha(colour, 0.08));
                    brackets(review.cut.0, review.cut.1, alpha(colour, 0.85));
                }
            }
        }

        // Choosing: hover shows the line a click would loop; a drag
        // selects a few.
        if !can_choose(song) {
            return;
        }
        let response = ui.interact(rect, ui.id().with((id, "river-choose")), Sense::click_and_drag());
        let drag_id = ui.id().with((id, "river-drag"));
        if response.drag_started() {
            if let Some(at) = response.interact_pointer_pos() {
                ui.ctx().data_mut(|d| d.insert_temp(drag_id, t_of(at.x)));
            }
        }
        let anchor: Option<f64> = ui.ctx().data(|d| d.get_temp(drag_id));
        let pointer = response.hover_pos().or_else(|| response.interact_pointer_pos());
        let shift = ui.input(|i| i.modifiers.shift);
        if let Some(at) = pointer {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            let t = t_of(at.x);
            let lines = |a: usize, b: usize| song.spans.get(a).zip(song.spans.get(b)).map(|(a, b)| (a.0, b.1));
            let chosen = match (anchor.filter(|_| response.dragged()), song.spans.is_empty()) {
                (Some(t0), false) => line_under(song, t0.min(t)).zip(line_under(song, t0.max(t))).and_then(|(a, b)| lines(a, b)),
                (Some(t0), true) => Some((t0.min(t), t0.max(t))),
                (None, false) => line_under(song, t).and_then(|i| match (shift, p.looped.as_ref().and_then(|l| l.lines)) {
                    (true, Some((a, b))) => lines(a.min(i), b.max(i)),
                    _ => lines(i, i),
                }),
                (None, true) => Some((t - 1.0, t - 1.0 + crate::song::BARE_LOOP_SECS)),
            };
            if let Some((a, b)) = chosen {
                painter.rect_filled(band(a, b), 0.0, white(14));
            }
        }
        if response.drag_stopped() {
            if let (Some(t0), Some(at)) = (anchor, response.interact_pointer_pos()) {
                let t1 = t_of(at.x);
                let (a, b) = (t0.min(t1), t0.max(t1));
                acts.push(Act::Practice(match (line_under(song, a), line_under(song, b)) {
                    (Some(first), Some(last)) => Do::Lines(first, last),
                    _ => Do::Range(a, b.max(a + 1.0)),
                }));
            }
            ui.ctx().data_mut(|d| d.remove::<f64>(drag_id));
        } else if response.clicked() {
            if let Some(at) = response.interact_pointer_pos() {
                let t = t_of(at.x);
                acts.push(Act::Practice(match line_under(song, t) {
                    Some(i) => match (shift, p.looped.as_ref().and_then(|l| l.lines)) {
                        (true, Some((a, b))) => Do::Lines(a.min(i), b.max(i)),
                        _ => Do::Lines(i, i),
                    },
                    None => Do::Range((t - 1.0).max(0.0), (t - 1.0).max(0.0) + crate::song::BARE_LOOP_SECS),
                }));
            }
        }
        response.on_hover_text(tr("点一句循环练唱；按住 Shift 点可以连上几句，拖动可以选一段"));
    }

    /// A lyric line on screen (judged line `line`, drawn `size` high and
    /// at most `max_width` wide around `centre`) loops when clicked; with
    /// Shift it joins the loop.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lyric_choose(&self, ui: &Ui, centre: Pos2, max_width: f32, size: f32, line: Option<usize>, song: &Song, id: (&str, i32), acts: &mut Vec<Act>) {
        let Some(line) = line.filter(|l| *l < song.spans.len()) else { return };
        if !can_choose(song) || song.spans[line].2.is_empty() {
            return;
        }
        let width = (widgets::text_width(ui.painter(), &song.spans[line].2, theme::lyric(size)) + size).min(max_width);
        let rect = Rect::from_center_size(centre, vec2(width, size * 1.5));
        let response = widgets::click(ui, rect, ("lyric-choose", id.0, id.1), true);
        if response.hovered() {
            ui.painter().rect_filled(rect, size * 0.4, white(12));
        }
        if response.on_hover_text(tr("点这一句循环练唱（Shift：连上几句）")).clicked() {
            let shift = ui.input(|i| i.modifiers.shift);
            acts.push(Act::Practice(match (shift, song.practice.looped.as_ref().and_then(|l| l.lines)) {
                (true, Some((a, b))) => Do::Lines(a.min(line), b.max(line)),
                _ => Do::Lines(line, line),
            }));
        }
    }

    /// The loop on the song's progress line, drawn before the line so that
    /// the part played stays in sight through it: a band a little wider
    /// than the line (fainter over the lead-in and the tail), and ticks
    /// where the looped lines begin and end.
    pub(crate) fn scrub_marks(&self, painter: &Painter, line: Rect, song: &Song) {
        let duration = song.deck.duration_secs().max(0.1);
        let Some(looped) = &song.practice.looped else { return };
        let x = |t: f64| line.left() + (t / duration).clamp(0.0, 1.0) as f32 * line.width();
        let (a, b) = looped.span(duration);
        let y = line.center().y;
        let band = |from: f64, to: f64, colour: Color32| painter.rect_filled(Rect::from_min_max(pos2(x(from), y - 5.0), pos2(x(to).max(x(from) + 2.0), y + 5.0)), 5.0, colour);
        band(a, b, alpha(PEACH, 0.2));
        band(looped.from, looped.to, alpha(PEACH, 0.45));
        for t in [looped.from, looped.to] {
            painter.line_segment([pos2(x(t), y - 8.5), pos2(x(t), y + 8.5)], Stroke::new(1.5_f32, alpha(PEACH, 0.9)));
        }
    }

    /// The strip above the river: what is going on and what can be done
    /// next, in `rect` (its top and width; rows `row_h` high). When it does
    /// not fit on one row the keys go on a second one and the words wrap:
    /// nothing is cut.
    pub(crate) fn practice_strip(&self, ui: &Ui, rect: Rect, row_h: f32, song: &Song, id: &str, acts: &mut Vec<Act>) {
        let Some(strip) = strip(song) else { return };
        let painter = ui.painter().clone();
        let fit = fit_strip(&painter, &strip, rect.width(), row_h);
        let (font, bold) = strip_fonts(row_h);
        let key_h = fit.key_h;
        let card = Rect::from_min_size(pos2(rect.center().x - fit.width / 2.0, rect.top()), vec2(fit.width, fit.height));
        painter.rect_filled(card, 16.0, Color32::from_rgba_unmultiplied(10, 18, 40, 205));
        painter.rect_stroke(card, 16.0, Stroke::new(1.0_f32, alpha(strip.tint, 0.45)), StrokeKind::Inside);

        // Words.
        let y = card.top() + fit.first / 2.0;
        let x = card.left() + STRIP_PAD;
        if std::ptr::eq(strip.icon, &icons::DOT) {
            let pulse = if song.is_recording() { 0.45 + 0.55 * (ui.input(|i| i.time) * 3.0).sin().abs() as f32 } else { 1.0 };
            strip.icon.fill(&painter, pos2(x + 8.0, y), 15.0, alpha(strip.tint, pulse));
        } else {
            strip.icon.stroke(&painter, pos2(x + 8.0, y), 17.0, strip.tint, 1.7);
        }
        let title = painter.text(pos2(x + STRIP_ICON, y), Align2::LEFT_CENTER, &strip.title, bold, strip.title_colour);
        let detail = widgets::wrap(&painter, &strip.detail, font, strip.detail_colour, fit.words.max(60.0));
        let detail_h = detail.size().y;
        painter.galley(pos2(title.right() + STRIP_GAP, y - detail_h / 2.0), detail, strip.detail_colour);

        // Keys, from the right: close, the keys, the A/B switch.
        let keys_y = if fit.keys_below { card.bottom() - 5.0 - key_h / 2.0 } else { y };
        let mut right = card.right() - 8.0;
        if !strip.close_tip.is_empty() {
            if widgets::round(ui, (id, "practice-close"), pos2(right - key_h / 2.0, keys_y), key_h - 2.0, &icons::CLOSE, true, strip.close_tip).clicked() {
                acts.push(Act::Practice(Do::Escape));
            }
            right -= key_h + 6.0;
        }
        for (label, key_icon, style, what, enabled, tip) in strip.keys.iter().rev() {
            right -= widgets::pill_width(&painter, label, key_icon.is_some(), key_h);
            let (response, _) = widgets::pill(ui, (id, "practice-key", *label), pos2(right, keys_y), key_h, *key_icon, label, *style, *enabled);
            let response = if tip.is_empty() { response } else { response.on_hover_text(tip.as_str()) };
            if response.clicked() {
                acts.push(Act::Practice(*what));
            }
            right -= 6.0;
        }
        if let Some(hearing_new) = strip.toggle {
            if toggle(ui, id, right + 6.0 - TOGGLE_GAP, keys_y, key_h, hearing_new) {
                acts.push(Act::Practice(Do::Hear(!hearing_new)));
            }
        }
    }

    /// Self-check: the practice screens (`--screen practice-loop`, …,
    /// with `-stage` for the full-screen stage).
    pub(crate) fn practice_selfcheck(&mut self, screen: &str) {
        let Some(song) = self.song.as_mut() else { return };
        if song.spans.is_empty() {
            self.notes.push("practice: the song has no lines to practise".into());
            return;
        }
        let settings = self.settings.clone();
        let at = song.deck.position_secs();
        let line = song.line_at(at + 0.05).unwrap_or(0);
        let what = screen.trim_end_matches("-stage");
        match what {
            "practice-loop" | "practice-run" | "practice-punch" | "practice-recording" | "practice-review" => {
                song.loop_lines(line, line);
                song.deck.seek(at);
            }
            "practice-tempo" => song.set_tempo(80),
            "practice-take" => song.show_take_recording(at),
            _ => {}
        }
        match what {
            "practice-run" => {
                // Earlier passes: the take, and the original singer's melody
                // as if sung, both through the real scorer.
                let (from, to) = (song.spans[line].0, song.spans[line].1);
                let take = song.score_points(&song.take_points.clone(), Some((line, line)), from, to);
                let key = song.key as f32;
                let melody: Vec<(f64, f32)> = (0..song.melody.midi.len()).filter(|i| song.melody.midi[*i] > 0.0).map(|i| (song.melody.time(i), song.melody.midi[i] + key)).collect();
                let guide = song.score_points(&melody, Some((line, line)), from, to);
                // A pass is scored as the take is: the take's own line score
                // and the same line scored from its drawn points agree.
                let stored = song.score.as_ref().and_then(|s| s.lines.get(line)).and_then(|l| l.score);
                self.notes.push(format!("practice: line {} of the take scored {:?} in the take, {:?} as a pass; the original singer {:?}", line + 1, stored.map(f32::round), take.map(f32::round), guide.map(f32::round)));
                song.show_practice_run(vec![take, guide]);
            }
            "practice-punch" | "practice-recording" | "practice-review" => {
                if let Err(e) = song.begin_punch(&settings) {
                    self.notes.push(format!("practice: cannot sing the line again: {e}"));
                } else if what == "practice-recording" {
                    song.show_punch_recording(at);
                } else if what == "practice-review" {
                    if let Err(e) = song.show_punch_review(&settings) {
                        self.notes.push(format!("practice: review failed: {e}"));
                    }
                    song.deck.seek(at);
                } else {
                    song.deck.seek(at);
                }
            }
            _ => {}
        }
        if screen.ends_with("-stage") {
            self.stage = true;
        }
    }
}
