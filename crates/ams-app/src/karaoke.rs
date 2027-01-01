//! Lyrics as they are sung: the line lighting up word by word, the
//! pronunciation line under it (pinyin, rōmaji, Korean romanization), and
//! the letter grades of lines and takes.
//!
//! The word timing and the readings are made per song and cached with the
//! project's other analyses (`ams_sing::words`, and here for readings);
//! both are keyed by the lyric text, so editing the lyrics makes them
//! again. Whether the pronunciation line is shown is remembered per song.

use crate::lang::tr;
use crate::theme::{self, alpha, BAD, DIM, FAINT, ICE, PEACH, TEXT, WARN};
use ams_dsp::PitchTrack;
use ams_project::{Asset, ProjectDir};
use ams_sing::reading::{self, Reading, Script};
use ams_sing::words::{self, LineTiming, TimedUnit};
use ams_sing::Grade;
use eframe::egui::{self, pos2, vec2, Align2, Color32, Painter, Pos2, Rect, Stroke, StrokeKind};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Mutex;

/// Where the song remembers its lyric display (`project.json`, top level).
const MEMORY: &str = "lyric_view";
const READING_ANALYZER: &str = "ams-app.reading";
/// 2: Japanese particles read and spaced as particles, no partial lines.
/// 4: Traditional Chinese is looked up in Simplified (it was misread).
const READING_VERSION: u32 = 4;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Memory {
    /// Show the pronunciation line.
    reading: bool,
}

/// What is cached: the reading of every line (`None` where there is none)
/// and the lyric text it belongs to.
#[derive(Default, Serialize, Deserialize)]
struct Cached {
    key: String,
    lines: Vec<Option<Reading>>,
}

/// Languages whose input method turned out not to work, this run: not
/// asked again for every song.
static UNAVAILABLE: Mutex<Vec<Script>> = Mutex::new(Vec::new());

fn known_unavailable(script: Script) -> bool {
    UNAVAILABLE.lock().map_or(false, |u| u.contains(&script))
}

enum Readings {
    Off,
    /// Being looked up for the lyrics with this key.
    Busy(String, Receiver<Option<Vec<Option<Reading>>>>),
    Ready(String, Vec<Option<Reading>>),
    /// No input method for the language on this computer.
    Unavailable(String),
}

/// The state of the pronunciation line, for drawing.
pub enum ReadingNow<'a> {
    Off,
    Busy,
    Ready(&'a [Option<Reading>]),
    Unavailable,
}

/// Word timing and readings of the open song's lyrics.
pub struct LyricView {
    loaded: bool,
    /// Per judged line (the same order as `Song::spans`).
    pub timing: Vec<LineTiming>,
    /// The language the pronunciation line would be in; `None` when the
    /// lyrics need none (or there are none).
    pub script: Option<Script>,
    /// The pronunciation line is wanted.
    pub reading_on: bool,
    readings: Readings,
    key: String,
    texts: Vec<String>,
    /// Self-check: the grade of this line shown as if it had just been sung.
    pub shown_pop: Option<(usize, f32)>,
    /// To wake the window when readings arrive.
    ctx: Option<egui::Context>,
}

impl Default for LyricView {
    fn default() -> Self {
        LyricView { loaded: false, timing: Vec::new(), script: None, reading_on: false, readings: Readings::Off, key: String::new(), texts: Vec::new(), shown_pop: None, ctx: None }
    }
}

/// Fingerprint of the lyric text and the language it is read in.
fn text_key(texts: &[String], script: Option<Script>) -> String {
    let lines: Vec<(f64, f64, String)> = texts.iter().map(|t| (0.0, 0.0, t.clone())).collect();
    format!("{:?}-{}", script, words::lines_key(&lines))
}

impl LyricView {
    /// Make (or fetch from the cache) the timing for the judged lines, after
    /// the song opened or its lyrics changed.
    pub fn refresh(&mut self, dir: &ProjectDir, vocal: &Asset, melody: &PitchTrack, spans: &[(f64, f64, String)], has_lyrics: bool, ctx: &egui::Context) {
        self.ctx = Some(ctx.clone());
        if !self.loaded {
            self.loaded = true;
            let memory: Memory = dir.project.extra.get(MEMORY).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
            self.reading_on = memory.reading;
        }
        if !has_lyrics {
            self.timing.clear();
            self.texts.clear();
            self.script = None;
            self.readings = Readings::Off;
            theme::set_song(None);
            return;
        }
        self.timing = words::word_timing(dir, vocal, melody, spans);
        self.texts = spans.iter().map(|s| s.2.clone()).collect();
        self.script = reading::script_of(self.texts.iter().map(String::as_str));
        theme::set_song(theme::hand_of(&self.texts.join("\n")));
        self.key = text_key(&self.texts, self.script);
        if self.reading_on {
            self.want_readings(dir, vocal);
        }
    }

    /// Start getting the readings if they are not there (or on their way).
    fn want_readings(&mut self, dir: &ProjectDir, vocal: &Asset) {
        let Some(script) = self.script else { return };
        match &self.readings {
            Readings::Busy(key, _) | Readings::Ready(key, _) | Readings::Unavailable(key) if *key == self.key => return,
            _ => {}
        }
        if let Some(cached) = dir.cached_analysis::<Cached>(vocal, READING_ANALYZER, READING_VERSION).filter(|c| c.data.key == self.key && c.data.lines.len() == self.texts.len()) {
            self.readings = Readings::Ready(self.key.clone(), cached.data.lines);
            return;
        }
        if script == Script::Korean {
            let lines: Vec<Option<Reading>> = self.texts.iter().map(|t| Some(reading::korean(t)).filter(|r| !r.text.is_empty())).collect();
            store(dir, vocal, &self.key, &lines);
            self.readings = Readings::Ready(self.key.clone(), lines);
            return;
        }
        if known_unavailable(script) {
            self.readings = Readings::Unavailable(self.key.clone());
            return;
        }
        let (tx, rx) = channel();
        let (texts, ctx) = (self.texts.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(read_lines(script, &texts));
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
        self.readings = Readings::Busy(self.key.clone(), rx);
    }

    /// Pick up readings that have arrived. Returns true when something
    /// changed.
    pub fn poll(&mut self, dir: &ProjectDir, vocal: &Asset) -> bool {
        let Readings::Busy(key, rx) = &self.readings else { return false };
        let arrived = match rx.try_recv() {
            Ok(lines) => lines,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let key = key.clone();
        self.readings = match arrived {
            Some(lines) => {
                store(dir, vocal, &key, &lines);
                Readings::Ready(key, lines)
            }
            None => {
                if let (Some(script), Ok(mut u)) = (self.script, UNAVAILABLE.lock()) {
                    u.push(script);
                }
                Readings::Unavailable(key)
            }
        };
        true
    }

    /// Show or hide the pronunciation line; remembered with the song.
    pub fn set_reading(&mut self, on: bool, dir: &mut ProjectDir, vocal: &Asset) -> ams_core::Result<()> {
        self.reading_on = on;
        if let Ok(value) = serde_json::to_value(Memory { reading: on }) {
            dir.project.extra.insert(MEMORY.into(), value);
        }
        if on {
            self.want_readings(dir, vocal);
        }
        dir.save()
    }

    /// Self-check: show the pronunciation line without remembering it.
    pub fn show_reading_for_check(&mut self, dir: &ProjectDir, vocal: &Asset) {
        self.reading_on = true;
        self.want_readings(dir, vocal);
    }

    pub fn reading_now(&self) -> ReadingNow<'_> {
        if !self.reading_on || self.script.is_none() {
            return ReadingNow::Off;
        }
        match &self.readings {
            Readings::Ready(key, lines) if *key == self.key => ReadingNow::Ready(lines),
            Readings::Unavailable(key) if *key == self.key => ReadingNow::Unavailable,
            Readings::Busy(..) => ReadingNow::Busy,
            _ => ReadingNow::Off,
        }
    }

    /// The readings are still being looked up.
    pub fn busy(&self) -> bool {
        matches!(self.readings, Readings::Busy(..))
    }

    /// For the self-check notes.
    pub fn describe(&self) -> String {
        let melody = self.timing.iter().filter(|t| t.from_melody).count();
        let timed = self.timing.iter().filter(|t| !t.units.is_empty()).count();
        let readings = match &self.readings {
            Readings::Off => "not asked".to_string(),
            Readings::Busy(..) => "being looked up".to_string(),
            Readings::Ready(_, lines) => format!("{} of {} lines read: {:?}", lines.iter().filter(|l| l.is_some()).count(), lines.len(), lines.iter().map(|l| l.as_ref().map_or("—", |r| r.text.as_str())).collect::<Vec<_>>()),
            Readings::Unavailable(_) => "no input method for this language on this computer".to_string(),
        };
        format!("word timing: {timed} lines with words, {melody} timed from the melody; script {:?}; pronunciation line on={}: {readings}", self.script, self.reading_on)
    }
}

fn store(dir: &ProjectDir, vocal: &Asset, key: &str, lines: &[Option<Reading>]) {
    let analysis = ams_core::Analysis {
        analyzer: READING_ANALYZER.to_string(),
        analyzer_version: READING_VERSION,
        provenance: ams_core::Provenance::Estimated,
        confidence: None,
        data: Cached { key: key.to_string(), lines: lines.to_vec() },
    };
    let _ = dir.store_analysis(vocal, &analysis);
}

/// Look the lines up with the input method of `script`. `None` when that
/// input method cannot be used on this computer.
fn read_lines(script: Script, texts: &[String]) -> Option<Vec<Option<Reading>>> {
    let keep = |r: Reading| Some(r).filter(|r| !r.text.is_empty());
    match script {
        Script::Korean => Some(texts.iter().map(|t| keep(reading::korean(t))).collect()),
        Script::Chinese => {
            let queries: Vec<String> = texts.iter().map(|t| reading::chinese_query(t)).collect();
            let asked: Vec<String> = queries.iter().filter(|q| !q.is_empty()).cloned().collect();
            let mut answers = crate::ime::look_up(crate::ime::progid(script)?, &asked).ok()?.into_iter();
            Some(
                texts
                    .iter()
                    .zip(&queries)
                    .map(|(text, query)| {
                        let syllables: Vec<String> = if query.is_empty() { Vec::new() } else { answers.next().flatten()?.split(' ').map(str::to_string).collect() };
                        reading::chinese(text, &syllables).and_then(keep)
                    })
                    .collect(),
            )
        }
        Script::Japanese => {
            let queries: Vec<Vec<String>> = texts.iter().map(|t| reading::japanese_queries(t)).collect();
            let asked: Vec<String> = queries.iter().flatten().cloned().collect();
            // Lyrics in kana alone need no input method.
            let mut answers = if asked.is_empty() { Vec::new() } else { crate::ime::look_up(crate::ime::progid(script)?, &asked).ok()? }.into_iter();
            Some(
                texts
                    .iter()
                    .zip(&queries)
                    .map(|(text, query)| {
                        let mine: Vec<Option<String>> = query.iter().map(|_| answers.next().flatten()).collect();
                        keep(reading::japanese(text, &mine))
                    })
                    .collect(),
            )
        }
    }
}

/// The name of the pronunciation line, its explanation, and what to say
/// when it cannot be shown here.
pub fn reading_texts(script: Script) -> (&'static str, &'static str, &'static str) {
    match script {
        Script::Chinese => (tr("拼音"), tr("在歌词下面显示带声调的拼音。读音由这台电脑的中文输入法给出，多音字按上下文判断。"), tr("这台电脑上没有可用的中文输入法，无法显示拼音")),
        Script::Japanese => (tr("罗马音"), tr("在歌词下面显示罗马音。汉字的读音由这台电脑的日语输入法给出。"), tr("这台电脑上没有可用的日语输入法，无法显示罗马音")),
        Script::Korean => (tr("罗马字"), tr("在歌词下面显示韩文的罗马字，按国语罗马字标记法随发音拼写。"), ""),
    }
}

/// Lay out `text` in the lyric face at `size`, smaller (not below 13) until
/// it fits `max_width`.
fn fitted(painter: &Painter, text: &str, size: f32, max_width: f32, colour: Color32, serif: bool) -> (std::sync::Arc<egui::Galley>, f32) {
    let font = |s: f32| if serif { theme::lyric(s) } else { theme::sans(s) };
    let mut size = size;
    let mut galley = painter.layout_no_wrap(text.to_owned(), font(size), colour);
    while galley.size().x > max_width && size > 13.0 {
        size *= (max_width / galley.size().x).clamp(0.6, 0.97);
        galley = painter.layout_no_wrap(text.to_owned(), font(size), colour);
    }
    (galley, size)
}

/// Draw `text` centred on `centre`, lit up to `lit_x(galley)` points from
/// its left edge. Returns where it was drawn.
fn wiped(painter: &Painter, centre: Pos2, max_width: f32, size: f32, text: &str, serif: bool, base: Color32, lit: Color32, lit_x: impl Fn(&egui::Galley) -> f32) -> Rect {
    let (galley, size) = fitted(painter, text, size, max_width, base, serif);
    let rect = Rect::from_center_size(centre, galley.size());
    let x = lit_x(&galley).clamp(0.0, rect.width());
    painter.galley(rect.min, galley, base);
    if x > 0.0 {
        let (lit_galley, _) = fitted(painter, text, size, f32::INFINITY, lit, serif);
        let clip = Rect::from_min_max(rect.min - vec2(2.0, 8.0), pos2(rect.left() + x, rect.bottom() + 8.0));
        painter.with_clip_rect(clip.intersect(painter.clip_rect())).galley(rect.min, lit_galley, lit);
    }
    rect
}

/// How far into a single-row galley the wipe is at `t` over `units`.
fn wipe_x(galley: &egui::Galley, units: &[TimedUnit], t: f64) -> f32 {
    let Some(row) = galley.rows.first() else { return 0.0 };
    match words::wipe_at(units, t) {
        Some((first, end, fraction)) => {
            let (a, b) = (row.x_offset(first), row.x_offset(end.max(first)));
            a + (b - a) * fraction
        }
        None => 0.0,
    }
}

/// The lyric line being sung, lit character by character as the timing
/// says (or evenly by `fraction` when there is no timing).
pub fn sung_line(painter: &Painter, centre: Pos2, max_width: f32, size: f32, text: &str, timing: Option<&LineTiming>, now: f64, fraction: f32, base: Color32, lit: Color32) {
    match timing.filter(|t| !t.units.is_empty()) {
        Some(timing) => {
            wiped(painter, centre, max_width, size, text, true, base, lit, |g| wipe_x(g, &timing.units, now));
        }
        None => crate::widgets::lyric(painter, centre, max_width, text, size, base, lit, fraction),
    }
}

/// The pronunciation line under a lyric line, lit with the words it
/// reads.
pub fn reading_line(painter: &Painter, centre: Pos2, max_width: f32, size: f32, reading: &Reading, timing: Option<&LineTiming>, now: f64, lit_now: bool, base: Color32, lit: Color32) -> Rect {
    let spans: Vec<TimedUnit> = match timing {
        Some(timing) if lit_now => reading
            .pieces
            .iter()
            .filter_map(|p| {
                let over: Vec<&TimedUnit> = timing.units.iter().filter(|u| u.first < p.source.1 && u.end > p.source.0).collect();
                let start = over.iter().map(|u| u.start).fold(f64::INFINITY, f64::min);
                let stop = over.iter().map(|u| u.stop).fold(f64::NEG_INFINITY, f64::max);
                (!over.is_empty()).then_some(TimedUnit { first: p.text.0, end: p.text.1, start, stop })
            })
            .collect(),
        _ => Vec::new(),
    };
    wiped(painter, centre, max_width, size, &reading.text, false, base, lit, |g| wipe_x(g, &spans, now))
}

/// The colour of a grade.
pub fn grade_colour(grade: Grade) -> Color32 {
    match grade {
        Grade::Sss | Grade::Ss => PEACH,
        Grade::S => ICE,
        Grade::A => TEXT,
        Grade::B => WARN,
        Grade::C => BAD,
    }
}

/// Room a grade badge of `size` needs: a tag, never narrower than it is
/// wide by half again, so a single letter does not read as a symbol.
pub fn badge_size(painter: &Painter, grade: Grade, size: f32) -> egui::Vec2 {
    let text = painter.layout_no_wrap(grade.label().to_string(), theme::bold(size), TEXT).size();
    let height = size * 1.45;
    vec2((text.x + size * 0.9).max(height * 1.5), height)
}

/// A grade as a small rounded badge, placed by `align` at `anchor`.
pub fn grade_badge(painter: &Painter, anchor: Pos2, align: Align2, grade: Grade, size: f32) -> Rect {
    let colour = grade_colour(grade);
    let rect = align.anchor_size(anchor, badge_size(painter, grade, size));
    let radius = rect.height() / 2.0;
    painter.rect_filled(rect, radius, alpha(colour, 0.16));
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, alpha(colour, 0.6)), StrokeKind::Inside);
    painter.text(rect.center() + vec2(0.0, 0.5), Align2::CENTER_CENTER, grade.label(), theme::bold(size), colour);
    rect
}

/// How long a grade stays up after a line was sung, in seconds.
const POP_SECS: f64 = 1.8;

/// The grade of the line just sung, shown briefly over the river where that
/// line ended (`end_x` of the line), drifting away with it, then gone.
/// Shown while recording, once per line; `shown` holds one still for the
/// self-check.
pub fn grade_pop(ui: &egui::Ui, painter: &Painter, river: Rect, top: f32, size: f32, live: Option<(usize, Option<f32>)>, shown: Option<(usize, f32)>, end_x: impl Fn(usize) -> f32) {
    let id = egui::Id::new("grade-pop");
    let now = ui.input(|i| i.time);
    let (line, score, age) = match shown {
        Some((line, score)) => (line, score, 0.5),
        None => {
            let Some((line, Some(score))) = live else {
                ui.ctx().data_mut(|d| d.remove::<((usize, u32), f64)>(id));
                return;
            };
            let since = match ui.ctx().data(|d| d.get_temp::<((usize, u32), f64)>(id)) {
                // The same line sung again round a loop rises again.
                Some((seen, since)) if seen == (line, score.to_bits()) => since,
                _ => {
                    ui.ctx().data_mut(|d| d.insert_temp(id, ((line, score.to_bits()), now)));
                    now
                }
            };
            (line, score, now - since)
        }
    };
    if age > POP_SECS {
        return;
    }
    let appear = (age / 0.18).min(1.0) as f32;
    let opacity = appear * ((POP_SECS - age) / 0.5).min(1.0) as f32;
    let grade = Grade::of(score);
    let colour = grade_colour(grade);
    let size = size * (0.85 + 0.15 * appear);
    let label = painter.layout_no_wrap(grade.label().to_string(), theme::bold(size), alpha(colour, opacity));
    let number = painter.layout_no_wrap(format!("{score:.0}"), theme::sans(size * 0.52), alpha(DIM, opacity));
    let width = label.size().x + 6.0 + number.size().x;
    let backing = vec2(width + size * 0.9, size * 1.45);
    // Over the end of the line, kept inside the river.
    let x = end_x(line).clamp(river.left() + backing.x / 2.0 + 8.0, river.right() - backing.x / 2.0 - 8.0);
    let centre = pos2(x, top + backing.y / 2.0 - (1.0 - appear) * 6.0);
    let painter = painter.with_clip_rect(river.intersect(painter.clip_rect()));
    let back = Rect::from_center_size(centre, backing);
    painter.rect_filled(back, back.height() / 2.0, Color32::from_rgba_unmultiplied(8, 18, 34, (170.0 * opacity) as u8));
    painter.rect_stroke(back, back.height() / 2.0, Stroke::new(1.0_f32, alpha(colour, 0.5 * opacity)), StrokeKind::Inside);
    let (label_size, number_size) = (label.size(), number.size());
    let left = centre.x - width / 2.0;
    painter.galley(pos2(left, centre.y - label_size.y / 2.0), label, colour);
    // The score sits on the letters' baseline.
    painter.galley(pos2(left + label_size.x + 6.0, centre.y + label_size.y * 0.34 - number_size.y), number, DIM);
    if shown.is_none() {
        crate::frame::animate(ui.ctx());
    }
}

/// What the line under the lyrics says instead of a reading, if anything.
pub fn reading_note(view: &LyricView) -> Option<String> {
    let script = view.script?;
    match view.reading_now() {
        ReadingNow::Busy => Some(tr("正在查读音…").to_string()),
        ReadingNow::Unavailable => Some(reading_texts(script).2.to_string()),
        _ => None,
    }
}

/// A quiet line of text centred at `centre`: smaller (down to 11.5) until
/// it fits `max_width`, wrapped onto two lines only if it still does not.
pub fn quiet_line(painter: &Painter, centre: Pos2, max_width: f32, size: f32, text: &str) {
    let mut size = size;
    let mut galley = painter.layout_no_wrap(text.to_owned(), theme::sans(size), FAINT);
    while galley.size().x > max_width && size > 11.5 {
        size = (size - 0.5).max(11.5);
        galley = painter.layout_no_wrap(text.to_owned(), theme::sans(size), FAINT);
    }
    if galley.size().x > max_width {
        galley = crate::widgets::wrap(painter, text, theme::sans(size), FAINT, max_width);
    }
    painter.galley(Rect::from_center_size(centre, galley.size()).min, galley, FAINT);
}

/// The pronunciation line takes a row under the lyrics (with a reading, or
/// a word on why there is none).
pub fn reading_shown(song: &crate::song::Song) -> bool {
    !matches!(song.lyric_view.reading_now(), ReadingNow::Off)
}

/// Room the pronunciation key takes at the end of the lyric row (none for
/// lyrics that need no pronunciation line). The lyrics keep that much
/// clear on both sides, so they stay centred.
pub fn toggle_room(painter: &Painter, song: &crate::song::Song, height: f32) -> f32 {
    match song.lyric_view.script {
        Some(script) => crate::widgets::pill_width(painter, reading_texts(script).0, false, height) + 14.0,
        None => 0.0,
    }
}

/// The key that shows or hides the pronunciation line, ending at `right`.
/// Returns the wanted state when it was pressed.
pub fn reading_toggle(ui: &egui::Ui, id: &str, right: Pos2, height: f32, song: &crate::song::Song) -> Option<bool> {
    let view = &song.lyric_view;
    let script = view.script?;
    let (name, explain, missing) = reading_texts(script);
    let width = crate::widgets::pill_width(ui.painter(), name, false, height);
    let style = if view.reading_on { crate::widgets::Pill::On } else { crate::widgets::Pill::Frost };
    let (response, _) = crate::widgets::pill(ui, (id, "reading"), pos2(right.x - width, right.y), height, None, name, style, true);
    let tip = if matches!(view.reading_now(), ReadingNow::Unavailable) { missing } else { explain };
    response.on_hover_text(tip).clicked().then_some(!view.reading_on)
}

/// The pronunciation row of the line at the playhead (or of the first line
/// before the song reaches it): the reading, lit with the words, or why
/// there is none.
pub fn reading_row(painter: &Painter, centre: Pos2, max_width: f32, size: f32, song: &crate::song::Song, now: f64) {
    let view = &song.lyric_view;
    if let Some(note) = reading_note(view) {
        quiet_line(painter, centre, max_width, (size - 1.0).max(12.5), &note);
        return;
    }
    let ReadingNow::Ready(lines) = view.reading_now() else { return };
    let (index, lit_now) = match song.line_at(now) {
        Some(i) => (i, now <= song.spans[i].1 + 0.3),
        None => (0, false),
    };
    if let Some(Some(reading)) = lines.get(index) {
        let base = if lit_now { alpha(DIM, 0.95) } else { alpha(DIM, 0.55) };
        reading_line(painter, centre, max_width, size, reading, view.timing.get(index), now, lit_now, base, alpha(PEACH, 0.92));
    }
}

/// The grade of a whole take beside its total (`number`, where the total
/// was drawn), kept left of `limit`; above the number's end when the total
/// is too wide to leave room beside it.
pub fn take_grade(painter: &Painter, number: Rect, grade: Grade, limit: f32) -> Rect {
    let size = 14.0;
    if number.right() + 10.0 + badge_size(painter, grade, size).x <= limit {
        grade_badge(painter, pos2(number.right() + 10.0, number.center().y + 3.0), Align2::LEFT_CENTER, grade, size)
    } else {
        grade_badge(painter, pos2(number.right(), number.top() + 6.0), Align2::RIGHT_BOTTOM, grade, 11.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_project::AssetKind;

    /// One second of a quiet tone as a 16-bit mono WAV file.
    fn write_wav(path: &std::path::Path) {
        let rate = 8000u32;
        let samples: Vec<i16> = (0..rate).map(|i| ((i as f32 * 0.1).sin() * 3000.0) as i16).collect();
        let data = samples.len() as u32 * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn the_pronunciation_line_is_remembered_and_cached_with_the_song() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("t.amsproj");
        let mut project = ProjectDir::create(&root, "t", 44100).unwrap();
        let wav = dir.path().join("v.wav");
        write_wav(&wav);
        let vocal = project.import(&wav, AssetKind::Imported).unwrap().asset;
        project.save().unwrap();
        // No melody: the words are spread evenly over the line.
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, midi: vec![0.0; 300], confidence: vec![0.0; 300] };
        let spans = vec![(0.5, 2.5, "사랑해".to_string()), (2.5, 4.0, "...".to_string())];
        let ctx = egui::Context::default();

        let mut view = LyricView::default();
        view.refresh(&project, &vocal, &melody, &spans, true, &ctx);
        assert_eq!(view.script, Some(Script::Korean));
        assert!(!view.reading_on && matches!(view.reading_now(), ReadingNow::Off));
        assert_eq!(view.timing[0].units.len(), 3);
        assert!(!view.timing[0].from_melody);

        view.set_reading(true, &mut project, &vocal).unwrap();
        match view.reading_now() {
            ReadingNow::Ready(lines) => {
                assert_eq!(lines[0].as_ref().map(|r| r.text.as_str()), Some("saranghae"));
                assert_eq!(lines[1], None, "a line with nothing to read");
            }
            _ => panic!("Korean is read without an input method"),
        }

        // Opened again: the switch is remembered, the readings come from the
        // cache.
        let (reopened, _) = ProjectDir::open(&root).unwrap();
        let mut again = LyricView::default();
        again.refresh(&reopened, &vocal, &melody, &spans, true, &ctx);
        assert!(again.reading_on);
        assert!(matches!(again.reading_now(), ReadingNow::Ready(_)));
        assert!(reopened.cached_analysis::<Cached>(&vocal, READING_ANALYZER, READING_VERSION).is_some());

        // Edited lyrics are read again; lyrics in no script that needs it
        // have no pronunciation line, and no lyrics nothing at all.
        again.refresh(&reopened, &vocal, &melody, &[(0.5, 2.5, "좋아".to_string())], true, &ctx);
        match again.reading_now() {
            ReadingNow::Ready(lines) => assert_eq!(lines[0].as_ref().map(|r| r.text.as_str()), Some("joa")),
            _ => panic!("edited lyrics not read"),
        }
        again.refresh(&reopened, &vocal, &melody, &[(0.5, 2.5, "la la la".to_string())], true, &ctx);
        assert_eq!(again.script, None);
        assert!(matches!(again.reading_now(), ReadingNow::Off));
        again.refresh(&reopened, &vocal, &melody, &[], false, &ctx);
        assert!(again.timing.is_empty() && matches!(again.reading_now(), ReadingNow::Off));
    }

    /// Badges and the line list's scores share one scale: the colour
    /// changes exactly where the grade does, by the number shown.
    #[test]
    fn grades_have_their_colours() {
        let cases = [(100.0, PEACH), (90.0, PEACH), (89.4, ICE), (80.0, ICE), (79.5, ICE), (79.4, TEXT), (70.0, TEXT), (69.0, WARN), (55.0, WARN), (54.5, BAD), (0.0, BAD)];
        for (score, colour) in cases {
            assert_eq!(grade_colour(Grade::of(score)), colour, "{score}");
        }
    }
}
