//! The range test and everything that shows the singer's range: the tile
//! on the singing page, the key advice under the key control, the key a
//! song is opened in, and what the library says about each song.
//!
//! The test has a page of its own over the window. It listens through a
//! deck of its own that plays nothing (whatever played is stopped, and the
//! open song's microphone handed over for the time being), so nothing of
//! the song's take or score is touched, and the recording behind the test
//! is thrown away. Self-checks feed it a sung line instead of a microphone.

use super::{key_label, Act, App};
use crate::icons::{self, Icon};
use crate::lang::{self, tr};
use crate::range::{Melody, Range, Source, VoiceRange};
use crate::river::note_name;
use crate::song::{Song, KARAOKE};
use crate::theme::{self, alpha, white, DIM, FAINT, ICE, PEACH, TEXT, WARN};
use crate::widgets::{self, Pill};
use ams_dsp::pitch::{midi_to_hz, PitchFrame, HOP_SECS};
use ams_engine::{Deck, LivePitch};
use ams_sing::range::{self as engine, Fit, KeyAdvice, NoteRange, RangeTest, TestStep, COMFORT_SECS, EDGE_SECS};
use eframe::egui::{self, pos2, vec2, Align2, Color32, Key, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, Ui};

/// A vertical double arrow: how far a voice reaches.
pub(crate) static RANGE: Icon = Icon::new("M12 3v18M8 7l4-4 4 4M8 17l4 4 4-4");

/// The take behind the test starts afresh after this long, so that the
/// recording nobody keeps does not grow while the page is left open.
const FRESH_TAKE_SECS: f64 = 120.0;
/// Seconds without a pitch before the page says it hears nothing.
const QUIET_SECS: f64 = 3.0;
/// Seconds of the pitch display.
const SHOWN_SECS: f64 = 8.0;
/// Width of the range column in a library row.
pub(crate) const RANGE_COLUMN: f32 = 210.0;

/// Height of [`range_bar`].
const RANGE_BAR_HEIGHT: f32 = 26.0;

/// A strip of the notes from C2 to C6 (wider when the range needs it) with
/// the range lit on it and the most comfortable note as a dot; the Cs in
/// between are named underneath.
fn range_bar(painter: &Painter, rect: Rect, low: f32, high: f32, comfort: Option<f32>) {
    let first = 36.0f32.min(((low - 1.0) / 12.0).floor() * 12.0);
    let last = 84.0f32.max(((high + 1.0) / 12.0).ceil() * 12.0);
    let x_of = |m: f32| rect.left() + (m - first) / (last - first) * rect.width();
    let y = rect.top() + 4.0;
    let track = Rect::from_min_max(pos2(rect.left(), y - 3.0), pos2(rect.right(), y + 3.0));
    painter.rect_filled(track, 3.0, white(22));
    painter.rect_filled(Rect::from_min_max(pos2(x_of(low), track.top()), pos2(x_of(high), track.bottom())), 3.0, alpha(ICE, 0.85));
    if let Some(c) = comfort {
        painter.circle_filled(pos2(x_of(c), y), 4.5, PEACH);
    }
    let mut c = first + 12.0;
    while c < last {
        let x = x_of(c);
        painter.line_segment([pos2(x, track.bottom() + 2.0), pos2(x, track.bottom() + 5.0)], Stroke::new(1.0_f32, white(60)));
        painter.text(pos2(x, track.bottom() + 6.0), Align2::CENTER_TOP, note_name(c), theme::sans(10.5), FAINT);
        c += 12.0;
    }
}

/// "C3 – G4".
pub(crate) fn span_text(low: f32, high: f32) -> String {
    format!("{} – {}", note_name(low), note_name(high))
}

pub(crate) fn fit_label(fit: Fit) -> (&'static str, Color32) {
    match fit {
        Fit::Good => (tr("合适"), ICE),
        Fit::High => (tr("偏高"), PEACH),
        Fit::Low => (tr("偏低"), PEACH),
        Fit::Wide => (tr("跨度太大"), WARN),
        Fit::TooHigh => (tr("太高"), WARN),
        Fit::TooLow => (tr("太低"), WARN),
    }
}

fn octave_text(octave: i32) -> Option<&'static str> {
    match octave {
        o if o < 0 => Some(tr("低八度唱")),
        o if o > 0 => Some(tr("高八度唱")),
        _ => None,
    }
}

/// Where the singer's range came from, in a few words.
fn source_text(range: &Range) -> String {
    match &range.source {
        Source::Test(Some(date)) => tf!("{date} 音域测试", date = date),
        Source::Test(None) => tr("音域测试").to_string(),
        Source::Takes(n) => tf!("根据 {n} 段录音估计", n = n),
    }
}

/// The whole story of a song against the singer's range, for hovering.
fn advice_detail(song: &NoteRange, user: &Range, advice: &KeyAdvice) -> String {
    let gap = lang::sentence_gap();
    let (melody, core, you) = (span_text(song.low, song.high), span_text(song.core_low, song.core_high), span_text(user.low, user.high));
    let mut text = tf!("原唱旋律 {song}，大多在 {core}。你的音域 {you}。", song = melody, core = core, you = you);
    let sung = span_text(advice.low, advice.high);
    let what = match (advice.fit, advice.shift) {
        (Fit::Good, _) => tf!("原调就合适，唱到 {sung}。", sung = sung),
        (Fit::Wide, 0) => tf!("旋律比你的音域宽，用原调唱是 {sung}，有的音会超出。", sung = sung),
        (Fit::Wide, _) => tf!("旋律比你的音域宽：「{key}」让大部分旋律落在你的音域里，唱到 {sung}，有的音会超出。", key = key_label(advice.shift), sung = sung),
        (Fit::TooHigh, _) => tf!("即使换成「{key}」，旋律仍高于你的音域，最高为 {sung}。", key = key_label(advice.shift), sung = sung),
        (Fit::TooLow, _) => tf!("即使换成「{key}」，旋律仍低于你的音域，最低为 {sung}。", key = key_label(advice.shift), sung = sung),
        (Fit::High | Fit::Low, _) => tf!("推荐「{key}」，唱到 {sung}。", key = key_label(advice.shift), sung = sung),
    };
    text.push_str(gap);
    text.push_str(&what);
    if let Some(octave) = octave_text(advice.octave) {
        text.push_str(gap);
        text.push_str(&tf!("比原唱{octave}。", octave = octave));
    }
    text
}

/// What happened when a song was opened in the key advised for the singer
/// (only songs that fit after the change are moved, see
/// [`crate::range::key_to_offer`]).
fn offer_text(advice: &KeyAdvice) -> String {
    let key = key_label(advice.shift);
    let mut text = match advice.fit {
        Fit::Low => tf!("这首歌对你的音域偏低，已换成「{key}」，最低唱到 {low}。", key = key, low = note_name(advice.low)),
        _ => tf!("这首歌对你的音域偏高，已换成「{key}」，最高唱到 {high}。", key = key, high = note_name(advice.high)),
    };
    if let Some(octave) = octave_text(advice.octave) {
        text.push_str(lang::sentence_gap());
        text.push_str(&tf!("比原唱{octave}。", octave = octave));
    }
    text
}

/// What the library knows about one song's range.
pub(crate) struct RowRange {
    pub melody: Melody,
    pub advice: Option<KeyAdvice>,
}

impl RowRange {
    /// Sings well after the advised key change: listed under 「适合我」.
    pub(crate) fn suits(&self) -> bool {
        self.advice.map_or(false, |a| a.fit.suits())
    }

    /// Order under 「适合我」: right as it is first, then by the size of the
    /// key change.
    pub(crate) fn order(&self) -> (u8, i32) {
        match self.advice {
            Some(a) if a.fit == Fit::Good => (0, a.octave.abs()),
            Some(a) => (1, a.shift.abs() * 2 + a.octave.abs()),
            None => (2, 0),
        }
    }
}

/// The range column of a library row: the fit and the key, or the song's
/// own range while the singer's is not known. Hovering tells the rest.
pub(crate) fn range_cell(ui: &Ui, painter: &Painter, cell: Rect, key: &str, row: &RowRange, user: Option<&Range>) {
    let y = cell.center().y;
    let range = match row.melody {
        Melody::Known(Some(range)) => range,
        Melody::Known(None) => {
            let shown = painter.text(pos2(cell.left(), y), Align2::LEFT_CENTER, "—", theme::sans(13.0), FAINT);
            ui.interact(shown.expand(6.0), ui.id().with(("range-none", key)), egui::Sense::hover()).on_hover_text(tr("从这首歌提取到的旋律过少，无法判断音域。"));
            return;
        }
        Melody::Waiting => {
            painter.text(pos2(cell.left(), y), Align2::LEFT_CENTER, "···", theme::sans(13.0), FAINT);
            return;
        }
        Melody::Unreadable => return,
    };
    let (Some(advice), Some(user)) = (row.advice, user) else {
        let shown = painter.text(pos2(cell.left(), y), Align2::LEFT_CENTER, span_text(range.low, range.high), theme::sans(12.5), DIM);
        let (melody, core) = (span_text(range.low, range.high), span_text(range.core_low, range.core_high));
        let tip = tf!("原唱旋律 {song}，大多在 {core}。测过音域后，这里会说这首歌适不适合你、该升降几个调。", song = melody, core = core);
        ui.interact(shown.expand(6.0), ui.id().with(("range-song", key)), egui::Sense::hover()).on_hover_text(tip);
        return;
    };
    // First line: the fit, and beside it the key to sing in when that
    // fits; second line: the rest (the octave, the notes as they would be
    // sung), as much as fits. Hovering tells all of it.
    let (label, colour) = fit_label(advice.fit);
    let font = theme::sans(11.5);
    let chip_width = widgets::text_width(painter, label, font.clone()) + 16.0;
    let first = y - 9.0;
    let chip = Rect::from_min_size(pos2(cell.left(), first - 9.5), vec2(chip_width, 19.0));
    painter.rect_filled(chip, 9.5, alpha(colour, 0.16));
    painter.text(chip.center(), Align2::CENTER_CENTER, label, font, colour);
    let mut shown = chip;
    // A song that fits as it is needs no key: 合适 says it.
    let mut parts: Vec<String> = Vec::new();
    if advice.fit != Fit::Good {
        parts.push(key_label(advice.shift));
    }
    if let Some(octave) = octave_text(advice.octave) {
        parts.push(octave.to_string());
    }
    let key_font = theme::sans(12.5);
    if let Some(head) = parts.first().filter(|p| chip.right() + 8.0 + widgets::text_width(painter, p, key_font.clone()) <= cell.right()) {
        shown = shown.union(painter.text(pos2(chip.right() + 8.0, first), Align2::LEFT_CENTER, head, key_font, TEXT));
        parts.remove(0);
    }
    let sung = span_text(advice.low, advice.high);
    let rest = parts.join(" · ");
    let candidates = if rest.is_empty() { vec![(sung, 11.5)] } else { vec![(format!("{rest} · {sung}"), 11.5), (rest.clone(), 11.5), (rest.clone(), 10.5), (parts[0].clone(), 11.5)] };
    let fitting = candidates.iter().find(|(text, size)| widgets::text_width(painter, text, theme::sans(*size)) <= cell.width());
    let (line, size) = match fitting {
        Some((text, size)) => (text.clone(), *size),
        None => (widgets::elide(painter, &rest, theme::sans(10.5), cell.width()), 10.5),
    };
    shown = shown.union(painter.text(pos2(cell.left() + 1.0, y + 12.0), Align2::LEFT_CENTER, line, theme::sans(size), DIM));
    ui.interact(shown.expand(4.0), ui.id().with(("range-cell", key)), egui::Sense::hover()).on_hover_text(advice_detail(&range, user, &advice));
}

/// The test page and its microphone.
pub(crate) struct RangeView {
    /// `None` until the test is started: the page then shows the range in
    /// use and what the test does.
    test: Option<RangeTest>,
    mic: Option<Deck>,
    /// Self-check: the singing was fed in; there is no microphone.
    simulated: bool,
    /// Test seconds at which the take listened to now began.
    base: f64,
    /// Frames of the take before the last fresh start are skipped.
    fresh: bool,
    level: f32,
    /// Test seconds since which nothing has been sung.
    quiet_since: Option<f64>,
    /// The open song's microphone was on: switched back on afterwards.
    song_mic: bool,
    error: Option<String>,
    device: Option<String>,
    heard: Vec<LivePitch>,
    /// Semitones the singer moved the lowest and highest note by on the
    /// result page.
    nudge: [i32; 2],
}

/// What the page asks for once it is drawn.
#[derive(Clone, Copy, PartialEq)]
enum Do {
    Start,
    Next,
    Redo,
    /// Back to the step before.
    Back,
    Save,
    Close,
    /// Move the lowest (0) or highest (1) note by a semitone.
    Nudge(usize, i32),
}

impl RangeView {
    fn new() -> Self {
        RangeView { test: None, mic: None, simulated: false, base: 0.0, fresh: false, level: 0.0, quiet_since: None, song_mic: false, error: None, device: None, heard: Vec::new(), nudge: [0, 0] }
    }

    /// The test's result as the singer adjusted it: lowest, highest and
    /// most comfortable note.
    fn result(&self) -> Option<(f32, f32, f32)> {
        let (low, high, comfort) = self.test.as_ref()?.result()?;
        Some((low + self.nudge[0] as f32, high + self.nudge[1] as f32, comfort))
    }

    /// How far the lowest (`which` 0) or highest (1) note may still move
    /// down and up: never past the most comfortable note, and within the
    /// notes a voice can have (C1 to C7).
    fn can_nudge(&self, which: usize, by: i32) -> bool {
        let Some((low, high, comfort)) = self.result() else { return false };
        match (which, by) {
            (0, -1) => low - 1.0 >= 24.0,
            (0, _) => low + 1.0 <= comfort,
            (_, -1) => high - 1.0 >= comfort,
            _ => high + 1.0 <= 96.0,
        }
    }

    /// Self-checks (`--screen range`, `range-comfort`, `range-down`,
    /// `range-up`, `range-result`): the page at a step, with a sung line fed
    /// in (octave errors and all) instead of a microphone.
    pub(crate) fn for_screen(screen: &str) -> Option<Self> {
        let mut view = RangeView::new();
        let upto = match screen {
            "range" => return Some(view),
            "range-comfort" => 0,
            "range-down" => 1,
            "range-up" => 2,
            "range-result" | "range-result-nudged" => 3,
            _ => return None,
        };
        view.simulated = true;
        view.device = Some(tr("模拟的歌声（自检）").to_string());
        view.level = 0.2;
        let mut test = RangeTest::new();
        let mut t = 0.0;
        let mut sing = |test: &mut RangeTest, secs: f64, shape: &dyn Fn(f64) -> Option<f32>| {
            for i in 0..(secs / HOP_SECS).round() as usize {
                let x = i as f64 * HOP_SECS;
                let n = ((t + x) / HOP_SECS).round() as i64;
                let frame = match shape(x) {
                    // A tracker's slips: an octave off now and then.
                    Some(m) => PitchFrame { f0: midi_to_hz(if n % 11 == 0 { m + 12.0 } else if n % 17 == 0 { m - 12.0 } else { m }), confidence: 0.93, rms: 0.05 },
                    None => PitchFrame { f0: 0.0, confidence: 0.1, rms: 0.0005 },
                };
                test.push(t + x, &frame);
            }
            t += secs;
        };
        let vibrato = |x: f64| 0.25 * (std::f64::consts::TAU * 5.3 * x).sin() as f32;
        sing(&mut test, 0.6, &|_| None);
        sing(&mut test, if upto == 0 { 1.25 } else { 2.2 }, &|x| Some(if x < 0.15 { 51.5 + 3.0 * x as f32 } else { 52.0 + vibrato(x) }));
        if upto >= 1 {
            sing(&mut test, 0.5, &|_| None);
            sing(&mut test, 1.6, &|x| Some(52.0 - 3.5 * x as f32));
            sing(&mut test, 1.1, &|x| Some(46.4 + vibrato(x)));
            if upto == 1 {
                sing(&mut test, 0.4, &|_| None);
                sing(&mut test, 0.9, &|x| Some(51.0 - 4.0 * x as f32));
                sing(&mut test, 0.6, &|x| Some(47.4 + vibrato(x)));
            }
        }
        if upto >= 2 {
            sing(&mut test, 0.4, &|_| None);
            test.next();
            sing(&mut test, 2.4, &|x| Some(52.0 + 5.0 * x as f32));
            sing(&mut test, 1.1, &|x| Some(64.0 + vibrato(x)));
            sing(&mut test, 0.3, &|x| Some(64.0 + 6.0 * x as f32));
            sing(&mut test, if upto == 2 { 0.6 } else { 1.1 }, &|x| Some(65.8 + vibrato(x)));
            if upto == 3 {
                sing(&mut test, 0.4, &|_| None);
                test.next();
            }
        }
        view.test = Some(test);
        if screen == "range-result-nudged" {
            view.nudge = [1, -1];
        }
        Some(view)
    }
}

impl App {
    /// The singer's range: from the range test, or estimated from the
    /// takes until there is one. Self-checks may give one (`--range`).
    pub(crate) fn user_range(&self) -> Option<Range> {
        if let Some((low, high)) = self.launch.range {
            return Some(Range { low, high, comfort: None, source: Source::Test(None) });
        }
        if let Some(v) = &self.settings.voice_range {
            return Some(Range { low: v.low, high: v.high, comfort: Some(v.comfort), source: Source::Test(Some(v.date.clone())) });
        }
        self.sung.estimate().map(|(r, takes)| Range { low: r.low, high: r.high, comfort: None, source: Source::Takes(takes) })
    }

    /// Open the range page. Whatever plays stops while it is open (the
    /// microphone would hear it); a take is never cut short: the page does
    /// not open while recording.
    pub(crate) fn open_range(&mut self) {
        if self.range_view.is_some() {
            return;
        }
        if self.song.as_ref().map_or(false, |s| s.is_recording()) {
            self.error(tr("正在录音，录完再测音域。"));
            return;
        }
        self.quiet_for_range();
        self.range_view = Some(RangeView::new());
    }

    /// Stop everything that plays: the song, its preview, a finished work
    /// or draft, a clip being previewed.
    fn quiet_for_range(&mut self) {
        if let Some(song) = self.song.as_mut() {
            song.deck.pause();
            song.stop_preview();
        }
        self.player = None;
        if let Some(clip) = self.clip.as_mut() {
            clip.stop_preview();
        }
    }

    /// Every frame: take in what the background work found, pool the takes
    /// of the library once, and ask for the songs' ranges not known yet.
    pub(crate) fn range_tick(&mut self, ctx: &egui::Context) {
        if self.ranges.poll(&mut self.sung) {
            self.sung.save(&self.env.library);
        }
        for item in &self.library {
            self.ranges.want(item, ctx);
        }
        self.ranges.scan_takes(&self.library, &self.sung, ctx);
    }

    /// A take was just recorded: pool the notes it held (from the pitch it
    /// was judged on, with any backing that leaked in taken out).
    pub(crate) fn remember_take(&mut self) {
        let Some(take) = self.song.as_ref().and_then(|s| s.take.as_ref()) else { return };
        let notes = engine::sung_notes(&take.pitch);
        self.sung.add(&take.asset.id, self.today, &notes);
        self.sung.save(&self.env.library);
    }

    /// A song was just opened: note its melody range and, the first time it
    /// is opened (no key chosen for it yet), move it to the key advised for
    /// the singer's tested range, saying so in a message that offers the
    /// original back.
    pub(crate) fn offer_key(&mut self, song: &mut Song, ctx: &egui::Context) {
        let range = engine::melody_range(&song.melody);
        self.ranges.set(&song.dir.root, range);
        let remembered = self.launch.key.is_some() || song.dir.project.extra.contains_key(KARAOKE);
        let Some(advice) = crate::range::key_to_offer(self.user_range().as_ref(), range.as_ref(), remembered) else { return };
        song.set_key(advice.shift, ctx);
        let text = offer_text(&advice);
        self.key_offer = Some(text.clone());
        self.info(text);
    }

    /// The message offering the original key back was acted on.
    pub(crate) fn key_back(&mut self, ctx: &egui::Context) {
        self.key_offer = None;
        if let Some(song) = self.song.as_mut() {
            song.set_key(0, ctx);
        }
    }

    /// For each song of the library: its melody range (worked out in the
    /// background) and, with the singer's range known, the advice.
    pub(crate) fn library_ranges(&mut self, ctx: &egui::Context) -> Vec<RowRange> {
        let user = self.user_range();
        let ranges = &mut self.ranges;
        self.library
            .iter()
            .map(|item| {
                let melody = ranges.want(item, ctx);
                let advice = match (&user, melody) {
                    (Some(user), Melody::Known(Some(range))) => Some(user.advise(&range)),
                    _ => None,
                };
                RowRange { melody, advice }
            })
            .collect()
    }

    /// What 「适合我」 says when it lists nothing.
    pub(crate) fn suits_empty(&self) -> &'static str {
        if self.user_range().is_none() {
            tr("完成音域测试后，此处会列出适合你的歌曲。")
        } else if self.ranges.waiting() > 0 {
            tr("正在分析曲库里的歌，稍等片刻。")
        } else {
            tr("曲库里暂时没有适合你音域的歌。")
        }
    }

    /// The strip over the library list: the singer's range and the key to
    /// (re)take the test.
    pub(crate) fn library_strip(&self, ui: &Ui, rect: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter();
        painter.rect_filled(rect, 14.0, white(9));
        let y = rect.center().y;
        let user = self.user_range();
        let tested = matches!(user.as_ref().map(|u| &u.source), Some(Source::Test(_)));
        let label = if tested { tr("重新测试") } else { tr("测音域") };
        let width = widgets::pill_width(painter, label, true, 30.0);
        let (pressed, _) = widgets::pill(ui, "lib-range", pos2(rect.right() - 8.0 - width, y), 30.0, Some(&RANGE), label, Pill::Frost, true);
        if pressed.on_hover_text(tr("唱几个长音，约 1 分钟，测出你唱得舒服的最低音和最高音")).clicked() {
            acts.push(Act::Range);
        }
        let left = rect.left() + 14.0;
        let end = rect.right() - 20.0 - width;
        RANGE.stroke(painter, pos2(left + 8.0, y), 18.0, ICE, 1.5);
        let text_left = left + 26.0;
        match user {
            Some(user) => {
                let head = painter.text(pos2(text_left, y), Align2::LEFT_CENTER, tr("音域分析"), theme::sans(13.0), DIM);
                let value = painter.text(pos2(head.right() + 10.0, y), Align2::LEFT_CENTER, span_text(user.low, user.high), theme::bold(15.0), TEXT);
                let mut note = source_text(&user);
                let waiting = self.ranges.waiting();
                if waiting > 0 {
                    note = format!("{note} · {}", tf!("正在分析 {n} 首歌的旋律", n = waiting));
                }
                let room = end - (value.right() + 14.0);
                if room > 40.0 {
                    let galley = widgets::wrap(painter, &note, theme::sans(12.0), FAINT, room);
                    let height = galley.size().y;
                    if height <= rect.height() - 4.0 {
                        painter.galley(pos2(value.right() + 14.0, y - height / 2.0), galley, FAINT);
                    } else {
                        widgets::fit_paragraph(painter, Rect::from_min_max(pos2(value.right() + 14.0, rect.top() + 2.0), pos2(end, rect.bottom() - 2.0)), &note, 11.5, 10.0, FAINT);
                    }
                }
            }
            None => {
                let text = tr("完成音域测试后可查看匹配曲目和建议移调值。测试约需 1 分钟。");
                let galley = widgets::wrap(painter, text, theme::sans(12.5), DIM, end - text_left);
                let height = galley.size().y;
                if height <= rect.height() - 4.0 {
                    painter.galley(pos2(text_left, y - height / 2.0), galley, DIM);
                } else {
                    widgets::fit_paragraph(painter, Rect::from_min_max(pos2(text_left, rect.top() + 2.0), pos2(end, rect.bottom() - 2.0)), text, 12.0, 10.0, DIM);
                }
            }
        }
    }

    /// The singing page's tile: the range in use and where it came from.
    /// The whole tile opens the range page.
    pub(crate) fn range_tile(&self, ui: &Ui, rect: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        let response = widgets::click(ui, rect, "range-tile", true);
        theme::glass_tint(&painter, rect, 26.0, white(if response.hovered() { 30 } else { 20 }));
        let inner = rect.shrink(22.0);
        // One line, a little smaller if need be, or two lines.
        let name = tr("音域分析");
        let show_icon=widgets::text_width(&painter,name,theme::bold(14.0)) <= inner.width()-26.;
        let room=if show_icon { inner.width()-26. } else { inner.width() };
        let title_bottom = if widgets::text_width(&painter, name, theme::bold(13.0)) <= room {
            let (title, font) = widgets::fit_title(&painter, name, 16.0, 13.0, room);
            painter.text(inner.left_top() + vec2(0.0, (16.0 - font.size) * 0.6), Align2::LEFT_TOP, title, font, TEXT);
            inner.top() + 22.0
        } else {
            let galley = widgets::wrap(&painter, name, theme::bold(13.0), TEXT, room);
            let height = galley.size().y;
            painter.galley(inner.left_top(), galley, TEXT);
            inner.top() + height
        };
        if show_icon { RANGE.stroke(&painter, pos2(inner.right() - 10.0, inner.top() + 11.0), 20.0, alpha(TEXT, 0.6), 1.5); }
        let user = self.user_range();
        let mut y = title_bottom + 14.0;
        match &user {
            Some(user) => {
                // Two lines when the notes do not fit on one.
                let (low, high) = (note_name(user.low), note_name(user.high));
                let one = format!("{low} – {high}");
                if widgets::text_width(&painter, &one, theme::bold(19.0)) <= inner.width() {
                    let (shown, font) = widgets::fit_title(&painter, &one, 24.0, 19.0, inner.width());
                    y = painter.text(pos2(inner.left(), y), Align2::LEFT_TOP, shown, font, TEXT).bottom() + 6.0;
                } else {
                    y = painter.text(pos2(inner.left(), y), Align2::LEFT_TOP, format!("{low} –"), theme::bold(19.0), TEXT).bottom() + 2.0;
                    y = painter.text(pos2(inner.left(), y), Align2::LEFT_TOP, high, theme::bold(19.0), TEXT).bottom() + 6.0;
                }
            }
            None => {
                y = painter.text(pos2(inner.left(), y), Align2::LEFT_TOP, "– –", theme::bold(22.0), FAINT).bottom() + 6.0;
            }
        }
        let what = match &user {
            Some(user) => source_text(user),
            None => tr("尚未测试，预计用时 1 分钟。").to_string(),
        };
        let galley = widgets::wrap(&painter, &what, theme::sans(12.0), DIM, inner.width());
        let height = galley.size().y;
        painter.galley(pos2(inner.left(), y), galley, DIM);
        y += height;
        let mut pressed = false;
        match &user {
            Some(user) => {
                let suit = self
                    .library
                    .iter()
                    .filter(|i| match self.ranges.get(&i.root) {
                        Some(Melody::Known(Some(r))) => user.advise(&r).fit.suits(),
                        _ => false,
                    })
                    .count();
                let mut foot = inner.bottom();
                if suit > 0 {
                    let text = tf!("{n} 首歌适合你", n = suit);
                    let galley = widgets::wrap(&painter, &text, theme::sans(12.0), ICE, inner.width());
                    let top = (inner.bottom() - galley.size().y).max(y + 6.0);
                    if top + galley.size().y <= rect.bottom() - 8.0 {
                        foot = top;
                        painter.galley(pos2(inner.left(), top), galley, ICE);
                    }
                }
                // Where the range lies among the notes, when there is room.
                let bar = Rect::from_min_size(pos2(inner.left() + 2.0, y + 14.0), vec2(inner.width() - 4.0, RANGE_BAR_HEIGHT));
                if bar.bottom() <= foot - 8.0 {
                    range_bar(&painter, bar, user.low, user.high, user.comfort);
                }
            }
            None => {
                // The key with its words where they fit, the icon alone where not.
                let label = tr("测音域");
                let at = inner.bottom() - 19.0;
                if at - 19.0 >= y + 8.0 {
                    pressed = if widgets::pill_width(&painter, label, true, 38.0) <= inner.width() + 8.0 {
                        widgets::pill(ui, "range-tile-test", pos2(inner.left(), at), 38.0, Some(&RANGE), label, Pill::Frost, true).0.clicked()
                    } else {
                        widgets::round(ui, "range-tile-test", pos2(inner.left() + 19.0, at), 38.0, &RANGE, true, label).clicked()
                    };
                }
            }
        }
        let tested = matches!(user.as_ref().map(|u| &u.source), Some(Source::Test(_)));
        let tip = if tested { tr("查看或重新测试你的音域") } else { tr("测试音域，查看适合你的歌曲") };
        if response.on_hover_text(tip).clicked() || pressed {
            acts.push(Act::Range);
        }
    }

    /// Place the range recommendation in the header and reserve its width. Both controls are locked during a punch-in.
    pub(crate) fn key_advice(&self, ui: &Ui, at: Pos2, song: &Song, acts: &mut Vec<Act>) -> f32 {
        let Some(user) = self.user_range() else { return 0.0 };
        let Some(Melody::Known(Some(range))) = self.ranges.get(&song.dir.root) else { return 0.0 };
        let advice = user.advise(&range);
        let painter = ui.painter();
        let under = |width: f32| pos2(at.x - width / 2.0, at.y);
        let detail = advice_detail(&range, &user, &advice);
        if advice.shift == song.key_wanted {
            let (text, colour) = match advice.fit {
                Fit::Wide => (tr("跨度比你的音域大"), WARN),
                Fit::TooHigh => (tr("还是比你的音域高"), WARN),
                Fit::TooLow => (tr("还是比你的音域低"), WARN),
                Fit::Good | Fit::High | Fit::Low => (tr("适合你的音域"), FAINT),
            };
            let centre = under(widgets::text_width(painter, text, theme::sans(11.5)));
            let shown = painter.text(centre, Align2::CENTER_CENTER, text, theme::sans(11.5), colour);
            ui.interact(shown.expand(4.0), ui.id().with("key-advice"), egui::Sense::hover()).on_hover_text(detail);
            return shown.width() + 10.0;
        }
        let text = tf!("推荐 {key}", key = key_label(advice.shift));
        let width = widgets::text_width(painter, &text, theme::sans(11.5));
        let centre = under(width + 14.0);
        let area = Rect::from_center_size(centre, vec2(width + 14.0, 19.0));
        let enabled = !song.is_recording() && !song.key_busy() && song.practice.punch.is_none();
        let response = widgets::click(ui, area, "key-advice", enabled);
        if response.hovered() && enabled {
            painter.rect_filled(area, 9.5, alpha(PEACH, 0.16));
        }
        painter.text(centre, Align2::CENTER_CENTER, &text, theme::sans(11.5), alpha(PEACH, if enabled { 1.0 } else { 0.5 }));
        if response.on_hover_text(detail).clicked() {
            acts.push(Act::Key(advice.shift - song.key_wanted));
        }
        area.width() + 10.0
    }

    /// Self-check notes about the range.
    pub(crate) fn range_notes(&mut self) {
        let user = self.user_range();
        self.notes.push(format!("singer's range: {:?}; takes pooled: {}, estimate from takes {:?}", user, self.sung.takes.len(), self.sung.estimate()));
        for item in &self.library {
            let melody = self.ranges.get(&item.root);
            let advice = match (&user, melody) {
                (Some(u), Some(Melody::Known(Some(r)))) => Some(u.advise(&r)),
                _ => None,
            };
            self.notes.push(format!("range of {}: {:?}; advice {:?}", item.name, melody, advice));
        }
        if let Some((view, test)) = self.range_view.as_ref().and_then(|v| Some((v, v.test.as_ref()?))) {
            self.notes.push(format!(
                "range test at {:?}: comfort {:?}, lowest {:?}, highest {:?}, holding {:?}, frames moved by an octave {}, result {:?}, adjusted by {:?} to {:?}",
                test.step(),
                test.comfort(),
                test.lowest(),
                test.highest(),
                test.holding(),
                test.corrected(),
                test.result(),
                view.nudge,
                view.result()
            ));
        }
        if let Some(song) = &self.song {
            self.notes.push(format!("open song key wanted {:+}, key offer {:?}", song.key_wanted, self.key_offer));
        }
    }

    /// Open the microphone and start listening.
    fn start_range_test(&mut self) {
        let Some(view) = self.range_view.as_mut() else { return };
        view.error = None;
        view.quiet_since = None;
        view.nudge = [0, 0];
        if view.simulated {
            view.test = Some(RangeTest::new());
            return;
        }
        if self.song.as_ref().map_or(false, |s| s.is_recording()) {
            view.error = Some(tr("正在录音，录完再测音域。").to_string());
            return;
        }
        self.quiet_for_range();
        let Some(view) = self.range_view.as_mut() else { return };
        if let Some(song) = self.song.as_mut() {
            if song.deck.input_device().is_some() {
                view.song_mic = true;
                song.deck.close_input();
            }
        }
        // The deck plays nothing, but it keeps the time of what the
        // microphone hears and carries ear monitoring as it does while
        // singing: it needs the output device too. Each failure is told as
        // the device it is about.
        let settings = &self.settings;
        let opened = Deck::output_format().and_then(|(rate, _)| Deck::open(Vec::new(), rate)).map_err(|e| tf!("无法打开音频输出设备：{e}", e = e)).and_then(|mut deck| {
            settings.apply_monitor_tuning(&deck);
            deck.set_monitor(settings.monitor, settings.monitor_gain, settings.monitor_reverb);
            deck.open_input().and_then(|_| deck.start_take()).map_err(|e| tf!("无法打开麦克风：{e}", e = e))?;
            Ok(deck)
        });
        match opened {
            Ok(deck) => {
                view.device = deck.input_device().map(str::to_string);
                view.mic = Some(deck);
                view.test = Some(RangeTest::new());
                (view.base, view.fresh, view.level) = (0.0, false, 0.0);
            }
            Err(e) => {
                view.error = Some(e);
                self.stop_range_mic();
            }
        }
    }

    /// Close the test's microphone (the recording behind it is not kept)
    /// and give the song its own back if it had it on.
    fn stop_range_mic(&mut self) {
        let Some(view) = self.range_view.as_mut() else { return };
        if let Some(mut deck) = view.mic.take() {
            deck.discard_take();
        }
        if std::mem::take(&mut view.song_mic) {
            if let Some(song) = self.song.as_mut() {
                if let Err(e) = song.deck.open_input() {
                    self.message = Some((true, tf!("无法打开麦克风：{e}", e = e)));
                }
            }
        }
    }

    pub(crate) fn close_range(&mut self) {
        self.stop_range_mic();
        self.range_view = None;
    }

    /// Feed what the microphone heard into the test.
    fn listen(&mut self, ctx: &egui::Context) {
        let Some(view) = self.range_view.as_mut() else { return };
        let (Some(deck), Some(test)) = (view.mic.as_mut(), view.test.as_mut()) else { return };
        crate::frame::animate(ctx);
        if let Some(e) = deck.take_error() {
            view.error = Some(tf!("音频设备出错：{e}", e = e));
        }
        view.level = (view.level * 0.85).max(deck.input_level());
        view.heard.clear();
        deck.poll_pitch(&mut view.heard);
        let mut latest = 0.0;
        for p in &view.heard {
            // After a fresh start, what the previous take still sent is old.
            if view.fresh && p.take_secs > 1.0 {
                continue;
            }
            view.fresh = false;
            test.push(view.base + p.take_secs, &p.frame);
            latest = p.take_secs;
        }
        if latest > FRESH_TAKE_SECS {
            view.base = test.now() + HOP_SECS;
            view.fresh = true;
            let _ = deck.start_take();
        }
        if test.current().is_some() {
            view.quiet_since = None;
        } else if view.quiet_since.is_none() {
            view.quiet_since = Some(test.now());
        }
        if test.step() == TestStep::Done {
            self.stop_range_mic();
        }
    }

    /// The range page, over the whole window.
    pub(crate) fn range_view_ui(&mut self, ui: &mut Ui, full: Rect) {
        let ctx = ui.ctx().clone();
        self.listen(&ctx);
        let mut todo: Vec<Do> = Vec::new();
        let painter = ui.painter().clone();
        let (left, right) = (full.left() + 32.0, full.right() - 32.0);

        // Header, on the window's title row.
        let top = full.top() + crate::chrome::TITLE_CENTER;
        crate::chrome::title_area(ui, Rect::from_min_max(full.min, pos2(full.right(), full.top() + crate::chrome::TITLE_HEIGHT)));
        painter.text(pos2(left, top - 5.0), Align2::LEFT_CENTER, tr("音域测试"), theme::bold(20.0), TEXT);
        let reserved = crate::chrome::reserved_width();
        let end = if reserved > 0.0 { full.right() - reserved - 12.0 } else { right };
        let close = tr("关闭");
        let close_width = widgets::pill_width(&painter, close, false, 38.0);
        if widgets::pill(ui, "range-close", pos2(end - close_width, top), 38.0, None, close, Pill::Frost, true).0.on_hover_text(tr("关闭（Esc）")).clicked() {
            todo.push(Do::Close);
        }
        let about = Rect::from_min_max(pos2(left, top + 8.0), pos2(end - close_width - 24.0, top + 26.0));
        widgets::fit_paragraph(&painter, about, tr("找出你唱得舒服的最低音和最高音，用来给每首歌推荐合适的调。"), 12.5, 10.5, DIM);

        let body = Rect::from_min_max(pos2(left, full.top() + 66.0), pos2(right, full.bottom() - 24.0));
        let rail = Rect::from_min_size(body.min, vec2(236.0, body.height()));
        let card = Rect::from_min_max(pos2(rail.right() + 16.0, body.top()), body.max);
        let Some(view) = self.range_view.as_ref() else { return };
        self.rail(&painter, rail, view.test.as_ref());
        theme::glass(&painter, card, 26.0);
        let inner = card.shrink(28.0);
        match view.test.as_ref().map(|t| t.step()) {
            None => self.intro_page(ui, inner, &mut todo),
            Some(TestStep::Done) => self.result_page(ui, inner, &mut todo),
            Some(_) => self.step_page(ui, inner, &mut todo),
        }

        let quiet = !ctx.memory(|m| m.any_popup_open()) && self.ask.is_none() && !self.show_settings && !ctx.wants_keyboard_input();
        if quiet && ctx.input(|i| i.key_pressed(Key::Escape)) {
            todo.push(Do::Close);
        }
        let ready = self.range_view.as_ref().and_then(|v| v.test.as_ref()).map_or(false, |t| matches!(t.step(), TestStep::Down | TestStep::Up) && t.step_done());
        if quiet && ready && ctx.input(|i| i.key_pressed(Key::Enter)) {
            todo.push(Do::Next);
        }
        for what in todo {
            match what {
                Do::Start => self.start_range_test(),
                Do::Next => {
                    if let Some(test) = self.range_view.as_mut().and_then(|v| v.test.as_mut()) {
                        test.next();
                    }
                }
                Do::Redo => {
                    let again = match self.range_view.as_mut().and_then(|v| v.test.as_mut()) {
                        Some(test) if test.step() == TestStep::Done => true,
                        Some(test) => {
                            test.redo();
                            false
                        }
                        None => false,
                    };
                    if again {
                        self.start_range_test();
                    }
                }
                Do::Back => {
                    if let Some(test) = self.range_view.as_mut().and_then(|v| v.test.as_mut()) {
                        test.back();
                    }
                }
                Do::Save => self.save_range(),
                Do::Nudge(which, by) => {
                    if let Some(view) = self.range_view.as_mut().filter(|v| v.can_nudge(which, by)) {
                        view.nudge[which] += by;
                    }
                }
                Do::Close => {
                    self.close_range();
                    return;
                }
            }
        }
    }

    /// The steps down the left side, each with what it found.
    fn rail(&self, painter: &Painter, rail: Rect, test: Option<&RangeTest>) {
        theme::glass(painter, rail, 26.0);
        let current = test.map(|t| match t.step() {
            TestStep::Comfort => 0,
            TestStep::Down => 1,
            TestStep::Up => 2,
            TestStep::Done => 4,
        });
        let found = |i: usize| -> Option<String> {
            let test = test?;
            match i {
                0 => test.comfort().map(note_name),
                1 => test.lowest().map(|n| note_name(n.midi)),
                2 => test.highest().map(|n| note_name(n.midi)),
                _ => self.range_view.as_ref().and_then(|v| v.result()).map(|(lo, hi, _)| span_text(lo, hi)),
            }
        };
        let names = [tr("最舒服的音"), tr("往下滑到最低"), tr("往上滑到最高"), tr("结果")];
        let x = rail.left() + 36.0;
        let text_left = x + 26.0;
        let width = rail.right() - 16.0 - text_left;
        let mut y = rail.top() + 40.0;
        let mut centres = Vec::new();
        for (i, name) in names.iter().enumerate() {
            // 0 done, 1 now, 2 still to come.
            let state = current.map_or(2, |c| i.cmp(&c) as i32 + 1);
            let centre = pos2(x, y);
            centres.push(centre);
            match state {
                0 => {
                    painter.circle_filled(centre, 13.0, alpha(ICE, 0.9));
                    painter.text(centre, Align2::CENTER_CENTER, (i + 1).to_string(), theme::bold(13.0), Color32::from_rgb(10, 24, 48));
                }
                1 => {
                    painter.circle_filled(centre, 13.0, alpha(PEACH, 0.18));
                    painter.circle_stroke(centre, 13.0, Stroke::new(1.5_f32, PEACH));
                    painter.text(centre, Align2::CENTER_CENTER, (i + 1).to_string(), theme::bold(13.0), PEACH);
                }
                _ => {
                    painter.circle_stroke(centre, 13.0, Stroke::new(1.0_f32, white(50)));
                    painter.text(centre, Align2::CENTER_CENTER, (i + 1).to_string(), theme::sans(13.0), DIM);
                }
            }
            let font = if state == 1 { theme::bold(14.5) } else { theme::sans(14.5) };
            let galley = widgets::wrap(painter, name, font, if state == 2 { DIM } else { TEXT }, width);
            let height = galley.size().y;
            let name_top = y - 10.0;
            painter.galley(pos2(text_left, name_top), galley, if state == 2 { DIM } else { TEXT });
            let mut bottom = name_top + height;
            if let Some(value) = found(i) {
                bottom = painter.text(pos2(text_left, bottom + 3.0), Align2::LEFT_TOP, value, theme::bold(15.0), if i == 2 { PEACH } else { ICE }).bottom();
            }
            y = (bottom + 30.0).max(y + 70.0);
        }
        for pair in centres.windows(2) {
            painter.line_segment([pair[0] + vec2(0.0, 17.0), pair[1] - vec2(0.0, 17.0)], Stroke::new(1.0_f32, white(26)));
        }
        // The range in use and where it came from, at the foot.
        if let Some(user) = self.user_range() {
            let width = rail.width() - 40.0;
            let source = widgets::wrap(painter, &source_text(&user), theme::sans(11.5), FAINT, width);
            let top = rail.bottom() - 22.0 - source.size().y - 44.0;
            if top > y - 20.0 {
                let left = rail.left() + 22.0;
                painter.line_segment([pos2(left, top - 12.0), pos2(rail.right() - 18.0, top - 12.0)], Stroke::new(1.0_f32, white(16)));
                painter.text(pos2(left, top), Align2::LEFT_TOP, tr("现在用的音域"), theme::sans(12.0), FAINT);
                painter.text(pos2(left, top + 19.0), Align2::LEFT_TOP, span_text(user.low, user.high), theme::bold(15.0), TEXT);
                painter.galley(pos2(left, top + 42.0), source, FAINT);
            }
        }
    }

    /// Before the test: what it does and how to sing it.
    fn intro_page(&self, ui: &Ui, inner: Rect, todo: &mut Vec<Do>) {
        let painter = ui.painter();
        let Some(view) = self.range_view.as_ref() else { return };
        let mut y = painter.text(inner.left_top(), Align2::LEFT_TOP, tr("三步，大约一分钟"), theme::bold(22.0), TEXT).bottom() + 18.0;
        let steps = [
            tr("唱一个最舒服的音，稳稳拖长 2 秒。"),
            tr("从这个音慢慢往下滑，在最低、还唱得稳的音上停住 1 秒。"),
            tr("再从舒适的音慢慢向上滑，在最高但仍不费力的音上保持 1 秒。"),
        ];
        for (i, step) in steps.iter().enumerate() {
            let centre = pos2(inner.left() + 13.0, y + 11.0);
            painter.circle_filled(centre, 12.0, white(22));
            painter.text(centre, Align2::CENTER_CENTER, (i + 1).to_string(), theme::bold(12.5), TEXT);
            let galley = widgets::wrap(painter, step, theme::sans(15.0), TEXT, inner.width() - 40.0);
            let height = galley.size().y;
            painter.galley(pos2(inner.left() + 38.0, y + 1.0), galley, TEXT);
            y += height.max(24.0) + 14.0;
        }
        y += 8.0;
        let tips = tr("用「啊」或「呜」唱，平常的音量就好，不用伴奏。只有稳稳唱住的音才算：一闪而过的音、破音和测错八度的地方都不算。麦克风只在测试时打开，声音不会保存。");
        y += widgets::paragraph(painter, pos2(inner.left(), y), inner.width(), tips, theme::sans(13.5), DIM) + 14.0;
        if let Some(e) = &view.error {
            y += widgets::paragraph(painter, pos2(inner.left(), y), inner.width(), e, theme::sans(13.5), WARN) + 14.0;
        }
        let button_y = inner.bottom() - 22.0;
        let room = button_y - 22.0 - 24.0 - (y + 6.0);
        if room >= 90.0 {
            test_sketch(painter, Rect::from_min_size(pos2(inner.left(), y + 6.0), vec2(inner.width(), room.min(220.0))));
        }
        let (pressed, width) = widgets::pill(ui, "range-start", pos2(inner.left(), button_y), 44.0, Some(&icons::MIC), tr("开始测试"), Pill::Solid, true);
        if pressed.clicked() {
            todo.push(Do::Start);
        }
        let device = if self.settings.input_device.is_empty() { tr("系统默认麦克风").to_string() } else { self.settings.input_device.clone() };
        let left = inner.left() + width + 18.0;
        let shown = widgets::elide(painter, &device, theme::sans(12.5), inner.right() - left);
        let rect = painter.text(pos2(left, button_y), Align2::LEFT_CENTER, shown, theme::sans(12.5), DIM);
        ui.interact(rect, ui.id().with("range-device"), egui::Sense::hover()).on_hover_text(tf!("输入设备：{name}（可在控制台中更改）", name = device));
    }

    /// One sung step: what to do, the pitch as it is sung, what was found.
    fn step_page(&self, ui: &Ui, inner: Rect, todo: &mut Vec<Do>) {
        let painter = ui.painter();
        let Some(view) = self.range_view.as_ref() else { return };
        let Some(test) = view.test.as_ref() else { return };
        let step = test.step();
        let (title, how) = match step {
            TestStep::Comfort => (tr("唱一个最舒服的音"), tr("用「啊」或「呜」，唱一个不高不低、最不费力的音，稳稳拖长 2 秒。记下后自动进入下一步。")),
            TestStep::Down => (tr("从舒服的音慢慢往下滑"), tr("一直滑到最低、但还唱得稳的音，在那里停住 1 秒。可以多试几次，取最低的一次；发虚、发抖的音不算。")),
            _ => (tr("再从舒服的音慢慢往上滑"), tr("滑到最高但仍不费力的音，保持 1 秒。可多试几次，以最高的一次为准；请勿喊叫，破音不计。")),
        };
        let mut y = painter.text(inner.left_top(), Align2::LEFT_TOP, title, theme::bold(22.0), TEXT).bottom() + 10.0;
        y += widgets::paragraph(painter, pos2(inner.left(), y), inner.width(), how, theme::sans(14.0), DIM) + 16.0;
        let bar_y = inner.bottom() - 20.0;
        let well = Rect::from_min_max(pos2(inner.left(), y), pos2(inner.right(), bar_y - 62.0));
        draw_pitch(painter, well, test);

        // What has been found, or why nothing is.
        let quiet = !view.simulated && view.quiet_since.map_or(false, |since| test.now() - since >= QUIET_SECS);
        let holding = test.holding();
        let (status, colour) = if quiet && view.level < 0.003 {
            (tr("未检测到音频输入。请检查麦克风状态和控制台中的输入设备。").to_string(), WARN)
        } else if quiet {
            (tr("听到了声音，但听不出音高：用「啊」唱一个稳定的长音，离麦克风近一点。").to_string(), WARN)
        } else {
            match step {
                TestStep::Comfort => match holding {
                    Some(h) => (tf!("已稳定 {n} 秒，请继续保持。", n = format!("{:.1}", h.secs.min(COMFORT_SECS as f32))), ICE),
                    None => (tr("唱一个音，稳稳拖长。").to_string(), DIM),
                },
                TestStep::Down => match (test.lowest(), test.comfort_at().filter(|at| test.now() - at < 2.5)) {
                    (Some(low), _) => (tf!("记下的最低音：{note}。还能更低就再试一次，否则点「下一步」。", note = note_name(low.midi)), ICE),
                    (None, Some(_)) => (tf!("最舒服的音是 {note}。现在从它开始往下滑。", note = test.comfort().map(note_name).unwrap_or_default()), ICE),
                    (None, None) => (tr("还没有稳住的低音：滑到最低还舒服的音，在那里停住。").to_string(), DIM),
                },
                _ => match test.highest() {
                    Some(high) => (tf!("记下的最高音：{note}。还能更高就再试一次，否则点「完成」。", note = note_name(high.midi)), PEACH),
                    None => (tr("还没有稳住的高音：滑到最高还舒服的音，在那里停住。").to_string(), DIM),
                },
            }
        };
        let status_rect = Rect::from_min_max(pos2(inner.left(), well.bottom() + 10.0), pos2(inner.right(), bar_y - 24.0));
        widgets::fit_paragraph(painter, status_rect, &status, 14.0, 11.5, colour);

        // The keys, right; the microphone, left.
        let mut x = inner.right();
        if step != TestStep::Comfort {
            let label = if step == TestStep::Up { tr("完成") } else { tr("下一步") };
            x -= widgets::pill_width(painter, label, false, 40.0);
            if widgets::pill(ui, "range-next", pos2(x, bar_y), 40.0, None, label, Pill::Solid, test.step_done()).0.on_hover_text(tr("回车")).clicked() {
                todo.push(Do::Next);
            }
            let redo = tr("重唱这一步");
            x -= 10.0 + widgets::pill_width(painter, redo, true, 40.0);
            if widgets::pill(ui, "range-redo", pos2(x, bar_y), 40.0, Some(&icons::RESTART), redo, Pill::Ghost, test.step_done() || holding.is_some()).0.clicked() {
                todo.push(Do::Redo);
            }
            // Back to the step before: from the glide down that means
            // singing the comfortable note again, which both glides start from.
            let back = tr("上一步");
            x -= 10.0 + widgets::pill_width(painter, back, true, 40.0);
            let tip = if step == TestStep::Down { tr("重唱最舒服的音（往下、往上滑都从它开始）") } else { tr("回到往下滑这一步，记下的最低音和最高音都保留") };
            if widgets::pill(ui, "range-back", pos2(x, bar_y), 40.0, Some(&icons::BACK), back, Pill::Ghost, true).0.on_hover_text(tip).clicked() {
                todo.push(Do::Back);
            }
        }
        let meter = Rect::from_min_max(pos2(inner.left(), bar_y - 16.0), pos2(x - 16.0, bar_y + 16.0));
        match &view.error {
            Some(e) => {
                widgets::fit_paragraph(painter, meter, e, 12.5, 10.5, WARN);
            }
            None => mic_meter(ui, meter, view.device.as_deref(), view.level),
        }
    }

    /// The test is done: the range, on a keyboard, against what was known.
    fn result_page(&self, ui: &Ui, inner: Rect, todo: &mut Vec<Do>) {
        let painter = ui.painter();
        let Some(view) = self.range_view.as_ref() else { return };
        let bar_y = inner.bottom() - 22.0;
        let again = tr("重新测试");
        let Some((low, high, comfort)) = view.result() else {
            painter.text(inner.left_top(), Align2::LEFT_TOP, tr("这次没有测到完整的结果。"), theme::bold(20.0), TEXT);
            if widgets::pill(ui, "range-again", pos2(inner.left(), bar_y), 44.0, Some(&icons::RESTART), again, Pill::Solid, true).0.clicked() {
                todo.push(Do::Redo);
            }
            return;
        };
        let mut y = painter.text(inner.left_top(), Align2::LEFT_TOP, tr("你的音域"), theme::sans(14.0), DIM).bottom() + 4.0;
        let big = painter.text(pos2(inner.left(), y), Align2::LEFT_TOP, span_text(low, high), theme::bold(44.0), TEXT);
        y = big.bottom() + 6.0;
        // Beside it, each end a semitone at a time: the singer knows best.
        // The highest note on top, as on a staff.
        let font = theme::sans(13.0);
        let labels = [tr("最低"), tr("最高")];
        let label_width = labels.iter().map(|l| widgets::text_width(painter, l, font.clone())).fold(0.0, f32::max);
        let note_width = 48.0;
        let left = inner.right() - (label_width + 12.0 + 22.0 + note_width + 22.0);
        for (which, value) in [low, high].into_iter().enumerate() {
            let cy = big.center().y + if which == 0 { 19.0 } else { -19.0 };
            painter.text(pos2(left, cy), Align2::LEFT_CENTER, labels[which], font.clone(), DIM);
            let minus = pos2(left + label_width + 12.0 + 11.0, cy);
            let note = pos2(minus.x + 11.0 + note_width / 2.0, cy);
            let plus = pos2(note.x + note_width / 2.0 + 11.0, cy);
            painter.text(note, Align2::CENTER_CENTER, note_name(value), theme::bold(15.0), if which == 0 { ICE } else { PEACH });
            if widgets::glyph(ui, ("range-nudge", which, -1), minus, 17.0, &icons::MINUS, false, view.can_nudge(which, -1), Color32::WHITE, tr("低一个半音")).clicked() {
                todo.push(Do::Nudge(which, -1));
            }
            if widgets::glyph(ui, ("range-nudge", which, 1), plus, 17.0, &icons::PLUS, false, view.can_nudge(which, 1), Color32::WHITE, tr("高一个半音")).clicked() {
                todo.push(Do::Nudge(which, 1));
            }
        }
        let semitones = (high.round() - low.round()) as i32;
        let line = tf!("{n} 个半音 · 最舒服的音 {note}", n = semitones, note = note_name(comfort));
        y = painter.text(pos2(inner.left(), y), Align2::LEFT_TOP, line, theme::sans(14.5), DIM).bottom() + 20.0;
        let keys = Rect::from_min_size(pos2(inner.left(), y), vec2(inner.width(), 76.0));
        keyboard(painter, keys, low, high, comfort);
        y = keys.bottom() + 26.0;

        let mut lines: Vec<(String, Color32)> = Vec::new();
        if semitones < 7 {
            lines.push((tr("测出的音域不到 7 个半音，可能没有滑到底或滑到顶。可以重新测一次。").to_string(), WARN));
        }
        if let Some(before) = &self.settings.voice_range {
            lines.push((tf!("上次测试（{date}）：{range}", date = before.date, range = span_text(before.low, before.high)), DIM));
        }
        if let Some((sung, takes)) = self.sung.estimate() {
            lines.push((tf!("你的 {n} 段录音里稳稳唱到的：{range}", n = takes, range = span_text(sung.low, sung.high)), DIM));
        }
        let mine = Range { low, high, comfort: Some(comfort), source: Source::Test(None) };
        let (mut good, mut moved, mut other) = (0, 0, 0);
        for item in &self.library {
            if let Some(Melody::Known(Some(range))) = self.ranges.get(&item.root) {
                match mine.advise(&range).fit {
                    Fit::Good => good += 1,
                    Fit::High | Fit::Low => moved += 1,
                    Fit::Wide | Fit::TooHigh | Fit::TooLow => other += 1,
                }
            }
        }
        if good + moved + other > 0 {
            lines.push((tf!("按这个音域，曲库里原调就合适的有 {good} 首，升降调后合适的 {moved} 首，不适合的 {other} 首。", good = good, moved = moved, other = other), TEXT));
        }
        for (text, colour) in lines {
            y += widgets::paragraph(painter, pos2(inner.left(), y), inner.width(), &text, theme::sans(13.5), colour) + 8.0;
        }

        let (pressed, width) = widgets::pill(ui, "range-save", pos2(inner.left(), bar_y), 44.0, None, tr("保存这个音域"), Pill::Solid, true);
        if pressed.on_hover_text(tr("保存后，曲库会按它给每首歌推荐调；以后可以随时重新测试。")).clicked() {
            todo.push(Do::Save);
        }
        if widgets::pill(ui, "range-again", pos2(inner.left() + width + 12.0, bar_y), 44.0, Some(&icons::RESTART), again, Pill::Frost, true).0.clicked() {
            todo.push(Do::Redo);
        }
    }

    fn save_range(&mut self) {
        let Some((low, high, comfort)) = self.range_view.as_ref().and_then(|v| v.result()) else { return };
        let (y, m, d, _) = crate::stats::local_now();
        let round = |v: f32| (v * 100.0).round() / 100.0;
        self.settings.voice_range = Some(VoiceRange { low: round(low), high: round(high), comfort: round(comfort), date: format!("{y:04}-{m:02}-{d:02}") });
        self.settings.save(&self.env.library);
        self.close_range();
        self.info(tf!("已保存你的音域 {range}。曲库会按它给每首歌推荐调。", range = span_text(low, high)));
    }
}

/// What the test asks for, drawn: a held note, a glide down to a held low
/// note, a glide up to a held high one. The held parts are what counts.
fn test_sketch(painter: &Painter, rect: Rect) {
    theme::well(painter, rect, 18.0);
    let inner = rect.shrink2(vec2(36.0, 26.0));
    let (mid, low, high) = (inner.center().y, inner.bottom() - 6.0, inner.top() + 22.0);
    let x = |f: f32| inner.left() + f * inner.width();
    painter.extend(Shape::dashed_line(&[pos2(inner.left(), mid), pos2(inner.right(), mid)], Stroke::new(1.0_f32, white(40)), 6.0, 5.0));
    let glide = Stroke::new(2.0_f32, alpha(ICE, 0.6));
    let held = Stroke::new(4.0_f32, PEACH);
    painter.line_segment([pos2(x(0.30), mid), pos2(x(0.50), low)], glide);
    painter.line_segment([pos2(x(0.66), mid), pos2(x(0.84), high)], glide);
    for (i, (from, to, y)) in [(0.02, 0.22, mid), (0.50, 0.64, low), (0.84, 0.98, high)].into_iter().enumerate() {
        painter.line_segment([pos2(x(from), y), pos2(x(to), y)], held);
        let badge = pos2((x(from) + x(to)) / 2.0, y - 18.0);
        painter.circle_filled(badge, 10.0, white(24));
        painter.text(badge, Align2::CENTER_CENTER, (i + 1).to_string(), theme::bold(11.5), TEXT);
    }
}

/// The microphone in use and a live level: five bars in decibels.
fn mic_meter(ui: &Ui, rect: Rect, device: Option<&str>, level: f32) {
    let painter = ui.painter();
    let y = rect.center().y;
    icons::MIC.stroke(painter, pos2(rect.left() + 9.0, y), 18.0, alpha(TEXT, 0.9), 1.5);
    let db = (20.0 * level.max(1e-4).log10()).clamp(-50.0, 0.0);
    let lit = ((db + 50.0) / 50.0 * 5.0).round() as usize;
    for i in 0..5 {
        let x = rect.left() + 26.0 + i as f32 * 6.0;
        let h = 4.0 + i as f32 * 2.4;
        let colour = if i < lit { if i == 4 { theme::BAD } else { ICE } } else { white(34) };
        painter.rect_filled(Rect::from_min_max(pos2(x, y + 7.0 - h), pos2(x + 3.0, y + 7.0)), 1.5, colour);
    }
    if let Some(name) = device {
        let left = rect.left() + 64.0;
        let shown = widgets::elide(painter, name, theme::sans(12.5), (rect.right() - left).max(0.0));
        let named = painter.text(pos2(left, y), Align2::LEFT_CENTER, shown, theme::sans(12.5), DIM);
        ui.interact(named, ui.id().with("range-mic"), egui::Sense::hover()).on_hover_text(name);
    }
}

/// The pitch as it is sung, over the last seconds: the line of the voice
/// (octave errors already corrected), a ball where it is now, lines at the
/// notes found, and on the right the note being sung in a ring that fills
/// while it is held.
fn draw_pitch(painter: &Painter, well: Rect, test: &RangeTest) {
    theme::well(painter, well, 18.0);
    let clip = painter.with_clip_rect(well.shrink(1.0));
    let readout_width = 150.0;
    let plot = Rect::from_min_max(pos2(well.left() + 52.0, well.top() + 18.0), pos2(well.right() - readout_width - 16.0, well.bottom() - 18.0));
    let now = test.now();
    let current = test.current();
    let anchor = test.comfort().or(current).unwrap_or(55.0);
    let (mut lo, mut hi) = (anchor - 12.0, anchor + 12.0);
    for m in [test.lowest().map(|n| n.midi), test.highest().map(|n| n.midi), current].into_iter().flatten() {
        lo = lo.min(m - 3.0);
        hi = hi.max(m + 3.0);
    }
    for (_, m) in test.trail().filter(|(t, m)| *m > 0.0 && *t >= now - SHOWN_SECS) {
        lo = lo.min(m - 1.0);
        hi = hi.max(m + 1.0);
    }
    let (lo, hi) = (lo.floor(), hi.ceil());
    let y_of = |m: f32| plot.bottom() - (m - lo) / (hi - lo).max(1.0) * plot.height();
    let x_of = |t: f64| plot.right() - ((now - t) / SHOWN_SECS) as f32 * plot.width();

    // A faint line per semitone, a stronger one with its name at each C
    // (and G, when the view is narrow enough to have room).
    for n in lo as i32..=hi as i32 {
        let y = y_of(n as f32);
        let c = n.rem_euclid(12) == 0;
        clip.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0_f32, white(if c { 22 } else { 7 })));
        if c || (hi - lo <= 26.0 && n.rem_euclid(12) == 7) {
            clip.text(pos2(well.left() + 14.0, y), Align2::LEFT_CENTER, note_name(n as f32), theme::sans(11.0), if c { white(150) } else { white(80) });
        }
    }

    // What was found, as lines across.
    let mark = |m: f32, colour: Color32, label: String, dashed: bool| {
        let y = y_of(m);
        let stroke = Stroke::new(1.4_f32, alpha(colour, 0.75));
        if dashed {
            clip.extend(Shape::dashed_line(&[pos2(plot.left(), y), pos2(plot.right(), y)], stroke, 6.0, 5.0));
        } else {
            clip.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], stroke);
        }
        let galley = clip.layout_no_wrap(label, theme::sans(11.5), colour);
        let at = pos2(plot.left() + 8.0, y - galley.size().y - 3.0);
        clip.rect_filled(Rect::from_min_size(at - vec2(5.0, 1.0), galley.size() + vec2(10.0, 2.0)), 5.0, Color32::from_rgba_unmultiplied(8, 14, 34, 210));
        clip.galley(at, galley, colour);
    };
    if let Some(c) = test.comfort() {
        mark(c, DIM, tf!("最舒服 {note}", note = note_name(c)), true);
    }
    if let Some(low) = test.lowest() {
        mark(low.midi, ICE, tf!("最低 {note}", note = note_name(low.midi)), false);
    }
    if let Some(high) = test.highest() {
        mark(high.midi, PEACH, tf!("最高 {note}", note = note_name(high.midi)), false);
    }

    // The voice. A piece of two frames or less is a blip of the tracker,
    // not singing, and is left out.
    let stroke = Stroke::new(2.2_f32, alpha(ICE, 0.85));
    let mut line: Vec<Pos2> = Vec::new();
    let mut last: Option<f64> = None;
    for (t, m) in test.trail().filter(|(t, _)| *t >= now - SHOWN_SECS) {
        let point = (*m > 0.0).then(|| pos2(x_of(*t), y_of(*m)));
        let jump = matches!((line.last(), point), (Some(a), Some(b)) if (a.y - b.y).abs() > plot.height() * 0.25);
        let broken = point.is_none() || last.map_or(false, |l| t - l > 0.05) || jump;
        if broken {
            if line.len() > 2 {
                clip.add(Shape::line(std::mem::take(&mut line), stroke));
            }
            line.clear();
        }
        if let Some(p) = point {
            line.push(p);
            last = Some(*t);
        }
    }
    if line.len() > 2 {
        clip.add(Shape::line(line, stroke));
    }
    if let Some(m) = current {
        let ball = pos2(plot.right(), y_of(m));
        clip.circle_filled(ball, 9.0, alpha(PEACH, 0.25));
        clip.circle_filled(ball, 5.5, PEACH);
    }

    // The note now, in a ring that fills while it is held.
    let centre = pos2(well.right() - readout_width / 2.0 - 8.0, well.center().y);
    let radius = (readout_width / 2.0 - 14.0).min(well.height() / 2.0 - 24.0).max(24.0);
    painter.circle_stroke(centre, radius, Stroke::new(4.0_f32, white(16)));
    let needed = if test.step() == TestStep::Comfort { COMFORT_SECS } else { EDGE_SECS };
    let held = test.holding().map(|h| (h.secs as f64 / needed).min(1.0) as f32);
    if let Some(fraction) = held.filter(|f| *f > 0.0) {
        let colour = if fraction >= 1.0 { ICE } else { PEACH };
        let steps = (48.0 * fraction).ceil().max(2.0) as usize;
        let points: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * fraction * i as f32 / steps as f32;
                centre + vec2(a.cos(), a.sin()) * radius
            })
            .collect();
        painter.add(Shape::line(points, Stroke::new(4.0_f32, colour)));
    }
    match current.or(test.holding().map(|h| h.midi)) {
        Some(m) => {
            painter.text(centre - vec2(0.0, 6.0), Align2::CENTER_CENTER, note_name(m), theme::bold(30.0), TEXT);
            painter.text(centre + vec2(0.0, 20.0), Align2::CENTER_CENTER, format!("{:.0} Hz", midi_to_hz(m)), theme::sans(12.0), DIM);
        }
        None => {
            painter.text(centre, Align2::CENTER_CENTER, "–", theme::bold(30.0), FAINT);
        }
    }
}

/// Four octaves of keys (more if the range needs them), the range lit,
/// the most comfortable note marked.
fn keyboard(painter: &Painter, rect: Rect, low: f32, high: f32, comfort: f32) {
    let (low, high, comfort) = (low.round() as i32, high.round() as i32, comfort.round() as i32);
    let first = 36.min((low - 2).div_euclid(12) * 12);
    let last = 83.max((high + 2).div_euclid(12) * 12 + 11);
    let is_black = |n: i32| matches!(n.rem_euclid(12), 1 | 3 | 6 | 8 | 10);
    let whites: Vec<i32> = (first..=last).filter(|n| !is_black(*n)).collect();
    let key_width = rect.width() / whites.len() as f32;
    let keys = Rect::from_min_max(rect.min, pos2(rect.right(), rect.bottom() - 18.0));
    let lit = |n: i32| (low..=high).contains(&n);
    let mut left_of = std::collections::HashMap::new();
    for (i, n) in whites.iter().enumerate() {
        let r = Rect::from_min_size(pos2(keys.left() + i as f32 * key_width, keys.top()), vec2(key_width - 1.5, keys.height()));
        left_of.insert(*n, r.left());
        let fill = if *n == comfort { alpha(PEACH, 0.85) } else if lit(*n) { alpha(ICE, 0.62) } else { white(26) };
        painter.rect_filled(r, 4.0, fill);
        if n.rem_euclid(12) == 0 {
            painter.text(pos2(r.left() + 2.0, rect.bottom()), Align2::LEFT_BOTTOM, note_name(*n as f32), theme::sans(11.0), FAINT);
        }
    }
    for n in (first..=last).filter(|n| is_black(*n)) {
        let Some(left) = left_of.get(&(n - 1)) else { continue };
        let r = Rect::from_min_size(pos2(left + key_width * 0.62, keys.top()), vec2(key_width * 0.72, keys.height() * 0.6));
        let fill = if n == comfort { PEACH } else if lit(n) { Color32::from_rgb(60, 112, 150) } else { Color32::from_rgb(8, 14, 32) };
        painter.rect_filled(r, 3.0, fill);
        painter.rect_stroke(r, 3.0, Stroke::new(1.0_f32, Color32::from_rgb(4, 8, 22)), StrokeKind::Inside);
    }
}
