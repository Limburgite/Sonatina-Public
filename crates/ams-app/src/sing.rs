//! Singing: the overview (a grid of tiles around the pitch river) and the
//! full-screen stage the river tile opens into.

use crate::lang::{self, tk, tr};
use crate::app::{clock, key_label, Act, App, Tab};
use crate::icons;
use crate::river::{self, River};
use crate::song::{Song, KEY_RANGE};
use crate::stats::local_now;
use crate::theme::{self, alpha, white, BAD, DIM, FAINT, ICE, PEACH, TEXT, WARN};
use crate::widgets::{self, Pill};
use crate::karaoke;
use ams_sing::session::Found;
use ams_sing::{Advice, Grade, Score};
use eframe::egui::{pos2, vec2, Align2, Color32, Painter, Pos2, Rect, Stroke, Ui};

mod practice;
pub(crate) use practice::Do;

const TUNE_MODES: [(&str, &str, &str); 4] = [
    ("off", tk("原声"), tk("不修音高；人声处理和音量平衡照常。")),
    ("natural", tk("自然"), tk("校正明显的音高偏差，保留颤音和演唱特征。")),
    ("studio", tk("录音室"), tk("音准修得更彻底、更快。")),
    ("electronic", tk("电子"), tk("每个音都吸到正确的音高上，有明显的电音效果。")),
];

/// One observation about a sung line, in the interface language.
pub(crate) fn advice_text(advice: &Advice) -> String {
    let whole = |v: f32| format!("{v:.0}");
    match *advice {
        Advice::NotSung => tr("本句几乎未检测到演唱。").to_string(),
        Advice::PartlySung { percent } => tf!("本句演唱覆盖率约为 {percent}%。", percent = whole(percent)),
        Advice::Flat { cents } => tf!("这一句整体偏低约 {cents} 音分。", cents = whole(cents)),
        Advice::Sharp { cents } => tf!("这一句整体偏高约 {cents} 音分。", cents = whole(cents)),
        Advice::Late { ms } => tf!("进入偏晚，比原唱慢了约 {ms} 毫秒。", ms = whole(ms)),
        Advice::Early { ms } => tf!("进入偏早，比原唱快了约 {ms} 毫秒。", ms = whole(ms)),
        Advice::LowNotes { percent } => tf!("这一句约有 {percent}% 的音唱低了。", percent = whole(percent)),
        Advice::HighNotes { percent } => tf!("这一句约有 {percent}% 的音唱高了。", percent = whole(percent)),
        Advice::OffMelody => tr("这一句没有跟上旋律的高低。").to_string(),
        Advice::Unsteady { cents } => tf!("音高不够稳，上下浮动约 {cents} 音分。", cents = whole(cents)),
        Advice::CutShort { percent } => tf!("长音未唱满，后半段仅保持了约 {percent}%。", percent = whole(percent)),
        Advice::Good => tr("这一句唱得很准。").to_string(),
    }
}

/// The one thing to do better in a line, short enough to read while singing.
fn hint(advice: &Advice) -> (String, Color32) {
    let pitch = |cents: f32| {
        let (word, ink) = river::intonation(cents.round() as i32);
        (format!("{word} {cents:+.0} ¢"), ink)
    };
    let whole = |v: f32| format!("{v:.0}");
    match *advice {
        Advice::Flat { cents } => pitch(-cents),
        Advice::Sharp { cents } => pitch(cents),
        Advice::Late { ms } => (tf!("偏晚 {ms} 毫秒", ms = whole(ms)), WARN),
        Advice::Early { ms } => (tf!("偏早 {ms} 毫秒", ms = whole(ms)), WARN),
        Advice::LowNotes { .. } => (tr("有些音偏低").into(), ICE),
        Advice::HighNotes { .. } => (tr("有些音偏高").into(), PEACH),
        Advice::OffMelody => (tr("没跟上旋律").into(), WARN),
        Advice::NotSung => (tr("没有唱到").into(), DIM),
        Advice::PartlySung { .. } => (tr("没有唱满").into(), WARN),
        Advice::Unsteady { .. } => (tr("音高不稳").into(), WARN),
        Advice::CutShort { .. } => (tr("长音偏短").into(), WARN),
        Advice::Good => { let (word, ink) = river::intonation(0); (word.into(), ink) }
    }
}

/// What the score cards show: while a take is being sung, that take so far.
fn shown_score(song: &Song) -> Option<&Score> {
    if song.singing_take() { song.live_score.score.as_ref() } else { song.score.as_ref() }
}

/// What can be said about the line at the playhead.
struct LineNow {
    label: &'static str,
    score: Option<f32>,
    /// Against the same line of the take before this one.
    delta: Option<f32>,
    advice: Option<String>,
    hint: Option<(String, Color32)>,
}

fn line_now(song: &Song, now: f64) -> LineNow {
    let previous = |start: f64| song.previous.as_ref().and_then(|p| p.line(start));
    if song.is_recording() {
        // Scored as soon as the line is over, and held against the take
        // that is there now: practice leaves it in place, and a new take
        // only replaces it once it is finished.
        let before = |index: usize| match &song.score {
            Some(score) => score.lines.get(index).and_then(|l| l.score),
            None => song.spans.get(index).and_then(|s| previous(s.0)),
        };
        let latest = song.live_line.as_ref();
        let score = latest.and_then(|(_, l)| l.score);
        let delta = latest.and_then(|(i, _)| score.zip(before(*i))).map(|(s, p)| s - p);
        let advice = latest.and_then(|(_, l)| l.notes.first().map(advice_text));
        let hint = latest.and_then(|(_, l)| l.notes.first().map(hint));
        return LineNow { label: tr("刚唱完的一句"), score, delta, advice, hint };
    }
    let line = song.score.as_ref().and_then(|s| s.lines.iter().rev()
        .find(|l| l.start <= now + 0.05 && now < l.end + 0.45));
    match line {
        Some(line) => LineNow { label: tr("这一句"), score: line.score, delta: line.score.zip(previous(line.start)).map(|(s, p)| s - p), advice: line.notes.first().map(advice_text), hint: line.notes.first().map(hint) },
        None => LineNow { label: tr("这一句"), score: None, delta: None, advice: None, hint: None },
    }
}

/// A calm line over the pitch display, on a plate of its own so that it
/// can be read above notes and lines; as wide as its text, wrapped if long.
fn notice_plate(painter: &Painter, at: Pos2, most: f32, text: &str, size: f32) {
    let galley = widgets::wrap(painter, text, theme::sans(size), WARN, most - 24.0);
    let plate = Rect::from_min_size(at, galley.size() + vec2(24.0, 10.0));
    painter.rect_filled(plate, 10.0, Color32::from_rgba_unmultiplied(12, 22, 50, 215));
    painter.rect_stroke(plate, 10.0, Stroke::new(1.0_f32, alpha(WARN, 0.28)), eframe::egui::StrokeKind::Inside);
    painter.galley(at + vec2(12.0, 5.0), galley, WARN);
}

/// Why the guide and the scores may not be trustworthy for this song.
pub(crate) fn melody_warning(song: &Song) -> Option<String> {
    // What the song has, not what of it is judged.
    let melody_secs = song.targets.song_secs;
    if song.targets.voiced_frames == 0 {
        Some(tr("这首歌没有提取到可用的旋律，无法显示参考音高和评分").into())
    } else if melody_secs < (song.deck.duration_secs() * 0.08).max(5.0) {
        Some(tf!("整首歌只提取到 {melody_secs} 秒旋律（可能是纯音乐，或人声没有被分离出来），评分意义有限", melody_secs = format!("{:.0}", melody_secs)))
    } else {
        song.melody_confidence.filter(|c| *c < 0.85).map(|c| tf!("旋律估计的把握较低（{n}%），参考音高和评分可能不准", n = format!("{:.0}", c * 100.0)))
    }
}

/// The greeting line cut after its first part ("Good afternoon." / "What
/// would you like to sing?"), for a window too narrow for one line. Left
/// whole when the translation does not start with the greeting.
fn split_greeting(full: &str, greeting: &str) -> Vec<String> {
    if let Some(rest) = full.strip_prefix(greeting) {
        let cut = rest.find(char::is_alphanumeric).unwrap_or(rest.len());
        let (punctuation, question) = rest.split_at(cut);
        if !question.is_empty() {
            return vec![format!("{greeting}{}", punctuation.trim_end()), question.to_string()];
        }
    }
    vec![full.to_string()]
}

fn status(song: &Song) -> String {
    if song.practising() {
        return tr("练唱中 · 不保存录音").into();
    }
    if song.punch_recording() {
        return tr("正在重录").into();
    }
    if song.is_recording() {
        return tr("正在录音").into();
    }
    let score = song.score.as_ref();
    match (&song.take, score.and_then(|s| s.total)) {
        (Some(_), Some(total)) if score.is_some_and(Score::of_a_part) => tf!("录音评分 {total}（歌曲的一部分）", total = format!("{:.0}", total)),
        (Some(_), Some(total)) => tf!("录音评分 {total}", total = format!("{:.0}", total)),
        (Some(_), None) => tr("已有录音").into(),
        (None, _) => tr("还没有录音").into(),
    }
}

fn delta_text(delta: f32) -> (String, Color32) {
    // Rounded as `{:+.0}` shows it (a half to even), so 0.5 is no change.
    if delta.round_ties_even() == 0.0 {
        (tr("和上一遍持平").into(), DIM)
    } else {
        (tf!("比上一遍 {delta}", delta = format!("{:+.0}", delta)), if delta > 0.0 { PEACH } else { DIM })
    }
}

/// The five measured dimensions, spread over `rect`.
pub(crate) fn five(painter: &Painter, rect: Rect, score: Option<&Score>) {
    let rows = [
        (tr("音准"), score.map(|s| s.pitch)),
        (tr("节奏"), score.map(|s| s.rhythm)),
        (tr("稳定"), score.map(|s| s.stability)),
        (tr("气息"), score.and_then(|s| s.breath)),
        (tr("完整度"), score.map(|s| s.coverage)),
    ];
    let step = rect.height() / rows.len() as f32;
    let label_width = widgets::metric_label_width(painter, &rows.map(|r| r.0));
    for (i, (label, value)) in rows.into_iter().enumerate() {
        let row = Rect::from_min_max(pos2(rect.left(), rect.top() + step * i as f32), pos2(rect.right(), rect.top() + step * (i + 1) as f32));
        widgets::metric(painter, row, label, label_width, value, 1.0);
    }
}

impl App {
    fn guide_button(&self, ui: &Ui, id: &str, right: Pos2, song: &Song, acts: &mut Vec<Act>) -> f32 {
        let on = self.settings.guide_gain > 0.0 && !song.punch_waiting();
        let label = if on { tr("原唱开") } else { tr("原唱关") };
        let w = widgets::pill_width(ui.painter(), label, false, 30.0);
        let edge = right.x - w;
        let mode = if on { Pill::On } else { Pill::Frost };
        let (key, _) = widgets::pill(ui, (id, "guide"), pos2(edge, right.y), 30.0, None, label, mode, !song.punch_waiting());
        if key.on_hover_text(tr("原唱只供监听，不混入录音或成品。请戴耳机，避免麦克风收到外放声。")).clicked() {
            acts.push(Act::ToggleGuide);
        }
        edge
    }

    /// The way to the lyrics beside the lyrics themselves, on the side that
    /// the pronunciation key leaves free: editing, timing, recognition.
    fn lyric_key(&self, ui: &Ui, id: &str, left: Pos2, height: f32, song: &Song, acts: &mut Vec<Act>) {
        if !song.has_lyrics() || song.is_recording() { return; }
        if widgets::pill(ui, id, left, height, None, tr("歌词"), Pill::Frost, true).0.on_hover_text(tr("歌词：粘贴、导入、识别、对时间")).clicked() {
            acts.push(Act::Lyrics);
        }
    }

    fn lyric_key_room(&self, painter: &Painter, song: &Song, height: f32) -> f32 {
        if song.has_lyrics() { widgets::pill_width(painter, tr("歌词"), false, height) + 14.0 } else { 0.0 }
    }

    fn river(&self, painter: &Painter, rect: Rect, song: &Song, now: f64, thickness: f32, before: f64, after: f64, overlay: impl FnOnce()) {
        let recording = song.is_recording();
        let preview = !recording && song.deck.input_device().is_some() && !song.punch_waiting();
        let live = recording || preview;
        let sung: &[(f64, f32)] = if preview {
            &song.mic_preview
        } else if recording || song.take.is_none() {
            &song.live
        } else if song.take_key == song.key {
            // While a line sung again is compared: the version heard.
            song.heard_take_points()
        } else {
            // The stored take was sung in another key than the one playing.
            &[]
        };
        let key = song.key as f32;
        let last = if preview { song.mic_fresh } else { song.last_voice };
        // The screenshot fixture pauses the clock on a recorded frame.
        let frozen = self.launch.screenshot.is_some() && recording && song.deck.input_device().is_none()
            && sung.last().is_some_and(|(t, _)| (now - t).abs() < 0.21);
        let fresh = !live || frozen || last.is_some_and(|at| at.elapsed().as_millis() < 210);
        let targets = &song.targets;
        let river = River { notes: &targets.notes, melody: &targets.melody, sung, now, range: (targets.range.0 + key, targets.range.1 + key), key, before, after, live, thickness };
        river.paint(painter, rect, fresh);
        overlay();
        if rect.height() > 32.0 && (live || song.take_key == song.key || song.take.is_none()) {
            let at = if self.sound_notice(painter.ctx()).is_some() || melody_warning(song).is_some() { rect.bottom() - 19.0 } else { rect.top() + 19.0 };
            river.feedback(&painter.with_clip_rect(rect.intersect(painter.clip_rect())), pos2(rect.right() - 13.0, at), fresh);
        }
    }

    /// Record, previous line, play or pause, next line, back to the start,
    /// loop: bare glyphs, the play key larger than the rest, the six centred
    /// as a group. The record key practises (blue) where a take cannot be
    /// kept, and sings a line again while one is chosen for that.
    fn transport(&self, ui: &Ui, id: &str, centre: Pos2, play: f32, song: &Song, acts: &mut Vec<Act>) {
        let recording = song.is_recording();
        let (small, step) = (play * 0.62, play * 1.75);
        // Keep in step with `practice::transport_left`.
        let at = |i: f32| pos2(centre.x + step * (i - 0.5), centre.y);
        let (record_icon, record_tint, record_tip, record_act) = practice::record_key(song);
        let record_size = if std::ptr::eq(record_icon, &icons::DOT) && record_tint == PEACH {
            practice::record_size(play)
        } else {
            small * 1.05
        };
        if widgets::glyph(ui, (id, "record"), at(-2.0), record_size, record_icon, true, true, record_tint, record_tip).clicked() {
            acts.push(record_act);
        }
        if widgets::glyph(ui, (id, "prev"), at(-1.0), small, &icons::PREV, true, !recording, Color32::WHITE, tr("上一句")).clicked() {
            acts.push(Act::PrevLine);
        }
        let playing = song.deck.is_playing();
        if widgets::glyph(ui, (id, "play"), at(0.0), play, if playing { &icons::PAUSE } else { &icons::PLAY }, true, !recording, Color32::WHITE, if playing { tr("暂停（空格）") } else { tr("播放（空格）") }).clicked() {
            acts.push(Act::TogglePlay);
        }
        if widgets::glyph(ui, (id, "next"), at(1.0), small, &icons::NEXT, true, !recording, Color32::WHITE, tr("下一句")).clicked() {
            acts.push(Act::NextLine);
        }
        if widgets::glyph(ui, (id, "restart"), at(2.0), small * 0.95, &icons::RESTART, false, !recording, Color32::WHITE, tr("回到开头")).clicked() {
            acts.push(Act::Restart);
        }
        self.loop_key(ui, id, at(3.0), small * 0.95, song, acts);
    }

    /// Half the width of the key and tempo controls: room for the widest
    /// label either can show, so the keys do not move.
    fn control_half(&self, painter: &Painter) -> f32 {
        let font = theme::sans(13.5);
        let keys = [0, KEY_RANGE, -KEY_RANGE].map(|k| format!("{} …", key_label(k)));
        let tempos = [crate::song::MIN_TEMPO, crate::song::MAX_TEMPO].map(|t| format!("{} …", practice::tempo_label(t)));
        let widest = keys.iter().chain(&tempos).map(|l| widgets::text_width(painter, l, font.clone())).fold(0.0, f32::max);
        widest / 2.0 + 20.0
    }

    /// Key down, the current key, key up. With `Align2::RIGHT_CENTER` the
    /// up key ends at `at`; otherwise the label is centred on it. The keys sit
    /// beside the widest label any key can have, so they do not move as the
    /// key changes and long words do not run into them.
    fn key_control(&self, ui: &Ui, id: &str, at: Pos2, align: Align2, song: &Song, acts: &mut Vec<Act>) {
        let enabled = !song.is_recording() && song.practice.punch.is_none();
        let painter = ui.painter();
        let font = theme::sans(13.5);
        let half = self.control_half(painter);
        let centre = if align == Align2::RIGHT_CENTER { at - vec2(half + 9.0, 0.0) } else { at };
        let busy = song.key_busy() && song.key_wanted != song.key;
        let label = if busy { format!("{} …", key_label(song.key_wanted)) } else { key_label(song.key) };
        painter.text(centre, Align2::CENTER_CENTER, label, font, if busy { ICE } else { TEXT });
        if widgets::glyph(ui, (id, "key-down"), centre - vec2(half, 0.0), 17.0, &icons::MINUS, false, enabled && song.key_wanted > -KEY_RANGE, Color32::WHITE, tr("降一个半音（伴奏和原唱一起变调）")).clicked() {
            acts.push(Act::Key(-1));
        }
        if widgets::glyph(ui, (id, "key-up"), centre + vec2(half, 0.0), 17.0, &icons::PLUS, false, enabled && song.key_wanted < KEY_RANGE, Color32::WHITE, tr("升一个半音（伴奏和原唱一起变调）")).clicked() {
            acts.push(Act::Key(1));
        }
    }

    /// The lyric line at the playhead, lit word by word as it is sung (see
    /// karaoke.rs; evenly over the line when it has no timing).
    fn lyric_line(&self, painter: &Painter, centre: Pos2, max_width: f32, size: f32, song: &Song, now: f64) {
        let has_lyrics = song.dir.project.lyrics.as_ref().map_or(false, |l| !l.lines.is_empty());
        if !has_lyrics {
            painter.text(centre, Align2::CENTER_CENTER, tr("没有歌词 · 跟着音高河唱也能评分"), theme::sans((size * 0.5).clamp(13.0, 17.0)), FAINT);
            return;
        }
        match song.line_at(now) {
            Some(index) => {
                let (start, end, text) = &song.spans[index];
                let fraction = if now > end + 0.3 { 0.0 } else { ((now - start) / (end - start).max(0.2)) as f32 };
                let base = if now > end + 0.3 { alpha(TEXT, 0.4) } else { alpha(TEXT, 0.82) };
                let lit_now = if now > end + 0.3 { f64::NEG_INFINITY } else { now };
                karaoke::sung_line(painter, centre, max_width, size, text, song.lyric_view.timing.get(index), lit_now, fraction.clamp(0.0, 1.0), base, PEACH);
            }
            None => {
                // No line at all can happen for a moment after the lyrics
                // changed and before the lines are worked out again.
                if let Some(first) = song.spans.first() {
                    karaoke::sung_line(painter, centre, max_width, size, &first.2, None, f64::NEG_INFINITY, 0.0, alpha(TEXT, 0.4), PEACH);
                }
            }
        }
    }

    pub(crate) fn overview(&mut self, ui: &mut Ui, area: Rect, acts: &mut Vec<Act>) {
        let gap = 14.0;
        let col = (area.width() - 11.0 * gap) / 12.0;
        let span = |from: usize, to: usize, top: f32, bottom: f32| Rect::from_min_max(pos2(area.left() + from as f32 * (col + gap), top), pos2(area.left() + to as f32 * (col + gap) + col, bottom));
        let split = area.top() + (area.height() - gap) * 0.62;
        let ui = &*ui;
        self.hero(ui, span(0, 7, area.top(), split), acts);
        self.tune_tile(ui, span(8, 11, area.top(), split), "o", acts);
        let top = split + gap;
        self.score_tile(ui, span(0, 3, top, area.bottom()));
        self.week_tile(ui, span(4, 5, top, area.bottom()));
        self.write_tile(ui, span(6, 7, top, area.bottom()), acts);
        self.range_tile(ui, span(8, 9, top, area.bottom()), acts);
        self.clip_tile(ui, span(10, 11, top, area.bottom()), acts);
    }

    fn hero(&self, ui: &Ui, rect: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink(22.0);
        let Some(song) = &self.song else { return self.hero_empty(ui, inner, acts) };
        let now = song.deck.position_secs();
        let duration = song.deck.duration_secs().max(0.1);
        let recording = song.is_recording();

        // Header: what is playing, and the keys that belong to the song.
        let head_y = inner.top() + 18.0;
        if widgets::round(ui, "hero-expand", pos2(inner.right() - 18.0, head_y), 36.0, &icons::EXPAND, true, tr("展开成全屏演唱")).clicked() {
            acts.push(Act::Stage(true));
        }
        if widgets::round(ui, "hero-lyrics", pos2(inner.right() - 62.0, head_y), 36.0, &icons::TEXT, true, tr("歌词：粘贴、导入、识别、对时间")).clicked() {
            acts.push(Act::Lyrics);
        }
        let mic = widgets::mic_pill(ui, "hero-mic", pos2(inner.right() - 90.0, head_y), 34.0, song.deck.input_device(), self.mic_level, recording);
        if mic.clicked() {
            acts.push(Act::Mic);
        }
        let monitoring = self.settings.monitor && song.deck.input_device().is_some();
        if widgets::round_switch(ui, "hero-monitor", pos2(mic.rect.left() - 26.0, head_y), 34.0, &icons::HEAD, monitoring, true, tr("耳返：在耳机里实时监听自己的声音。请用耳机，扬声器会引起声反馈。音量和混响在控制台里。")).clicked() {
            acts.push(Act::Monitor);
        }
        crate::app::monitor::menu_key(ui, "hero-monitor", pos2(mic.rect.left() - 26.0, head_y), 34.0);
        let guide = self.guide_button(ui, "hero", pos2(mic.rect.left() - 52.0, head_y), song, acts);
        let reserve = self.key_advice(ui, pos2(guide - 10.0, head_y - 6.0), song, acts);
        let title_width = guide - inner.left() - 16.0 - reserve;
        let (title, font) = widgets::fit_title(&painter, song.name(), 19.0, 14.0, title_width);
        let name = painter.text(inner.left_top() + vec2(0.0, -1.0), Align2::LEFT_TOP, title, font, TEXT);
        ui.interact(name, ui.id().with("hero-name"), eframe::egui::Sense::hover()).on_hover_text(song.name());
        // Up to the headphones key.
        let meta = practice::meta_text(&painter, song, Some(clock(duration)), key_label(song.key), status(song), guide - 8.0 - inner.left(), theme::sans(12.5));
        painter.text(inner.left_top() + vec2(0.0, 27.0), Align2::LEFT_TOP, meta, theme::sans(12.5), if song.practising() { ICE } else if recording { PEACH } else { DIM });

        let controls_y = inner.bottom() - 24.0;
        let scrub_y = inner.bottom() - 64.0;
        // The practice strip, when there is one, takes the river's top.
        let strip = practice::strip_room(&painter, song, inner.width(), 38.0);
        // The pronunciation line, when shown, takes a row from the river.
        let lift = if karaoke::reading_shown(song) { 18.0 } else { 0.0 };
        let river = Rect::from_min_max(pos2(rect.left() + 1.0, inner.top() + 56.0 + strip), pos2(rect.right() - 1.0, scrub_y - 62.0 - lift));
        self.river(&painter, river, song, now, 11.0, 2.6, 6.2, || {
            self.practice_river(ui, river, song, now, 2.6, 6.2, "hero", acts);
        });
        let x_of = |t: f64| river.left() + ((t - now + 2.6) / 8.8) as f32 * river.width();
        karaoke::grade_pop(ui, &painter, river, river.top() + 24.0, 19.0, song.live_line.as_ref().filter(|_| recording).map(|(i, line)| (*i, line.score)), song.lyric_view.shown_pop, |i| x_of(song.spans.get(i).map_or(now, |s| s.1)));
        self.practice_strip(ui, Rect::from_min_max(pos2(inner.left(), inner.top() + 50.0), pos2(inner.right(), inner.top() + 50.0 + strip)), 38.0, song, "hero", acts);
        if let Some(notice) = self.sound_notice(ui.ctx()) {
            notice_plate(&painter, pos2(inner.left(), river.top() - 1.0), inner.width(), notice, 12.5);
        } else if let Some(warning) = melody_warning(song) {
            widgets::paragraph(&painter, pos2(inner.left(), river.top() + 2.0), inner.width(), &warning, theme::sans(12.0), WARN);
        } else if !recording && song.take.is_some() && song.take_key != song.key {
            widgets::paragraph(&painter, pos2(inner.left(), river.top() + 2.0), inner.width(), &tf!("现有录音是在「{n}」下唱的；再录一遍会用现在的调。", n = key_label(song.take_key)), theme::sans(12.0), DIM);
        }
        let room = karaoke::toggle_room(&painter, song, 24.0).max(self.lyric_key_room(&painter, song, 24.0));
        let lyric_y = scrub_y - 32.0 - lift;
        if song.has_lyrics() || recording { self.lyric_line(&painter, pos2(inner.center().x, lyric_y), inner.width() - 40.0 - 2.0 * room, 25.0, song, now); }
        if lift > 0.0 {
            // Below the key's row: free to use the whole width.
            karaoke::reading_row(&painter, pos2(inner.center().x, scrub_y - 23.0), inner.width() - 40.0, 14.0, song, now);
        }
        if let Some(on) = karaoke::reading_toggle(ui, "hero", pos2(inner.right(), lyric_y), 24.0, song) {
            acts.push(Act::Reading(on));
        }
        if !song.has_lyrics() && !recording {
            let label = tr("导入或识别歌词");
            let w = widgets::pill_width(&painter, label, false, 30.0);
            if widgets::pill(ui, "lyrics-start", pos2(inner.center().x - w / 2.0, lyric_y), 30.0, None, label, Pill::Frost, true).0.clicked() {
                acts.push(Act::Lyrics);
            }
        } else if song.has_lyrics() {
            self.lyric_key(ui, "hero-lyric-key", pos2(inner.left(), lyric_y), 24.0, song, acts);
            self.lyric_choose(ui, pos2(inner.center().x, lyric_y), inner.width() - 40.0 - 2.0 * room, 25.0, song.line_at(now).or(Some(0)), song, ("hero", 0), acts);
        }

        painter.text(pos2(inner.left(), scrub_y), Align2::LEFT_CENTER, clock(now), theme::sans(11.5), DIM);
        painter.text(pos2(inner.right(), scrub_y), Align2::RIGHT_CENTER, clock(duration), theme::sans(11.5), DIM);
        let line = Rect::from_min_max(pos2(inner.left() + 40.0, scrub_y - 2.0), pos2(inner.right() - 40.0, scrub_y + 2.0));
        self.scrub_marks(&painter, line, song);
        if let Some(fraction) = widgets::scrub(ui, "hero-scrub", line, (now / duration) as f32, !recording) {
            acts.push(Act::Seek(fraction as f64 * duration));
        }

        let info = line_now(song, now);
        // Which line and what to do better in it; where that is too long
        // for one row, what to do better: the score is right under it.
        let at = pos2(inner.left(), controls_y - 13.0);
        let room = practice::transport_left(inner.center().x, 30.0) - 14.0 - at.x;
        let width = |text: &str, font| widgets::text_width(&painter, text, font);
        let label = match &info.hint {
            Some((hint, ink)) if width(info.label, theme::sans(11.5)) + 9.0 + width(hint, theme::bold(11.5)) > room =>
                painter.text(at, Align2::LEFT_CENTER, hint, theme::bold(11.5), *ink),
            hint => {
                let label = painter.text(at, Align2::LEFT_CENTER, info.label, theme::sans(11.5), DIM);
                if let Some((hint, ink)) = hint {
                    painter.text(label.right_center() + vec2(9., 0.), Align2::LEFT_CENTER, hint, theme::bold(11.5), *ink);
                }
                label
            }
        };
        if let Some(advice) = &info.advice {
            let rect = Rect::from_min_max(label.min, pos2(practice::transport_left(inner.center().x, 30.0) - 6., controls_y + 21.));
            ui.interact(rect, ui.id().with("phrase-detail"), eframe::egui::Sense::hover()).on_hover_text(advice);
        }
        let shown = info.score.map_or("—".to_string(), |s| format!("{s:.0}"));
        let number = painter.text(pos2(inner.left(), controls_y + 8.0), Align2::LEFT_CENTER, shown, theme::bold(22.0), if info.score.is_some() { TEXT } else { FAINT });
        let after = info.score.map_or(number.right(), |s| karaoke::grade_badge(&painter, pos2(number.right() + 8.0, controls_y + 9.0), Align2::LEFT_CENTER, Grade::of(s), 11.0).right());
        if let Some(delta) = info.delta {
            let (text, colour) = if song.practising() { practice::delta_text(delta) } else { delta_text(delta) };
            let room = practice::transport_left(inner.center().x, 30.0) - 10.0 - (after + 10.0);
            practice::side_note(&painter, pos2(after + 10.0, controls_y + 10.0), room, &text, 12.0, colour);
        }
        self.transport(ui, "hero", pos2(inner.center().x, controls_y), 30.0, song, acts);
        // Key above tempo, their keys in line.
        let half = self.control_half(&painter);
        self.key_control(ui, "hero", pos2(inner.right(), controls_y - 12.0), Align2::RIGHT_CENTER, song, acts);
        self.tempo_control(ui, "hero", pos2(inner.right() - half - 9.0, controls_y + 13.0), half, song, acts);

    }

    fn hero_empty(&self, ui: &Ui, inner: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        let greeting = match local_now().3 {
            5..=10 => tr("早上好"),
            11..=13 => tr("中午好"),
            14..=17 => tr("下午好"),
            18..=22 => tr("晚上好"),
            _ => tr("夜深了"),
        };
        // The greeting shrinks a little to fit a narrow window; when that is
        // not enough it takes two lines. The line under it wraps.
        let full = tf!("{greeting}，想唱点什么？", greeting = greeting);
        let room = inner.width() - 8.0;
        let one_line = 32.0 * room / widgets::text_width(&painter, &full, theme::serif(32.0)).max(1.0);
        let intro_top = if one_line >= 26.0 {
            let size = one_line.min(32.0);
            painter.text(inner.left_top() + vec2(4.0, 8.0 + (32.0 - size) * 0.5), Align2::LEFT_TOP, &full, theme::serif(size), TEXT);
            inner.top() + 58.0
        } else {
            let lines = split_greeting(&full, greeting);
            let widest = lines.iter().map(|l| widgets::text_width(&painter, l, theme::serif(30.0))).fold(1.0_f32, f32::max);
            let size = (30.0 * room / widest).clamp(22.0, 30.0);
            let mut y = inner.top() + 6.0;
            for line in &lines {
                let shown = widgets::elide(&painter, line, theme::serif(size), room);
                y = painter.text(pos2(inner.left() + 4.0, y), Align2::LEFT_TOP, shown, theme::serif(size), TEXT).bottom() + 2.0;
            }
            y + 10.0
        };
        let y = intro_top + 30.0;
        let paired=ams_core::channel::is_stable() || self.env.blocking_problem().is_some();
        let problem = self.env.blocking_problem().filter(|_|!ams_core::channel::is_stable());
        let label=if paired {tr("导入分轨")} else {tr("导入歌曲")};
        let hint=if paired {tr("分别选择同一起点的独立人声和伴奏，无需分离模型。")} else {tr("也可以把歌曲文件直接拖进窗口。")};
        let (import, width) = widgets::pill(ui, "hero-import", pos2(inner.left() + 4.0, y), 44.0, Some(&icons::PLUS), label, Pill::Solid, self.job.is_none());
        if import.on_hover_text(hint).clicked() {
            acts.push(if paired {Act::PickPair} else {Act::PickSong});
        }
        if widgets::pill(ui, "hero-library", pos2(inner.left() + 16.0 + width, y), 44.0, Some(&icons::LIB), tr("曲库"), Pill::Frost, true).0.clicked() {
            acts.push(Act::Go(Tab::Library));
        }
        if let Some(problem) = problem {
            let top = pos2(inner.left() + 6.0, y + 34.0);
            let height = widgets::paragraph(&painter, top, inner.width() - 12.0, &problem, theme::sans(12.5), WARN);
            if let Some(detail) = self.env.blocking_detail() {
                let hint = tr("（指向这里查看详情）");
                let hint_top = top + vec2(0.0, height + 4.0);
                let hint_rect = painter.text(hint_top, Align2::LEFT_TOP, hint, theme::sans(12.0), FAINT);
                let area = Rect::from_min_max(top, pos2(inner.right(), hint_rect.bottom()));
                ui.interact(area, ui.id().with("hero-problem"), eframe::egui::Sense::hover()).on_hover_text(detail);
            }
            return;
        }
        // The songs opened most recently, ready to sing.
        let recent: Vec<_> = self.library.iter().filter(|i| i.ready).take(((inner.bottom() - y - 80.0) / 46.0).floor().max(0.0) as usize).collect();
        if recent.is_empty() {
            return;
        }
        painter.text(pos2(inner.left() + 6.0, y + 46.0), Align2::LEFT_TOP, tr("最近的歌"), theme::sans(12.5), DIM);
        for (i, item) in recent.into_iter().enumerate() {
            let row = Rect::from_min_size(pos2(inner.left(), y + 70.0 + i as f32 * 46.0), vec2(inner.width(), 42.0));
            let response = widgets::click(ui, row, ("recent", &item.key), true);
            painter.rect_filled(row, 14.0, white(if response.hovered() { 26 } else { 11 }));
            icons::PLAY.fill(&painter, pos2(row.left() + 22.0, row.center().y), 14.0, alpha(TEXT, 0.8));
            painter.text(pos2(row.left() + 44.0, row.center().y), Align2::LEFT_CENTER, widgets::elide(&painter, &item.name, theme::words_of(14.5, &item.name), row.width() - 170.0), theme::words_of(14.5, &item.name), TEXT);
            painter.text(pos2(row.right() - 16.0, row.center().y), Align2::RIGHT_CENTER, if item.has_take { tr("有演唱录音") } else { tr("可以演唱") }, theme::sans(12.0), if item.has_take { PEACH } else { DIM });
            if response.clicked() {
                acts.push(Act::Open(item.root.clone()));
            }
        }
    }

    /// Pitch correction: the modes, the take's pitch before and after, and
    /// what the correction measurably did.
    pub(crate) fn tune_tile(&self, ui: &Ui, rect: Rect, id: &str, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink(22.0);
        let title = painter.text(inner.left_top(), Align2::LEFT_TOP, tr("修音"), theme::bold(18.0), TEXT);
        ui.interact(title, ui.id().with((id, "tune-title")), eframe::egui::Sense::hover()).on_hover_text(tr("仅影响成品，不改动原始录音"));
        let song = self.song.as_ref();
        // Practice and a line sung again leave the take as it is: it stays
        // on show, its keys at rest until the singing stops.
        let take = song.filter(|s| s.take.is_some() && (!s.is_recording() || s.practising() || s.punch_recording()));
        let usable = take.is_some_and(|s| !s.is_recording());

        // The detailed settings, and a mark when they no longer match a preset.
        let label = tr("专业调整");
        let width = widgets::pill_width(&painter, label, true, 28.0);
        let pro = widgets::pill(ui, (id, "pro"), pos2(inner.right() - width, inner.top() + 11.0), 28.0, Some(&icons::SLIDERS), label, Pill::Ghost, usable).0;
        if pro.on_hover_text(tr("音高修正的细节、人声处理链、音轨与母带。")).clicked() {
            acts.push(Act::Pro(true));
        }
        let auto_label = tr("全自动");
        let auto_w = widgets::pill_width(&painter, auto_label, false, 27.0);
        let auto_on = self.settings.tune_mode == "auto";
        let auto = widgets::pill(ui, (id, "auto"), pos2(inner.right() - width - 7.0 - auto_w, inner.top() + 11.0), 27.0,
            None, auto_label, if auto_on { Pill::On } else { Pill::Frost }, usable).0;
        if auto.on_hover_text(tr("逐句对照原唱修音，保留手动编辑。没有可靠旋律时不修。")).clicked() && !auto_on {
            acts.push(Act::Tune("auto"));
        }
        let custom = [(self.settings.tune_mode == "custom", tr("修音：自定义")), (self.settings.studio.voice == "custom", tr("人声：自定义"))];
        let marks: Vec<&str> = custom.iter().filter(|c| c.0).map(|c| c.1).collect();
        if take.is_some() && !marks.is_empty() {
            let room = inner.right() - width - auto_w - 17.0 - (title.right() + 10.0);
            let full = marks.join(" · ");
            let font = theme::sans(11.5);
            let short = tr("自定义");
            let label = if widgets::text_width(&painter, &full, font.clone()) <= room { &full }
                else if widgets::text_width(&painter, short, font.clone()) <= room { short }
                else { "•" };
            if room >= 7.0 {
                let badge = painter.text(pos2(title.right() + 10.0, title.center().y), Align2::LEFT_CENTER, label, font, PEACH);
                ui.interact(badge, ui.id().with((id,"custom-info")), eframe::egui::Sense::hover()).on_hover_text(full);
            } else {
                ui.interact(title, ui.id().with((id,"custom-info")), eframe::egui::Sense::hover()).on_hover_text(full);
            }
        }

        // Four modes in a row; narrower keys when the names are long.
        let modes = TUNE_MODES.map(|(key, label, hint)| (key, tr(label), tr(hint)));
        let wide: f32 = modes.iter().map(|m| widgets::pill_width(&painter, m.1, false, 30.0) + 7.0).sum::<f32>() - 7.0;
        let (height, gap) = if wide <= inner.width() { (30.0, 7.0) } else { (26.0, 4.0) };
        let mut x = inner.left();
        for (key, label, hint) in modes {
            let on = take.is_some() && self.settings.tune_mode == key;
            let (response, width) = widgets::pill(ui, (id, "tune", key), pos2(x, inner.top() + 50.0), height, None, label, if on { Pill::On } else { Pill::Frost }, usable);
            if response.on_hover_text(hint).clicked() && !on {
                acts.push(Act::Tune(key));
            }
            x += width + gap;
        }

        // What was done, in words. They get the room they need (some
        // languages need five lines where Chinese needs two); the curves
        // above give way, down to a strip.
        let summary = match take {
            None => tr("还没有演唱录音。").to_string(),
            Some(song) if song.work.extra_solo.is_some() => format!("{} · {}\n{}",tr("独听此轨"),song.work.extra_solo.unwrap()+3,tr("另一轨已静音，导出也只保留独听轨。")),
            Some(song) => match song.solo_vocal {
                Some(voice) => format!("{} · {}\n{}", if voice { tr("独听人声") } else { tr("独听伴奏") },
                    tr("另一轨已静音，导出也只保留独听轨。"), tune_summary(song, &self.settings)),
                None => tune_summary(song, &self.settings),
            },
        };
        let needed = widgets::wrap(&painter, &summary, theme::sans(12.5), DIM, inner.width()).size().y;
        let words = needed.clamp(44.0, (inner.height() - 78.0 - 52.0 - 60.0).max(44.0));
        let well = Rect::from_min_max(pos2(inner.left(), inner.top() + 78.0), pos2(inner.right(), inner.bottom() - 52.0 - words));
        theme::well(&painter, well, 16.0);
        match take {
            None => {}
            Some(song) => {
                let now = song.deck.position_secs();
                let from = (now - 3.0).max(0.0);
                let key = song.take_key as f32;
                river::curves(&painter, well.shrink(4.0), &song.notes, key, &song.take_points, &song.tuned_points, from, from + 10.0, (song.range.0 + key, song.range.1 + key));
                let legend = pos2(well.left() + 12.0, well.bottom() - 13.0);
                painter.line_segment([legend, legend + vec2(16.0, 0.0)], Stroke::new(1.6_f32, alpha(ICE, 0.7)));
                let sung = painter.text(legend + vec2(22.0, 0.0), Align2::LEFT_CENTER, tr("录音音高"), theme::sans(11.0), DIM);
                if song.tuned.is_some() {
                    let at = pos2(sung.right() + 14.0, legend.y);
                    painter.line_segment([at, at + vec2(16.0, 0.0)], Stroke::new(1.8_f32, PEACH));
                    painter.text(at + vec2(22.0, 0.0), Align2::LEFT_CENTER, tr("修音后"), theme::sans(11.0), DIM);
                }
                painter.text(pos2(well.right() - 12.0, well.bottom() - 13.0), Align2::RIGHT_CENTER, format!("{} – {}", clock(from), clock(from + 10.0)), theme::sans(11.0), FAINT);
            }
        }
        widgets::fit_paragraph(&painter, Rect::from_min_max(pos2(inner.left(), inner.bottom() - 42.0 - words), pos2(inner.right(), inner.bottom() - 42.0)), &summary, 12.5, 10.5, DIM);

        let y = inner.bottom() - 19.0;
        let previewing = song.map_or(false, |s| s.preview.is_some());
        let pending = song.map_or(false, |s| s.preview_pending());
        let (icon, text) = if pending {
            (&icons::STOP, tr("正在生成…"))
        } else if previewing {
            (&icons::STOP, tr("停止试听"))
        } else {
            (&icons::HEAD, tr("试听成品"))
        };
        let (preview, width) = widgets::pill(ui, (id, "preview"), pos2(inner.left(), y), 38.0, Some(icon), text, Pill::Frost, usable);
        if preview.clicked() {
            acts.push(Act::Preview);
        }
        if self.tab != Tab::Tune {
            // A ghost key has no fill, so its text may run a little into the
            // card's padding; when even that is too narrow it becomes a round key.
            let label = tr("导出与对齐");
            let left = inner.left() + width + 8.0;
            let text_end = left + widgets::pill_width(&painter, label, true, 38.0) - 38.0 * 0.45;
            let go = if text_end <= inner.right() + 8.0 {
                widgets::pill(ui, (id, "to-tune"), pos2(left, y), 38.0, Some(&icons::SHARE), label, Pill::Ghost, true).0
            } else {
                widgets::round(ui, (id, "to-tune"), pos2(inner.right() - 19.0, y), 38.0, &icons::SHARE, true, label)
            };
            if go.clicked() {
                acts.push(Act::Go(Tab::Tune));
            }
        }
    }

    pub(crate) fn score_tile(&self, ui: &Ui, rect: Rect) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink(22.0);
        let song = self.song.as_ref();
        let singing = song.is_some_and(Song::singing_take);
        let score = song.and_then(shown_score);
        if let Some(ms) = score.and_then(|s| s.delay_ms) {
            ui.interact(rect, ui.id().with("shared-delay"), eframe::egui::Sense::hover())
                .on_hover_text(tf!("每一句都错开约 {ms} 毫秒，像是设备延迟，没有扣分。可以在控制台里对齐。", ms = format!("{ms:+.0}")));
        }
        painter.text(inner.left_top(), Align2::LEFT_TOP, tr("本次录音"), theme::bold(16.0), TEXT);
        if let Some(score) = score {
            painter.text(inner.right_top() + vec2(0.0, 3.0), Align2::RIGHT_TOP, tf!("对照了 {compared_secs} 秒旋律", compared_secs = format!("{:.0}", score.compared_secs)), theme::sans(11.5), FAINT);
        }
        let body = Rect::from_min_max(pos2(inner.left(), inner.top() + 34.0), inner.max);
        let total = score.and_then(|s| s.total);
        // A few lines are no take of the song: no grade for them.
        let part = !singing && score.is_some_and(Score::of_a_part);
        let caption = match (score, total) {
            (Some(_), Some(_)) if singing => tr("唱到这里").to_string(),
            (Some(_), Some(_)) if part => tr("歌曲的一部分 · 满分 100").to_string(),
            (Some(_), Some(_)) => tr("总分 · 满分 100").to_string(),
            (Some(_), None) if singing => String::new(),
            (Some(score), None) => tf!("旋律只有 {compared_secs} 秒，不够评分", compared_secs = format!("{:.1}", score.compared_secs)),
            (None, _) => String::new(),
        };
        // While a take is sung the one before it is the one still stored.
        let stored = song.filter(|_| singing).and_then(|s| s.score.as_ref()).and_then(|s| Some((s.total?, true, s.of_a_part())));
        let before = stored.or_else(|| song.and_then(|s| s.previous.as_ref()).and_then(|p| Some((p.total?, p.comparable(), p.part))));
        let before = before.map(|(previous, comparable, part)| {
            let total = format!("{previous:.0}");
            match (comparable, part) {
                (true, true) => tf!("上一遍 {previous}（歌曲的一部分）", previous = total),
                (true, false) => tf!("上一遍 {previous}", previous = total),
                (false, _) => tf!("上一遍 {previous}（旧评分方式）", previous = total),
            }
        });
        // The caption and the previous total wrap within the column left of
        // the five bars, clear of the card's rounded bottom. Where they need
        // more lines the number moves up.
        let bars_left = body.left() + (body.width() * 0.36).max(118.0);
        let column = bars_left - body.left() - 14.0;
        let bottom = inner.bottom() - 4.0;
        let said: Vec<_> = [(Some(caption), DIM), (before, FAINT)].into_iter()
            .filter_map(|(text, colour)| Some(widgets::wrap(&painter, &text.filter(|t| !t.is_empty())?, theme::sans(11.5), colour, column))).collect();
        let below: f32 = said.iter().map(|galley| galley.size().y + 3.0).sum();
        let centre_y = body.center().y.min(bottom - below - 19.0);
        match total {
            Some(total) => {
                let number = painter.text(pos2(body.left(), centre_y - 8.0), Align2::LEFT_CENTER, format!("{total:.0}"), theme::bold(50.0), TEXT);
                if !part { karaoke::take_grade(&painter, number, Grade::of(total), body.left() + (body.width() * 0.36).max(118.0) - 10.0); }
            }
            None => {
                painter.text(pos2(body.left() + 2.0, centre_y - 8.0), Align2::LEFT_CENTER, "– –", theme::sans(34.0), FAINT);
            }
        };
        let mut y = centre_y + 22.0;
        for galley in said {
            let height = galley.size().y + 3.0;
            painter.galley(pos2(body.left() + 2.0, y), galley, DIM);
            y += height;
        }
        five(&painter, Rect::from_min_max(pos2(bars_left, body.top()), body.max), score);
    }

    fn week_tile(&self, ui: &Ui, rect: Rect) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink(22.0);
        // One line, a little smaller if need be, or two lines.
        let name = tr("近七日练习");
        let room = inner.width() + 6.0;
        let title_bottom = if widgets::text_width(&painter, name, theme::bold(14.0)) <= room {
            let (title, font) = widgets::fit_title(&painter, name, 16.0, 14.0, room);
            painter.text(inner.left_top() + vec2(0.0, (16.0 - font.size) * 0.6), Align2::LEFT_TOP, title, font, TEXT);
            inner.top() + 22.0
        } else {
            let galley = widgets::wrap(&painter, name, theme::bold(14.0), TEXT, room);
            let height = galley.size().y;
            painter.galley(inner.left_top(), galley, TEXT);
            inner.top() + height
        };
        let week = self.stats.week(self.today);
        let secs: f64 = week.iter().map(|(_, d)| d.secs).sum();
        let takes: u32 = week.iter().map(|(_, d)| d.takes).sum();
        let summary = if takes == 0 { tr("暂无录音").to_string() } else { tf!("{n} 分钟 · {takes} 遍", n = format!("{:.0}", (secs / 60.0).max(1.0)), takes = takes) };
        let galley = widgets::wrap(&painter, &summary, theme::sans(12.0), DIM, inner.width());
        let summary_height = galley.size().y;
        painter.galley(pos2(inner.left(), inner.bottom() - summary_height), galley, DIM);
        let bars = Rect::from_min_max(pos2(inner.left(), title_bottom + 14.0), pos2(inner.right(), inner.bottom() - summary_height - 32.0));
        // Scale: the busiest day, but at least ten minutes, so that one
        // short take does not fill the chart.
        let top = week.iter().map(|(_, d)| d.secs).fold(600.0, f64::max);
        let step = bars.width() / 7.0;
        for (i, (weekday, day)) in week.iter().enumerate() {
            let x = bars.left() + step * (i as f32 + 0.5);
            let width = (step * 0.42).clamp(5.0, 14.0);
            let track = Rect::from_min_max(pos2(x - width / 2.0, bars.top()), pos2(x + width / 2.0, bars.bottom()));
            painter.rect_filled(track, width / 2.0, white(14));
            if day.secs > 0.0 {
                let height = (bars.height() * (day.secs / top) as f32).max(width);
                painter.rect_filled(Rect::from_min_max(pos2(track.left(), track.bottom() - height), track.max), width / 2.0, if i == 6 { PEACH } else { ICE });
            }
            let name = [tr("一"), tr("二"), tr("三"), tr("四"), tr("五"), tr("六"), tr("日")][*weekday];
            painter.text(pos2(x, bars.bottom() + 12.0), Align2::CENTER_CENTER, name, theme::sans(11.0), if i == 6 { TEXT } else { FAINT });
        }
    }

    fn write_tile(&self, ui: &Ui, rect: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        let paired=ams_core::channel::is_stable();
        let response = widgets::click(ui, rect, "write-tile", true);
        theme::glass_tint(&painter, rect, 26.0, white(if response.hovered() { 30 } else { 20 }));
        let inner = rect.shrink(22.0);
        if paired {
            // The import label can span two lines. Reserve its measured
            // height before placing the track descriptions.
            let name=tr("导入分轨");
            let size=if widgets::text_width(&painter,name,theme::bold(16.))<=inner.width(){16.}else{13.};
            let heading=widgets::wrap(&painter,name,theme::bold(size),TEXT,inner.width());
            let top=inner.top()+heading.size().y+14.;
            painter.galley(inner.left_top(),heading,TEXT);
            let detail=widgets::wrap(&painter,tr("原唱与伴奏"),theme::sans(12.5),ICE,inner.width());
            painter.galley(pos2(inner.left(),top),detail,ICE);
            if response.clicked(){acts.push(Act::PickPair);}
            return;
        }
        let (title, font) = widgets::fit_title(&painter, tr("作曲"), 16.0, 13.0, inner.width() - 26.0);
        painter.text(inner.left_top() + vec2(0.0, (16.0 - font.size) * 0.6), Align2::LEFT_TOP, title, font, TEXT);
        icons::PEN.stroke(&painter, pos2(inner.right() - 10.0, inner.top() + 11.0), 20.0, alpha(TEXT, 0.6), 1.5);
        let w = &self.writer;
        let (ok, state) = if !w.setup.ready() {
            (false, tr("组件未安装"))
        } else if w.running() {
            (true, tr("正在生成音乐…"))
        } else if w.cannot_write() {
            (false, tr("引擎不可用"))
        } else {
            (true, tr("作曲引擎就绪"))
        };
        let colour = if ok { ICE } else { WARN };
        // The state wraps when the tile is narrow; the dot sits on its first line.
        let status = widgets::wrap(&painter, state, theme::sans(12.5), colour, inner.width() - 14.0);
        let status_top = inner.top() + 36.0;
        let first_row = status.size().y / status.rows.len().max(1) as f32;
        painter.circle_filled(pos2(inner.left() + 4.0, status_top + first_row / 2.0), 3.5, colour);
        painter.galley(pos2(inner.left() + 14.0, status_top), status, colour);
        if response.clicked() {
            acts.push(Act::Go(Tab::Write));
        }
    }

    fn clip_tile(&self, ui: &Ui, rect: Rect, acts: &mut Vec<Act>) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink(22.0);
        painter.text(inner.left_top(), Align2::LEFT_TOP, widgets::elide(&painter, tr("采音"), theme::bold(16.0), inner.width() - 30.0), theme::bold(16.0), TEXT);
        icons::CUT.stroke(&painter, pos2(inner.right() - 10.0, inner.top() + 11.0), 20.0, alpha(TEXT, 0.6), 1.5);
        let y = inner.bottom() - 19.0;
        // The key with its words where they fit, the icon alone where not.
        let pick = tr("选择文件");
        let picked = if widgets::pill_width(&painter, pick, true, 38.0) <= inner.width() + 8.0 {
            widgets::pill(ui, "clip-tile-pick", pos2(inner.left(), y), 38.0, Some(&icons::FOLDER), pick, Pill::Frost, true).0.clicked()
        } else {
            // The words beside the round key, on two lines if need be.
            let key = widgets::round(ui, "clip-tile-pick", pos2(inner.left() + 19.0, y), 38.0, &icons::FOLDER, true, pick);
            let width = inner.right() + 8.0 - (inner.left() + 48.0);
            let size = widgets::wrap(&painter, pick, theme::sans(13.0), DIM, width).size();
            let words = Rect::from_min_size(pos2(inner.left() + 48.0, y - size.y / 2.0), size);
            let pressed = widgets::click(ui, words, "clip-tile-pick-words", true);
            let colour = if pressed.hovered() || key.hovered() { TEXT } else { DIM };
            painter.galley(words.min, widgets::wrap(&painter, pick, theme::sans(13.0), colour, width), colour);
            key.clicked() || pressed.clicked()
        };
        if picked {
            acts.push(Act::PickClip);
        }
    }

    /// The river tile opened to the whole window.
    pub(crate) fn stage_view(&mut self, ui: &mut Ui, full: Rect, acts: &mut Vec<Act>) {
        let ui = &*ui;
        let Some(song) = &self.song else { return };
        let painter = ui.painter().clone();
        let now = song.deck.position_secs();
        let duration = song.deck.duration_secs().max(0.1);
        let recording = song.is_recording();

        // Top, on the window's title row: back, what is playing, and the
        // song's keys, left of the window buttons.
        let y = full.top() + crate::chrome::TITLE_CENTER;
        crate::chrome::title_area(ui, Rect::from_min_max(full.min, pos2(full.right(), full.top() + crate::chrome::TITLE_HEIGHT)));
        let reserved = crate::chrome::reserved_width();
        let right = full.right() - if reserved > 0.0 { reserved + 12.0 } else { 27.0 };
        let right = if ams_core::channel::offline_trial() {
            right - crate::write::ace_music_link(ui, pos2(right - 6., y), right) - 25.
        } else { right };
        if widgets::round(ui, "stage-collapse", pos2(full.left() + 46.0, y), 38.0, &icons::COLLAPSE, true, tr("收起（Esc）")).clicked() {
            acts.push(Act::Stage(false));
        }
        if widgets::round(ui, "stage-settings", pos2(right - 19.0, y), 38.0, &icons::CONSOLE, true, tr("控制台：音量与对齐")).clicked() {
            acts.push(Act::Settings);
        }
        if widgets::round(ui, "stage-take", pos2(right - 65.0, y), 38.0, &icons::FOLDER, !recording, tr("导入一段已经录好的人声，代替现场录音")).clicked() {
            acts.push(Act::ImportTake);
        }
        if widgets::round(ui, "stage-lyrics", pos2(right - 111.0, y), 38.0, &icons::TEXT, true, tr("歌词：粘贴、导入、识别、对时间")).clicked() {
            acts.push(Act::Lyrics);
        }
        let mic = widgets::mic_pill(ui, "stage-mic", pos2(right - 141.0, y), 36.0, song.deck.input_device(), self.mic_level, recording);
        if mic.clicked() {
            acts.push(Act::Mic);
        }
        let monitoring = self.settings.monitor && song.deck.input_device().is_some();
        if widgets::round_switch(ui, "stage-monitor", pos2(mic.rect.left() - 27.0, y), 36.0, &icons::HEAD, monitoring, true, tr("耳返：在耳机里实时监听自己的声音。请用耳机，扬声器会引起声反馈。音量和混响在控制台里。")).clicked() {
            acts.push(Act::Monitor);
        }
        crate::app::monitor::menu_key(ui, "stage-monitor", pos2(mic.rect.left() - 27.0, y), 36.0);
        let guide = self.guide_button(ui, "stage", pos2(mic.rect.left() - 55.0, y), song, acts);
        let title = widgets::elide(&painter, song.name(), theme::bold(18.0), guide - full.left() - 110.0);
        painter.text(pos2(full.left() + 80.0, y - 10.0), Align2::LEFT_CENTER, title, theme::bold(18.0), TEXT);
        let meta = practice::meta_text(&painter, song, None, key_label(song.key), status(song), guide - full.left() - 88.0, theme::sans(12.5));
        painter.text(pos2(full.left() + 80.0, y + 12.0), Align2::LEFT_CENTER, meta, theme::sans(12.5), if song.practising() { ICE } else if recording { PEACH } else { DIM });

        // The bottom band is laid out first; the river takes what is left.
        let base = full.bottom() - 30.0;
        let band_top = base - 158.0;
        let lyric_height = 150.0;
        let strip = practice::strip_room(&painter, song, full.width() - 60.0, 44.0);
        let river = Rect::from_min_max(pos2(full.left(), full.top() + 68.0 + strip), pos2(full.right(), band_top - lyric_height - 6.0));
        self.river(&painter, river, song, now, 16.0, 3.0, 7.0, || {
            self.practice_river(ui, river, song, now, 3.0, 7.0, "stage", acts);
        });
        self.practice_strip(ui, Rect::from_min_max(pos2(full.left() + 30.0, full.top() + 64.0), pos2(full.right() - 30.0, full.top() + 64.0 + strip)), 44.0, song, "stage", acts);
        if let Some(notice) = self.sound_notice(ui.ctx()) {
            notice_plate(&painter, pos2(full.left() + 30.0, river.top()), full.width() - 60.0, notice, 13.5);
        } else if let Some(warning) = melody_warning(song) {
            widgets::paragraph(&painter, pos2(full.left() + 30.0, river.top()), full.width() - 60.0, &warning, theme::sans(12.5), WARN);
        } else if !recording && song.take.is_some() && song.take_key != song.key {
            widgets::paragraph(&painter, pos2(full.left() + 30.0, river.top()), full.width() - 60.0, &tf!("现有录音是在「{n}」下唱的；再录一遍会用现在的调。", n = key_label(song.take_key)), theme::sans(12.5), DIM);
        }

        // Lyrics: the line before, the line being sung, the line after.
        let cx = full.center().x;
        let lyric_y = river.bottom() + 6.0 + lyric_height / 2.0;
        let has_lyrics = song.dir.project.lyrics.as_ref().map_or(false, |l| !l.lines.is_empty());
        // With the pronunciation line the four rows move closer together.
        let reading = karaoke::reading_shown(song);
        let (above, sung, below) = if reading { (-60.0, -16.0, 60.0) } else { (-50.0, 0.0, 52.0) };
        if has_lyrics {
            let current = song.line_at(now);
            let text = |offset: isize| current.and_then(|c| song.spans.get((c as isize + offset).max(0) as usize).filter(|_| c as isize + offset >= 0)).map_or("", |s| s.2.as_str());
            painter.text(pos2(cx, lyric_y + above), Align2::CENTER_CENTER, text(-1), theme::sans(15.0), alpha(TEXT, 0.34));
            let next = if current.is_some() { text(1) } else { song.spans.get(1).map_or("", |s| s.2.as_str()) };
            painter.text(pos2(cx, lyric_y + below), Align2::CENTER_CENTER, next, theme::sans(if reading { 15.0 } else { 17.0 }), alpha(TEXT, 0.46));
            // Each of the three lines loops when clicked.
            let width = full.width() - 120.0;
            self.lyric_choose(ui, pos2(cx, lyric_y + above), width, 15.0, current.and_then(|c| c.checked_sub(1)), song, ("stage", -1), acts);
            self.lyric_choose(ui, pos2(cx, lyric_y + below), width, if reading { 15.0 } else { 17.0 }, Some(current.map_or(1, |c| c + 1)), song, ("stage", 1), acts);
        }
        let room = karaoke::toggle_room(&painter, song, 28.0).max(self.lyric_key_room(&painter, song, 28.0));
        self.lyric_key(ui, "stage-lyric-key", pos2(full.left() + 30.0, lyric_y + sung), 28.0, song, acts);
        self.lyric_line(&painter, pos2(cx, lyric_y + sung), full.width() - 120.0 - 2.0 * room, if reading { 42.0 } else { 46.0 }, song, now);
        if reading {
            karaoke::reading_row(&painter, pos2(cx, lyric_y + 25.0), full.width() - 120.0, 17.0, song, now);
        }
        if let Some(on) = karaoke::reading_toggle(ui, "stage", pos2(full.right() - 30.0, lyric_y + sung), 28.0, song) {
            acts.push(Act::Reading(on));
        }
        let x_of = |t: f64| river.left() + ((t - now + 3.0) / 10.0) as f32 * river.width();
        karaoke::grade_pop(ui, &painter, river, river.top() + 30.0, 26.0, song.live_line.as_ref().filter(|_| recording).map(|(i, line)| (*i, line.score)), song.lyric_view.shown_pop, |i| x_of(song.spans.get(i).map_or(now, |s| s.1)));
        self.lyric_choose(ui, pos2(cx, lyric_y + sung), full.width() - 120.0 - 2.0 * room, if reading { 42.0 } else { 46.0 }, song.line_at(now).or(Some(0)), song, ("stage", 0), acts);

        // Left card: the line that was just sung.
        let left = Rect::from_min_max(pos2(full.left() + 30.0, band_top), pos2(full.left() + 290.0, base));
        theme::glass(&painter, left, 22.0);
        let info = line_now(song, now);
        let inner = left.shrink(20.0);
        painter.text(inner.left_top(), Align2::LEFT_TOP, info.label, theme::sans(12.5), DIM);
        let shown = info.score.map_or("—".to_string(), |s| format!("{s:.0}"));
        let number = painter.text(inner.left_top() + vec2(0.0, 24.0), Align2::LEFT_TOP, shown, theme::bold(46.0), if info.score.is_some() { TEXT } else { FAINT });
        // The grade beside the score, above what changed.
        if let Some(s) = info.score {
            karaoke::grade_badge(&painter, pos2(number.right() + 12.0, number.top() + 19.0), Align2::LEFT_CENTER, Grade::of(s), 13.0);
        }
        if let Some(delta) = info.delta {
            let (text, colour) = if song.practising() { practice::delta_text(delta) } else { delta_text(delta) };
            practice::side_note(&painter, pos2(number.right() + 12.0, number.bottom() - 16.0), inner.right() - number.right() - 12.0, &text, 12.5, colour);
        }
        if let Some(advice) = &info.advice {
            widgets::paragraph(&painter, pos2(inner.left(), inner.bottom() - 34.0), inner.width(), advice, theme::sans(12.0), DIM);
        }

        // Right card: the five dimensions of the whole take.
        let right = Rect::from_min_max(pos2(full.right() - 330.0, band_top), pos2(full.right() - 30.0, base));
        theme::glass(&painter, right, 22.0);
        let inner = right.shrink(20.0);
        let score = shown_score(song);
        let part = !song.singing_take() && score.is_some_and(Score::of_a_part);
        // Practice and a line sung again leave the take as it is.
        let card_title = if (song.practising() || song.practice.punch.is_some()) && score.is_some() {
            tr("现有录音")
        } else if song.singing_take() {
            tr("唱到这里")
        } else if part {
            tr("歌曲的一部分")
        } else {
            tr("本次录音")
        };
        // A long title wraps beside the total and the rows move down; one
        // that would need three lines there gets the width to itself.
        let total = score.and_then(|s| s.total).map(|total| tf!("总分 {total}", total = format!("{:.0}", total)));
        let total_w = total.as_ref().map_or(0.0, |t| widgets::text_width(&painter, t, theme::bold(16.0)) + 49.0);
        let line = painter.layout_no_wrap("A".into(), theme::sans(12.5), DIM).size().y;
        let mut title = widgets::wrap(&painter, card_title, theme::sans(12.5), DIM, (inner.width() - total_w).max(60.0));
        if title.size().y > line * 2.0 + 1.0 {
            title = widgets::wrap(&painter, card_title, theme::sans(12.5), DIM, inner.width());
        } else if let (Some(total), Some(points)) = (total, score.and_then(|s| s.total)) {
            let total_text = painter.text(inner.right_top() - vec2(0.0, 4.0), Align2::RIGHT_TOP, total, theme::bold(16.0), TEXT);
            if !part { karaoke::grade_badge(&painter, pos2(total_text.left() - 8.0, total_text.center().y), Align2::RIGHT_CENTER, Grade::of(points), 11.0); }
        }
        let below = (title.size().y - 18.0).max(0.0);
        painter.galley(inner.left_top(), title, DIM);
        five(&painter, Rect::from_min_max(pos2(inner.left(), inner.top() + 26.0 + below), inner.max), score);

        // Centre: position, transport, key. Kept low, close to the hands.
        // Room for the two times either side of the line.
        let span = (right.left() - left.right() - 140.0).min(560.0);
        let scrub_y = band_top + 16.0;
        painter.text(pos2(cx - span / 2.0 - 12.0, scrub_y), Align2::RIGHT_CENTER, clock(now), theme::sans(12.0), DIM);
        painter.text(pos2(cx + span / 2.0 + 12.0, scrub_y), Align2::LEFT_CENTER, clock(duration), theme::sans(12.0), DIM);
        let line = Rect::from_min_max(pos2(cx - span / 2.0, scrub_y - 2.0), pos2(cx + span / 2.0, scrub_y + 2.0));
        self.scrub_marks(&painter, line, song);
        if let Some(fraction) = widgets::scrub(ui, "stage-scrub", line, (now / duration) as f32, !recording) {
            acts.push(Act::Seek(fraction as f64 * duration));
        }
        self.transport(ui, "stage", pos2(cx, band_top + 76.0), 44.0, song, acts);
        // Key and tempo side by side.
        let half = self.control_half(&painter);
        self.key_control(ui, "stage", pos2(cx - half - 30.0, base - 12.0), Align2::CENTER_CENTER, song, acts);
        self.tempo_control(ui, "stage", pos2(cx + half + 30.0, base - 12.0), half, song, acts);
        let _ = BAD;
    }
}

pub(crate) const PITCH_CLASSES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/// A key in the interface language: "A 小调".
pub(crate) fn scale_name(scale: ams_sing::session::Scale) -> String {
    let note = PITCH_CLASSES[scale.root as usize % 12];
    match scale.kind {
        ams_sing::session::ScaleKind::Major => tf!("{note} 大调", note = note),
        ams_sing::session::ScaleKind::Minor => tf!("{note} 小调", note = note),
        ams_sing::session::ScaleKind::Pentatonic => tf!("{note} 五声音阶", note = note),
    }
}

/// More lines than this are counted instead of listed.
const LISTED: usize = 4;

/// What the correction took the take for, where that is not plainly the
/// original's melody in the song's key: moved lines and lines left on the
/// singer's own notes sound different from what one would expect.
fn found_words(found: &Found) -> Option<String> {
    let by = |n: i32| format!("{}{}", if n > 0 { "+" } else { "−" }, n.abs());
    let list = |lines: Vec<String>| lines.join(tr("、"));
    let mut said = Vec::new();
    let moved = found.moved();
    if let Some(n) = found.moved_whole() {
        said.push(tf!("你整首都唱在另一个调上（相差半音数：{by}），已整体移到原唱的音高。", by = by(n)));
    } else if moved.len() > LISTED {
        said.push(tf!("整句移到原唱音高的句子：{n} 句。", n = moved.len()));
    } else if !moved.is_empty() {
        said.push(tf!("整句移到原唱音高的句子（括号内是相差的半音数）：{list}。", list = list(moved.iter().map(|(at, n)| format!("{} ({})", clock(*at), by(*n))).collect())));
    }
    let own = found.own_lines();
    if own.len() > LISTED {
        said.push(tf!("没有唱原唱旋律（例如唱了和声）、保留你自己的音的句子：{n} 句。", n = own.len()));
    } else if !own.is_empty() {
        said.push(tf!("没有唱原唱旋律（例如唱了和声）、保留你自己的音的句子：{list}。", list = list(own.iter().map(|at| clock(*at)).collect())));
    }
    if let Some(n) = found.own_key {
        said.push(tf!("你的演唱似乎采用了另一个调（与歌曲相差半音数：{by}），已按你的调修音。", by = by(n)));
    } else if found.heard {
        said.push(tr("调是从歌曲里听出来的；你若换了调唱，不一定能认出来。").to_string());
    }
    (!said.is_empty()).then(|| said.join(lang::sentence_gap()))
}

/// One or two sentences on what the current correction did, from measurement.
pub(crate) fn tune_summary(song: &Song, settings: &crate::env::Settings) -> String {
    let Some(tuned) = &song.tuned else {
        if settings.tune_spec().is_some() {
            return if song.building() { tr("正在生成成品…") } else { tr("成品生成失败。") }.to_string();
        }
        return if !settings.studio.chain.any() { tr("原声：不修音，也不加效果，只把人声和伴奏的音量对齐。") } else { tr("不校正音高。仍应用人声处理，可在「专业调整」中停用。") }.to_string();
    };
    if settings.tune_spec().is_none() {
        // Only what was changed by hand in the note editor.
        return tf!("自动修音已关闭：仅调整手动修改的 {n} 个音，其余保持原始演唱。", n = song.edits.len());
    }
    if settings.tune_spec().is_some_and(|s| s.target == ams_sing::session::TuneTarget::AutoMelody) && !tuned.followed_melody {
        return tr("没有可靠的原唱旋律，已跳过自动修音。").to_string();
    }
    let melody = tuned.followed_melody;
    // Nearest semitone by choice, or because nothing of the song was heard.
    let chose_chromatic = settings.tune_mode == "custom" && settings.studio.target == "chromatic";
    let what = match &tuned.report {
        Some(r) if r.corrected_secs > 0.0 => {
            let (secs, cents) = (format!("{:.1}", r.corrected_secs), format!("{:.0}", r.mean_correction_cents));
            let mut text = if melody {
                tf!("按原唱旋律修正了 {secs} 秒，平均 {cents} 音分。", secs = secs, cents = cents)
            } else if let Some(scale) = tuned.scale {
                tf!("按 {key} 的音阶修正了 {secs} 秒，平均 {cents} 音分。", key = scale_name(scale), secs = secs, cents = cents)
            } else if chose_chromatic {
                tf!("按最近的半音修正了 {secs} 秒，平均 {cents} 音分。", secs = secs, cents = cents)
            } else if let Some(key) = tuned.found.key {
                tf!("原唱旋律太少，改按 {key} 的音修正了 {secs} 秒，平均 {cents} 音分。", key = scale_name(key), secs = secs, cents = cents)
            } else {
                tf!("按最近的半音修正了 {secs} 秒，平均 {cents} 音分（这首歌的旋律太少，无法按原唱修）。", secs = secs, cents = cents)
            };
            if r.skipped_secs >= 0.5 {
                text.push_str(lang::sentence_gap());
                text.push_str(&tf!("另有 {secs} 秒因偏差过大而未校正。", secs = format!("{:.1}", r.skipped_secs)));
            }
            text
        }
        Some(_) => tr("没有需要修正的地方。").to_string(),
        None if melody => tr("按原唱旋律修音。").to_string(),
        None if tuned.scale.is_some() => tf!("按 {key} 的音阶修音。", key = scale_name(tuned.scale.unwrap())),
        None if chose_chromatic => tr("按最近的半音修音。").to_string(),
        None if tuned.found.key.is_some() => tf!("原唱旋律太少，改按 {key} 的音修音。", key = scale_name(tuned.found.key.unwrap())),
        None => tr("按最近的半音修音（这首歌的旋律太少）。").to_string(),
    };
    let what = match found_words(&tuned.found) {
        Some(found) if !chose_chromatic => format!("{what}{}{found}", lang::sentence_gap()),
        _ => what,
    };
    let what = if song.edits.is_empty() { what } else { format!("{what}{}{}", lang::sentence_gap(), tf!("其中 {n} 个音是手动改的。", n = song.edits.len())) };
    match (song.score.as_ref(), song.tuned_pitch_score) {
        (Some(score), Some(after)) if after < score.pitch - 1.0 => format!("{what}{}{}", lang::sentence_gap(), tf!("实测音准 {before} → {after}，反而下降了，建议改用「原声」或换一种模式。", before = format!("{:.0}", score.pitch), after = format!("{:.0}", after))),
        _ if tuned.error_cents.is_some() => {
            let (before,after) = tuned.error_cents.unwrap();
            format!("{what}{}{}", lang::sentence_gap(), tf!("有声段音高偏差中位数 {a} → {b} 音分。", a = format!("{before:.0}"), b = format!("{after:.0}")))
        }
        (Some(score), Some(after)) => format!("{what}{}{}", lang::sentence_gap(), tf!("实测音准 {before} → {after}。", before = format!("{:.0}", score.pitch), after = format!("{:.0}", after))),
        _ => what,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::{fill, Lang};
    use ams_sing::session::Line;

    #[test]
    fn what_is_said_under_the_total_fits_in_every_language() {
        let ctx = eframe::egui::Context::default();
        for lang in Lang::ALL {
            theme::setup(&ctx, lang);
            let _ = ctx.run(Default::default(), |_| {});
            let _ = ctx.run(Default::default(), |ctx| {
                let painter = ctx.debug_painter();
                // The card in the smallest window, 1120 by 720: 104 beside
                // the bars, 109 under its title and the number.
                for caption in ["总分 · 满分 100", "歌曲的一部分 · 满分 100"] {
                    for before in ["上一遍 {previous}（歌曲的一部分）", "上一遍 {previous}（旧评分方式）"] {
                        let texts = [lang.text(caption).to_string(), fill(lang.text(before), &[("previous", "100")])];
                        let height: f32 = texts.iter().map(|t| widgets::wrap(&painter, t, theme::sans(11.5), DIM, 104.0).size().y + 3.0).sum();
                        assert!(height <= 109.0, "{lang:?}: {texts:?}: {height}");
                    }
                }
            });
        }
    }

    #[test]
    fn the_score_of_a_part_stays_clear_of_the_guide_key_in_every_language() {
        let ctx = eframe::egui::Context::default();
        for lang in Lang::ALL {
            theme::setup(&ctx, lang);
            let _ = ctx.run(Default::default(), |_| {});
            let _ = ctx.run(Default::default(), |ctx| {
                // Beside the guide key in the smallest window: German leaves
                // the least room, 227.
                let text = fill(lang.text("录音评分 {total}（歌曲的一部分）"), &[("total", "100")]);
                let width = widgets::text_width(&ctx.debug_painter(), &text, theme::sans(12.5));
                assert!(width <= 227.0, "{lang:?}: {text}: {width}");
            });
        }
    }

    #[test]
    fn what_is_said_beside_the_line_score_fits_in_every_language() {
        let ctx = eframe::egui::Context::default();
        for lang in Lang::ALL {
            theme::setup(&ctx, lang);
            let _ = ctx.run(Default::default(), |_| {});
            let _ = ctx.run(Default::default(), |ctx| {
                let painter = ctx.debug_painter();
                // The song card in the smallest window, 1120 wide.
                let (left, centre) = (46.0, 379.0);
                let end = practice::transport_left(centre, 30.0) - 10.0;
                let number = widgets::text_width(&painter, "100", theme::bold(22.0));
                let badge = karaoke::grade_badge(&painter, pos2(0.0, 0.0), Align2::LEFT_CENTER, Grade::Sss, 11.0).width();
                let room = end - (left + number + 8.0 + badge + 10.0);
                for change in ["和上一遍持平", "比上一遍 {delta}", "和现有录音持平", "比现有录音 {delta}"] {
                    let text = fill(lang.text(change), &[("delta", "+12")]);
                    let note = widgets::wrap(&painter, &text, theme::sans(12.0), DIM, room);
                    assert!(note.rows.len() <= 2 && note.size().x <= room, "{lang:?}: {text}: {} rows in {room}", note.rows.len());
                }
                for said in ["有些音偏低", "有些音偏高", "没跟上旋律", "没有唱到", "没有唱满", "音高不稳", "长音偏短", "偏晚 {ms} 毫秒", "偏早 {ms} 毫秒"] {
                    let text = fill(lang.text(said), &[("ms", "350")]);
                    let width = widgets::text_width(&painter, &text, theme::bold(11.5));
                    assert!(width <= end - 4.0 - left, "{lang:?}: {text} is {width} wide");
                }
            });
        }
    }

    /// The numbers are the same in every language.
    #[test]
    fn what_a_take_was_taken_for_is_said_line_by_line() {
        let line = |at: f64, lean: f32, follows: bool| Line { start_secs: at, end_secs: at + 4.0, lag_secs: 0.0, lean, spread: 0.2, fit: 9.0, follows, own: !follows };
        let say = |lines: Vec<Line>| found_words(&Found { lines, ..Default::default() });
        // The original's melody, in its key: nothing to explain.
        assert_eq!(say(vec![line(1.0, 0.3, true), line(6.0, -0.6, true)]), None);
        let whole = say(vec![line(1.0, 2.8, true), line(6.0, 3.1, true)]).unwrap();
        assert!(whole.contains("+3") && !whole.contains("0:01"), "{whole}");
        let some = say(vec![line(1.0, 0.1, true), line(32.0, -2.1, true), line(65.0, 0.0, false)]).unwrap();
        assert!(some.contains("0:32 (−2)") && some.contains("1:05") && !some.contains("0:01"), "{some}");
        // Many are counted.
        let many = say((0..13).map(|i| line(i as f64 * 5.0, if i < 6 { 1.0 } else { 0.0 }, i < 12)).collect()).unwrap();
        assert!(many.contains('6') && !many.contains("0:05") && many.contains("1:00"), "{many}");
        assert!(found_words(&Found { own_key: Some(-4), heard: true, ..Default::default() }).unwrap().contains("−4"));
        assert!(found_words(&Found { heard: true, ..Default::default() }).is_some());
    }

    #[test]
    fn a_long_greeting_splits_after_its_first_part() {
        assert_eq!(split_greeting("Good afternoon. What would you like to sing?", "Good afternoon"), ["Good afternoon.", "What would you like to sing?"]);
        assert_eq!(split_greeting("下午好，想唱点什么？", "下午好"), ["下午好，", "想唱点什么？"]);
        assert_eq!(split_greeting("Bonjour. Que souhaitez-vous chanter ?", "Bonjour"), ["Bonjour.", "Que souhaitez-vous chanter ?"]);
        // A translation that does not start with the greeting stays whole.
        assert_eq!(split_greeting("What to sing, good afternoon?", "Good afternoon"), ["What to sing, good afternoon?"]);
    }
}
