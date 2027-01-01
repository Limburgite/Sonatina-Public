//! The lyrics editor, a screen of its own: type or paste the words, give
//! every line a time (estimated from the melody, tapped along with the
//! song, or set by hand), then keep them with the song or save an LRC file.

use crate::app::{child, clock, App};
use crate::chinese;
use crate::icons;
use crate::lang::tr;
use crate::lyric_tools::Recognizer;
use crate::song::Song;
use crate::theme::{self, alpha, At, white, BAD, DIM, FAINT, ICE, PEACH, TEXT, WARN};
use crate::widgets::{self, Pill};
use ams_core::Provenance;
use ams_dsp::PitchTrack;
use ams_project::{LyricLine, Lyrics};
use ams_sing::hanzi::{self, fold, Form};
use ams_sing::place;
use eframe::egui::{self, pos2, vec2, Align, Align2, CursorIcon, Key, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::path::Path;

/// Seconds of song the time line shows at once.
const WINDOW_SECS: f64 = 20.0;
/// How many steps can be undone.
const UNDO_DEPTH: usize = 100;
/// Usual delay between hearing a line begin and pressing the key; the tap
/// is then moved onto the start of the singing nearby.
const TAP_DELAY_SECS: f64 = 0.05;
/// Lines closer together than this cannot be told apart in a player.
const MIN_APART_SECS: f64 = 0.05;

#[derive(Clone, Debug, PartialEq)]
struct Line {
    text: String,
    start: Option<f64>,
    /// False for section marks such as 【副歌】 and for credits such as
    /// 作词：…, which are not sung: they get no time and are not kept.
    sung: bool,
}

impl Line {
    fn new(text: &str, start: Option<f64>) -> Self {
        let sung = !is_mark(text);
        Line { text: text.to_string(), start: start.filter(|_| sung), sung }
    }
}

/// Section marks and credits, which are not sung.
fn is_mark(text: &str) -> bool {
    let t = text.trim();
    let bracketed = |open: char, close: char| t.starts_with(open) && t.ends_with(close);
    if bracketed('[', ']') || bracketed('【', '】') || bracketed('〔', '〕') {
        return true;
    }
    let Some((who, _)) = t.split_once([':', '：']) else { return false };
    // Chinese ones in Simplified: compared character by character in it.
    const CREDITS: &[&str] = &[
        "作词", "作曲", "编曲", "词", "曲", "演唱", "原唱", "歌手", "制作", "制作人", "监制", "混音", "录音", "和声",
        "词曲", "作词作曲", "lyrics", "lyricist", "composer", "music", "arranger", "producer", "vocals", "written by", "composed by", "arranged by", "mixed by",
        "letra", "música", "compositor", "arreglos", "arranjo", "paroles", "musique", "text", "musik", "작사", "작곡", "편곡",
    ];
    let who: String = who.trim().to_lowercase().chars().map(fold).collect();
    CREDITS.contains(&who.as_str())
}

pub(crate) fn words_on_melody(text: &str, source: &str, melody: &PitchTrack, duration: f64) -> Option<Lyrics> {
    let words: Vec<_> = text.lines().map(str::trim).filter(|t| !t.is_empty() && !is_mark(t)).take(2001).collect();
    if words.is_empty() || words.len() > 2000 || words.iter().any(|w| w.len() > 2048 || w.contains('\0')) { return None; }
    let starts = place::place_lines(&words, &vec![None;words.len()], melody, duration)?;
    let ends = place::line_ends(&starts, melody, duration);
    let lines = words.into_iter().zip(starts).zip(ends).map(|((word,start),end)| LyricLine { start, end, text: word.into() }).collect();
    Some(Lyrics { lines, source: source.into(), provenance: Provenance::Estimated })
}

#[test]
fn places_plain_lyrics_without_section_tags() {
    let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![60.; 1000], confidence: vec![1.;1000] };
    let lyrics = words_on_melody("[verse]\n窗边的雨声\n[chorus]\n慢慢停下", "Flash", &melody, 10.).unwrap();
    assert_eq!(lyrics.lines.len(), 2);
    assert!(lyrics.lines[1].start > lyrics.lines[0].start);
    assert!(words_on_melody("[verse]", "Flash", &melody, 10.).is_none());
}

/// Text pasted from an LRC file: two or more lines that begin with a time.
fn looks_like_lrc(text: &str) -> bool {
    text.lines()
        .map(str::trim_start)
        .filter(|l| l.starts_with('[') && l[1..].starts_with(|c: char| c.is_ascii_digit()) && l.contains(':') && l.contains(']'))
        .count()
        >= 2
}

fn join(lines: &[Line]) -> String {
    lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pressed { Close, Folder }

/// Says in the page what recognition lacks here and what can be done
/// instead. A folder is asked for only by its own key, and only where the
/// model files are all that is missing. Returns the height it took.
fn missing_strip(ui: &Ui, at: egui::Pos2, width: f32, missing: Recognizer) -> (f32, Option<Pressed>) {
    let p = ui.painter().clone();
    let files = missing == Recognizer::NoModel;
    let text = if files {
        let [(model, a), (audio, b)] = crate::lyric_tools::ASR_WEIGHTS;
        let said = tf!("识别歌词需要以下两个模型文件（约 {n} GB）。请选择包含这两个文件的文件夹。", n = format!("{:.1}", (a + b) as f64 / 1e9));
        format!("{said}\n{model}\n{audio}")
    } else {
        tr("未安装歌词识别组件。可在下方粘贴歌词，或导入 LRC、SRT、TXT 文件。").to_string()
    };
    let galley = widgets::wrap(&p, &text, theme::sans(12.5), WARN, width - 24.0 - 26.0);
    let height = galley.size().y + 20.0 + if files { 38.0 } else { 0.0 };
    let rect = Rect::from_min_size(at, vec2(width, height));
    p.rect_filled(rect, 12.0, alpha(WARN, 0.10));
    p.rect_stroke(rect, 12.0, Stroke::new(1.0_f32, alpha(WARN, 0.30)), StrokeKind::Inside);
    p.galley(rect.min + vec2(12.0, 10.0), galley, WARN);
    let mut pressed = None;
    if widgets::glyph(ui, "asr-missing-close", pos2(rect.right() - 17.0, rect.top() + 17.0), 14.0, &icons::CLOSE, false, true, DIM, tr("关闭")).clicked() {
        pressed = Some(Pressed::Close);
    }
    if files && widgets::pill(ui, "asr-folder", pos2(rect.left() + 12.0, rect.bottom() - 24.0), 28.0, Some(&icons::FOLDER), tr("选择文件夹"), Pill::Frost, true).0.clicked() {
        pressed = Some(Pressed::Folder);
    }
    (height, pressed)
}

fn asr_language(ui:&mut Ui, rect:Rect, language:&mut &'static str, editable:bool, show_menu:bool) {
        let field_w = rect.width();
        let y = rect.center().y;
        let font = theme::sans(13.);
        let shown = crate::write::LANGUAGES.iter().find(|(code,_)|*code==*language).map_or(tr("自动"),|(_,name)|*name);
        let button = widgets::click(ui, rect, "asr-language", editable);
        let popup = button.id.with("menu");
        if button.clicked() { ui.memory_mut(|m| m.toggle_popup(popup)); }
        if show_menu {
            ui.memory_mut(|m| m.open_popup(popup));
        }
        let open = ui.memory(|m| m.is_popup_open(popup));
        let hot = (open || button.hovered()) && editable;
        let painter = ui.painter();
        painter.rect_filled(rect, 15., alpha(ICE, if hot { 0.17 } else { 0.08 }));
        painter.rect_stroke(rect, 15., Stroke::new(1.0_f32, alpha(ICE, if hot { 0.8 } else { 0.28 })), StrokeKind::Inside);
        painter.text(pos2(rect.center().x - 7., y), Align2::CENTER_CENTER, shown, font, if editable { TEXT } else { DIM });
        let x = rect.right() - 16.;
        let dy = if open { -2. } else { 2. };
        for dx in [-4., 4.] {
            painter.line_segment([pos2(x + dx, y - dy), pos2(x, y + dy)], Stroke::new(1.6_f32, ICE));
        }
        if !open { return; }
        if !editable || !ui.is_rect_visible(rect) {
            ui.memory_mut(|m| m.close_popup());
            return;
        }
        let side = if ui.ctx().screen_rect().bottom() - rect.bottom() < 340. {
            egui::AboveOrBelow::Above
        } else { egui::AboveOrBelow::Below };
        let mut menu = child(ui, rect, "language-popup");
        menu.visuals_mut().window_fill = egui::Color32::from_rgb(28, 46, 79);
        menu.visuals_mut().window_stroke = Stroke::new(1.0_f32, alpha(ICE, 0.26));
        menu.visuals_mut().menu_corner_radius = 14.into();
        let width = (field_w + 4.).max(144.);
        // Right-align the menu to the form, leaving the draft list clear.
        let mut anchor = button;
        let outer = width + egui::Frame::popup(menu.style()).total_margin().sum().x;
        anchor.rect.min.x = anchor.rect.right() - outer;
        anchor.rect = anchor.rect.expand2(vec2(0., 4.));
        egui::popup_above_or_below_widget(&menu, popup, &anchor, side, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            ui.spacing_mut().item_spacing.y = 1.;
            for (code, name) in std::iter::once(("auto", tr("自动"))).chain(crate::write::LANGUAGES) {
                let active = *language == code;
                let (area, resp) = ui.allocate_exact_size(vec2(width, 28.), Sense::click());
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                if resp.hovered() || active {
                    ui.painter().rect_filled(area, 9., alpha(ICE, if resp.hovered() {0.19} else {0.11}));
                }
                let col = if active { ICE } else { TEXT };
                ui.painter().text(area.left_center() + vec2(10.,0.), Align2::LEFT_CENTER, name, theme::sans(13.), col);
                if active { icons::CHECK.stroke(ui.painter(), area.right_center() - vec2(15.,0.), 17., ICE, 2.); }
                if resp.clicked() { *language = code; }
            }
        });
}

/// Bounded longest common subsequence over normalized characters: letters
/// in lower case, Chinese in one script (the user's words may be in
/// Traditional while the recogniser heard Simplified). Each
/// recognized onset is consumed at most once, even for repeated choruses.
fn phrase_anchors(texts: &[&str], lines: &[LyricLine]) -> Vec<Option<f64>> {
    let mut result = vec![None; texts.len()];
    let letters = |text: &str| text.chars().filter(|c|c.is_alphanumeric()).flat_map(char::to_lowercase).map(fold).collect::<Vec<_>>();
    let mut src = Vec::new();
    let mut boundaries = vec![0];
    for s in texts { src.extend(letters(s)); boundaries.push(src.len()); }
    let mut dst = Vec::new();
    for (row,line) in lines.iter().enumerate() {
        for (col,c) in letters(&line.text).into_iter().enumerate() {dst.push((c,row,col));}
    }
    let stride = dst.len()+1;
    let cells = (src.len()+1).saturating_mul(stride);
    if cells > 12_000_000 || dst.is_empty() || src.is_empty() {return result;}
    let mut directions = vec![0u8; cells];
    let mut lengths = vec![0usize; stride];
    for (i,&c) in src.iter().enumerate().rev() {
        let mut diagonal = 0;
        for j in (0..dst.len()).rev() {
            let next = lengths[j];
            if dst[j].0 == c {
                lengths[j] = diagonal + 1;
                directions[i*stride+j] = 1;
            } else if next < lengths[j+1] {
                lengths[j] = lengths[j+1];
                directions[i*stride+j] = 2;
            }
            diagonal = next;
        }
    }
    let mut matched = vec![None; src.len()];
    let (mut i,mut j)=(0,0);
    while i<src.len() && j<dst.len() {
        match directions[i*stride+j] {
            1 => {matched[i]=Some(j); i+=1; j+=1;}
            2 => j+=1,
            _ => i+=1,
        }
    }
    let mut used = None;
    for (index,range) in boundaries.windows(2).enumerate() {
        let slice = &matched[range[0]..range[1]];
        let Some(start) = slice.iter().position(Option::is_some) else { continue };
        let col = slice[start].unwrap();
        let (_,row,offset) = dst[col];
        let last = *slice.iter().flatten().next_back().unwrap();
        let hits = slice.iter().flatten().count();
        if hits>=2 && hits*5>=slice.len()*3 && start<=1 && offset<=1 && used!=Some(row)
            && last-col+1<=slice.len()*2 {
            result[index]=Some(lines[row].start);
            used=Some(row);
        }
    }
    result
}

fn round_cs(t: f64) -> f64 {
    (t.max(0.0) * 100.0).round() / 100.0
}

/// `m:ss.cc`, the precision an LRC file keeps.
fn stamp(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    format!("{}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

/// The lines for edited text: lines that are still there keep their
/// times; a line that was changed keeps the time of the line it replaced;
/// new lines have none.
fn reread(old: &[Line], texts: &[&str]) -> Vec<Line> {
    let (n, m) = (old.len(), texts.len());
    // Longest common run of unchanged lines.
    let mut common = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            common[i][j] = if old[i].text == texts[j] { common[i + 1][j + 1] + 1 } else { common[i + 1][j].max(common[i][j + 1]) };
        }
    }
    let mut out = Vec::with_capacity(m);
    let (mut removed, mut added): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    let flush = |removed: &mut Vec<usize>, added: &mut Vec<usize>, out: &mut Vec<Line>| {
        for (k, j) in added.iter().enumerate() {
            // As many lines in as out: each was edited. Otherwise the first
            // new line takes over the first old one's time (a line split in
            // two, or two joined).
            let start = if removed.len() == added.len() { old[removed[k]].start } else if k == 0 { removed.first().and_then(|o| old[*o].start) } else { None };
            out.push(Line::new(texts[*j], start));
        }
        removed.clear();
        added.clear();
    };
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && old[i].text == texts[j] {
            flush(&mut removed, &mut added, &mut out);
            out.push(Line::new(texts[j], old[i].start));
            i += 1;
            j += 1;
        } else if j < m && (i == n || common[i][j + 1] >= common[i + 1][j]) {
            added.push(j);
            j += 1;
        } else {
            removed.push(i);
            i += 1;
        }
    }
    flush(&mut removed, &mut added, &mut out);
    out
}

/// Write lyrics as an LRC file: UTF-8 with a byte-order mark, which
/// players read correctly whatever their default encoding, and the song's
/// title as a tag.
pub fn write_lrc(path: &Path, title: &str, lyrics: &Lyrics) -> std::io::Result<()> {
    let mut text = String::from("\u{feff}");
    text.push_str(&format!("[ti:{}]\n", title.replace(['[', ']'], "")));
    text.push_str(&ams_sing::to_lrc(lyrics));
    // It may take the place of a file the user already has.
    ams_core::integrity::write_whole(path, text.as_bytes())
}

pub struct LyricsEditor {
    recognition: Option<crate::lyric_tools::Task>,
    /// Asked for, but not possible here: said in the page until dismissed.
    missing: Option<Recognizer>,
    transcript: Option<String>,
    language: &'static str,
    text: String,
    lines: Vec<Line>,
    /// The text `lines` was read from.
    read: String,
    /// The next line to tap while tapping along.
    tapping: Option<usize>,
    /// Each tap: when it was heard, and the lines it changed with the
    /// times they had.
    taps: Vec<(f64, Vec<(usize, Option<f64>)>)>,
    undo: Vec<(String, Vec<Line>, String)>,
    /// When the text was last typed in: one undo step covers a run of
    /// typing, not each letter.
    typed: Option<std::time::Instant>,
    view_start: f64,
    dragging: Option<usize>,
    dirty: bool,
    source: String,
    /// Where the melody sings, for the whole-song strip.
    stretches: Vec<(f64, f64)>,
    /// The line the list last scrolled to.
    scrolled_to: Option<usize>,
    /// Something to tell the user after this frame.
    note: Option<String>,
}

impl LyricsEditor {
    pub(crate) fn unsaved(&self) -> bool {
        self.dirty || self.recognition.is_some() || self.transcript.is_some()
    }

    pub fn open(song: &Song) -> Self {
        let (lines, source) = match &song.dir.project.lyrics {
            Some(l) => (l.lines.iter().map(|l| Line::new(&l.text, Some(l.start))).collect::<Vec<_>>(), l.source.clone()),
            None => (Vec::new(), String::new()),
        };
        let text = join(&lines);
        LyricsEditor {
            recognition: None, missing: None, transcript: None, language: "auto",
            read: text.clone(),
            text,
            lines,
            tapping: None,
            taps: Vec::new(),
            undo: Vec::new(),
            typed: None,
            view_start: 0.0,
            dragging: None,
            dirty: false,
            source,
            stretches: place::stretches(&song.melody, 0.3),
            scrolled_to: None,
            note: None,
        }
    }

    /// Bring the lines up to date with the text after it was edited.
    fn sync(&mut self) {
        if self.text == self.read {
            return;
        }
        // Typing and pasting can be undone too: the text and the lines as
        // they were before this run of typing are kept (undo used to throw
        // away everything typed since the last line was placed, and a paste
        // recognised as LRC replaced all lines for good).
        if self.typed.map_or(true, |at| at.elapsed() > std::time::Duration::from_secs(2)) {
            self.undo.push((self.read.clone(), self.lines.clone(), self.source.clone()));
            if self.undo.len() > UNDO_DEPTH {
                self.undo.remove(0);
            }
        }
        self.typed = Some(std::time::Instant::now());
        if looks_like_lrc(&self.text) {
            if let Ok(lyrics) = ams_sing::parse_lrc(&self.text, &self.source) {
                self.lines = lyrics.lines.iter().map(|l| Line::new(&l.text, Some(l.start))).collect();
                self.text = join(&self.lines);
                self.read = self.text.clone();
                self.dirty = true;
                self.note = Some(tr("认出了粘贴的 LRC 歌词，时间也一起带进来了。").into());
                return;
            }
        }
        let texts: Vec<&str> = self.text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        self.lines = reread(&self.lines, &texts);
        self.read = self.text.clone();
        self.dirty = true;
    }

    /// Match the human text against the recognized sequence in song order.
    /// Only a supported phrase onset can become an anchor. Leave the tail
    /// of a merged phrase for the melody-based interpolation pass.
    fn align_transcript(&mut self, melody: &PitchTrack, duration: f64) -> bool {
        let Some(lyrics) = self.transcript.as_deref().and_then(|r| ams_sing::parse_lrc(r,"Qwen3-ASR-1.7B").ok()) else { return false };
        let idx: Vec<_> = self.sung().map(|(i,_)|i).collect();
        let texts: Vec<_> = idx.iter().map(|&i| self.lines[i].text.as_str()).collect();
        let mut fixed = phrase_anchors(&texts, &lyrics.lines);
        let mut last = -1.;
        for start in &mut fixed {
            if let Some(t) = *start {
                if t <= last || t >= duration { *start = None; }
                else { last = t; }
            }
        }
        let count = fixed.iter().flatten().count();
        if count == 0 || count*4 < idx.len() { return false; }
        let starts = if count == idx.len() { fixed.into_iter().flatten().collect() }
            else if let Some(starts) = place::place_lines(&texts,&fixed,melody,duration) { starts }
            else { return false };
        let starts: Vec<_> = starts.into_iter().map(round_cs).collect();
        if starts.windows(2).any(|p|p[0]>=p[1]) || starts.iter().any(|t|!t.is_finite() || *t<0. || *t>=duration) {return false;}
        self.snapshot();
        for (i,t) in idx.into_iter().zip(starts) { self.lines[i].start=Some(t); }
        self.transcript = None;
        self.dirty = true;
        self.note = Some(tf!("已匹配 {n} 句，其余按旋律估算。请试听核对。", n = count));
        true
    }

    fn snapshot(&mut self) {
        self.typed = None;
        self.undo.push((self.text.clone(), self.lines.clone(), self.source.clone()));
        if self.undo.len() > UNDO_DEPTH {
            self.undo.remove(0);
        }
    }

    /// The words, written in Traditional or in Simplified characters; the
    /// times stay. Only ever because the user asked for it.
    fn convert_script(&mut self, form: Form) {
        self.snapshot();
        let words = hanzi::convert_lines(self.lines.iter().map(|line| line.text.as_str()), form);
        for (line, words) in self.lines.iter_mut().zip(words) {
            line.text = words;
        }
        self.text = hanzi::convert(&self.text, form);
        self.read = self.text.clone();
        self.dirty = true;
    }

    /// The other way these words can be written: a name for the key, and the
    /// form. `None` for words that are not Chinese or look the same in both.
    fn other_script(&self) -> Option<(&'static str, Form)> {
        match chinese::script_code(&self.text)? {
            "zh" | "zh-hant" | "yue" => match hanzi::is_traditional(&self.text)? {
                true => Some((tr("转为简体"), Form::Simplified)),
                false => Some((tr("转为繁体"), chinese::form(chinese::TRADITIONAL, "")?)),
            },
            _ => None,
        }
    }

    fn step_back(&mut self) {
        self.typed = None;
        if let Some((text, lines, source)) = self.undo.pop() {
            self.source = source;
            self.scrolled_to = None;
            self.read = text.clone();
            self.text = text;
            self.lines = lines;
            self.tapping = None;
            self.dirty = true;
        }
    }

    fn sung(&self) -> impl Iterator<Item = (usize, &Line)> {
        self.lines.iter().enumerate().filter(|(_, l)| l.sung)
    }

    /// Whether line `i` starts no later than a sung line before it.
    fn out_of_order(&self, i: usize) -> bool {
        let Some(start) = self.lines[i].start else { return false };
        self.lines[..i].iter().rev().filter(|l| l.sung).find_map(|l| l.start).is_some_and(|before| start <= before)
    }

    /// Why the lines cannot be kept yet, if they cannot.
    fn problem(&self) -> Option<String> {
        let untimed = self.sung().filter(|(_, l)| l.start.is_none()).count();
        if untimed > 0 {
            return Some(tf!("还有 {n} 句没有时间：按旋律补上，或者打拍定时。", n = untimed));
        }
        (0..self.lines.len()).find(|i| self.out_of_order(*i)).map(|i| tf!("第 {n} 句不晚于上一句，请调整它的时间。", n = i + 1))
    }

    /// The lines as lyrics to keep; `None` when no sung line is left.
    fn to_lyrics(&self, melody: &PitchTrack, duration: f64) -> Option<Lyrics> {
        let sung: Vec<&Line> = self.sung().map(|(_, l)| l).collect();
        if sung.is_empty() {
            return None;
        }
        let starts: Vec<f64> = sung.iter().map(|l| l.start.unwrap_or(0.0)).collect();
        let ends = place::line_ends(&starts, melody, duration);
        let lines = sung.iter().zip(starts).zip(ends).map(|((l, start), end)| LyricLine { start, end, text: l.text.clone() }).collect();
        // Where the lyrics came from: the file they were read from, or the
        // app itself (stored in the project, so not translated).
        let source = if self.source.is_empty() { "Sonatina".to_string() } else { self.source.clone() };
        Some(Lyrics { lines, provenance: Provenance::User, source })
    }

    fn has_untimed(&self) -> bool {
        self.sung().any(|(_, l)| l.start.is_none())
    }

    fn has_timed(&self) -> bool {
        self.sung().any(|(_, l)| l.start.is_some())
    }

    /// Times for lines from the melody: only the lines without one when
    /// some have times already (and those are in order), otherwise all.
    fn place(&mut self, melody: &PitchTrack, duration: f64) -> Result<String, String> {
        let sung: Vec<usize> = self.sung().map(|(i, _)| i).collect();
        if sung.is_empty() {
            return Err(tr("先在左边写上或粘贴歌词。").into());
        }
        let keep = self.has_timed() && self.has_untimed() && !(0..self.lines.len()).any(|i| self.out_of_order(i));
        let texts: Vec<&str> = sung.iter().map(|i| self.lines[*i].text.as_str()).collect();
        let fixed: Vec<Option<f64>> = sung.iter().map(|i| self.lines[*i].start.filter(|_| keep)).collect();
        let filled = fixed.iter().filter(|f| f.is_none()).count();
        let Some(starts) = place::place_lines(&texts, &fixed, melody, duration) else {
            return Err(tr("这首歌没有提取到旋律，没法按旋律排；可以打拍定时。").into());
        };
        self.snapshot();
        for (i, t) in sung.iter().zip(starts) {
            self.lines[*i].start = Some(round_cs(t));
        }
        self.tapping = None;
        self.dirty = true;
        Ok(if keep {
            tf!("已补上 {n} 句的时间，原有时间不变。请播放检查。", n = filled)
        } else {
            tf!("按旋律给 {n} 句排好了时间。这是按乐句估计的，请从头播放检查：不准的句子拖动上方的标记、点 ± 微调，或者打拍重来。", n = sung.len())
        })
    }

    /// Start tapping along: from the first line that has no time yet or
    /// starts after the playhead.
    fn start_tapping(&mut self, heard: f64) -> bool {
        let next = self.sung().find(|(_, l)| l.start.map_or(true, |s| s >= heard - 0.3)).map(|(i, _)| i);
        if next.is_some() {
            self.snapshot();
            self.tapping = next;
            self.taps.clear();
        }
        next.is_some()
    }

    /// The line to tap starts now. Later lines that then come before it
    /// lose their times: they are tapped next anyway.
    fn tap(&mut self, heard: f64, melody: &PitchTrack) {
        let Some(i) = self.tapping else { return };
        let t = round_cs(place::snap_tap(heard - TAP_DELAY_SECS, melody));
        let mut changed = vec![(i, self.lines[i].start)];
        self.lines[i].start = Some(t);
        for (j, line) in self.lines.iter_mut().enumerate().skip(i + 1) {
            if line.start.is_some_and(|s| s <= t + MIN_APART_SECS) {
                changed.push((j, line.start));
                line.start = None;
            }
        }
        self.taps.push((heard, changed));
        self.dirty = true;
        self.tapping = self.lines.iter().enumerate().skip(i + 1).find(|(_, l)| l.sung).map(|(j, _)| j);
    }

    /// Take back the last tap. Returns where to play from to tap it again.
    fn tap_back(&mut self) -> Option<f64> {
        let (heard, changed) = self.taps.pop()?;
        for (j, start) in &changed {
            self.lines[*j].start = *start;
        }
        self.tapping = Some(changed[0].0);
        Some((heard - 3.0).max(0.0))
    }

    fn nudge(&mut self, i: usize, secs: f64) {
        if let Some(start) = self.lines[i].start {
            self.snapshot();
            self.lines[i].start = Some(round_cs(start + secs));
            self.dirty = true;
        }
    }

    fn set(&mut self, i: usize, at: f64) {
        self.snapshot();
        self.lines[i].start = Some(round_cs(at));
        self.dirty = true;
    }

    /// Move line `i` while its mark is dragged, never past its neighbours.
    fn drag(&mut self, i: usize, to: f64) {
        let before = self.lines[..i].iter().rev().filter(|l| l.sung).find_map(|l| l.start).map_or(0.0, |s| s + MIN_APART_SECS);
        let after = self.lines[i + 1..].iter().filter(|l| l.sung).find_map(|l| l.start).map_or(f64::MAX, |s| s - MIN_APART_SECS);
        self.lines[i].start = Some(round_cs(to.clamp(before, after.max(before))));
        self.dirty = true;
    }

    /// Read a lyrics file: LRC or SRT with their times (moved onto the
    /// melody when they are all off by the same amount), or plain text.
    fn load(&mut self, path: &Path, melody: &PitchTrack) -> Result<String, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let text = ams_sing::lyrics::decode_text(&bytes);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let parsed = if text.contains("-->") { ams_sing::parse_srt(&text, &name) } else { ams_sing::parse_lrc(&text, &name) };
        let (lines, message) = match parsed {
            Ok(mut lyrics) => {
                let moved = ams_sing::suggest_offset(&lyrics.lines, melody).map(|s| s.offset_secs);
                if let Some(secs) = moved {
                    ams_sing::shift_lines(&mut lyrics.lines, secs);
                }
                let n = lyrics.lines.len();
                let message = match moved {
                    Some(secs) if secs > 0.0 => tf!("读入了 {n} 句带时间的歌词。文件里的时间整体早了 {secs} 秒，已对齐到这首歌的旋律。", n = n, secs = format!("{:.2}", secs)),
                    Some(secs) => tf!("读入了 {n} 句带时间的歌词。文件里的时间整体晚了 {secs} 秒，已对齐到这首歌的旋律。", n = n, secs = format!("{:.2}", -secs)),
                    None => tf!("读入了 {n} 句带时间的歌词。", n = n),
                };
                (lyrics.lines.iter().map(|l| Line::new(&l.text, Some(l.start))).collect::<Vec<_>>(), message)
            }
            Err(_) => {
                let lines: Vec<Line> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| Line::new(l, None)).collect();
                if lines.is_empty() {
                    return Err(tr("这个文件里没有文字。").into());
                }
                let n = lines.len();
                (lines, tf!("读入了 {n} 行文字，还没有时间。", n = n))
            }
        };
        self.snapshot();
        self.lines = lines;
        self.text = join(&self.lines);
        self.read = self.text.clone();
        self.source = name;
        self.tapping = None;
        self.dirty = true;
        Ok(message)
    }
}

/// What was asked for while the editor was drawn.
enum Do {
    Save,
    Cancel,
    Import,
    Export,
    Place,
    StartTap,
    Tap,
    TapBack,
    StopTap,
    Undo,
    Convert(Form),
    TogglePlay,
    Seek(f64),
    PlayFrom(f64),
    Nudge(usize, f64),
    SetNow(usize),
    DragStart(usize),
    DragTo(usize, f64),
    DragEnd,
}

impl App {
    /// Open the editor on the song that is open, for automated checks too.
    pub(crate) fn open_lyrics_editor(&mut self) {
        if let Some(song) = self.song.as_mut() {
            song.stop_preview();
            self.lyrics = Some(LyricsEditor::open(song));
        }
    }

    /// A lyrics file dropped on the window while the editor is open.
    pub(crate) fn edit_dropped_lyrics(&mut self, file: &Path) {
        let (Some(ed), Some(song)) = (self.lyrics.as_mut(), self.song.as_ref()) else { return };
        let read = ed.load(file, &song.melody);
        match read {
            Ok(message) => self.info(message),
            Err(e) => self.error(tf!("歌词导入失败：{e}", e = e)),
        }
    }

    /// Self-check: load `file` into the editor and, with `place`, give the
    /// lines times from the melody. Returns what happened, for the notes.
    pub(crate) fn lyrics_selfcheck(&mut self, file: Option<&Path>, place: bool, tap: bool) -> Vec<String> {
        let mut notes = Vec::new();
        let (Some(ed), Some(song)) = (self.lyrics.as_mut(), self.song.as_ref()) else { return notes };
        if let Some(file) = file {
            notes.push(format!("load {}: {:?}", file.display(), ed.load(file, &song.melody)));
        }
        if place {
            notes.push(format!("place: {:?}", ed.place(&song.melody, song.deck.duration_secs())));
            for (i, l) in ed.lines.iter().enumerate() {
                notes.push(format!("  {:2} {:>9} {}", i + 1, l.start.map_or("-".into(), stamp), l.text));
            }
        }
        if tap {
            notes.push(format!("tapping from line {:?}", ed.start_tapping(0.0).then_some(ed.tapping).flatten().map(|i| i + 1)));
        }
        notes
    }

    /// The editor over the whole window.
    pub(crate) fn lyrics_view(&mut self, ui: &mut Ui, full: Rect) {
        let Some(mut ed) = self.lyrics.take() else { return };
        let Some(song) = self.song.as_mut() else { return };
        song.guide_up(&self.settings);
        ed.sync();
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        let now = song.deck.position_secs();
        // What is being heard: the device plays a little behind.
        let heard = (now - song.deck.output_latency_secs()).max(0.0);
        let duration = song.deck.duration_secs().max(0.1);
        let playing = song.deck.is_playing();
        let tapping = ed.tapping.is_some();
        let current = ed.sung().filter(|(_, l)| l.start.is_some_and(|s| s <= heard + 0.02)).last().map(|(i, _)| i);
        let mut todo: Vec<Do> = Vec::new();
        let mut clicked = false;
        let (left, right) = (full.left() + 32.0, full.right() - 32.0);

        // Header, on the window's title row: what this is, and keeping or
        // leaving it, left of the window buttons.
        let top = full.top() + crate::chrome::TITLE_CENTER + 8.;
        crate::chrome::title_area(ui, Rect::from_min_max(full.min, pos2(full.right(), full.top() + crate::chrome::TITLE_HEIGHT)));
        painter.text(pos2(left, top - 11.0), Align2::LEFT_CENTER, tr("编辑歌词"), theme::bold(20.0), TEXT);
        let reserved = crate::chrome::reserved_width();
        let mut x = if reserved > 0.0 { full.right() - reserved - 12.0 } else { right };
        let save = tr("保存");
        x -= widgets::pill_width(&painter, save, false, 38.0);
        if widgets::pill(ui, "lyr-save", pos2(x, top), 38.0, None, save, Pill::Solid, !tapping).0.clicked() {
            todo.push(Do::Save);
        }
        let cancel = if ed.dirty { tr("放弃修改") } else { tr("关闭") };
        x -= 10.0 + widgets::pill_width(&painter, cancel, false, 38.0);
        if widgets::pill(ui, "lyr-cancel", pos2(x, top), 38.0, None, cancel, Pill::Frost, true).0.clicked() {
            todo.push(Do::Cancel);
        }
        let export = tr("导出 LRC");
        x -= 22.0 + widgets::pill_width(&painter, export, true, 34.0);
        if widgets::pill(ui, "lyr-export", pos2(x, top), 34.0, Some(&icons::SHARE), export, Pill::Ghost, !tapping).0.clicked() {
            todo.push(Do::Export);
        }
        let import = tr("导入文件");
        x -= 4.0 + widgets::pill_width(&painter, import, true, 34.0);
        if widgets::pill(ui, "lyr-import", pos2(x, top), 34.0, Some(&icons::FOLDER), import, Pill::Ghost, !tapping).0.on_hover_text(tr("LRC、SRT 或纯文本 TXT")).clicked() {
            todo.push(Do::Import);
        }
        if ams_core::channel::offline_trial() {
            x -= crate::write::ace_music_link(ui, pos2(x - 15., top), x) + 24.;
        }
        let name = widgets::elide(&painter, song.name(), theme::sans(12.5), x - left - 20.0);
        painter.text(pos2(left, top + 13.0), Align2::LEFT_CENTER, name, theme::sans(12.5), DIM);

        // The time line: the melody, a mark where each line starts, the
        // playhead. Marks can be dragged; a click elsewhere plays from there.
        let line_area = Rect::from_min_max(pos2(left, top + 42.0), pos2(right, top + 42.0 + 132.0));
        theme::well(&painter, line_area, 18.0);
        let span = WINDOW_SECS.min(duration);
        if ed.dragging.is_none() && !(ed.view_start..ed.view_start + span * 0.92).contains(&heard) {
            ed.view_start = (heard - span * 0.15).clamp(0.0, (duration - span).max(0.0));
        }
        let from = ed.view_start;
        let lane = line_area.shrink2(vec2(16.0, 0.0));
        let x_of = |t: f64| lane.left() + ((t - from) / span) as f32 * lane.width();
        let t_of = |x: f32| (from + ((x - lane.left()) / lane.width()) as f64 * span).clamp(0.0, duration);
        let clip = painter.with_clip_rect(line_area.shrink(1.0));
        let background = ui.interact(line_area, ui.id().with("lyr-line-area"), Sense::click());
        if let Some(p) = background.interact_pointer_pos().filter(|_| background.clicked()) {
            todo.push(Do::Seek(t_of(p.x)));
            clicked = true;
        }
        let ticks_y = line_area.bottom() - 13.0;
        for s in (from.ceil() as i64)..=((from + span) as i64) {
            let x = x_of(s as f64);
            let major = s % 5 == 0;
            clip.line_segment([pos2(x, ticks_y - 12.0), pos2(x, ticks_y - if major { 5.0 } else { 8.0 })], Stroke::new(1.0_f32, white(if major { 70 } else { 34 })));
            if major {
                clip.text(pos2(x, ticks_y), Align2::CENTER_CENTER, clock(s as f64), theme::sans(10.5), FAINT);
            }
        }
        let notes_top = line_area.top() + 38.0;
        let notes_bottom = ticks_y - 18.0;
        let (lo, hi) = song.range;
        let y_of = |m: f32| notes_bottom - (m - lo) / (hi - lo).max(1.0) * (notes_bottom - notes_top);
        for note in song.notes.iter().filter(|n| n.end >= from && n.start <= from + span) {
            let y = y_of(note.midi);
            clip.line_segment([pos2(x_of(note.start), y), pos2(x_of(note.end).max(x_of(note.start) + 2.0), y)], Stroke::new(5.0_f32, alpha(ICE, 0.45)));
        }
        // The words are drawn as their language writes its characters.
        let hand = theme::words_of(12.5, &ed.text).family;
        let marks: Vec<(usize, f64)> = ed.sung().filter_map(|(i, l)| l.start.map(|s| (i, s))).filter(|(_, s)| *s >= from - 2.0 && *s <= from + span).collect();
        for (k, (i, start)) in marks.iter().enumerate() {
            let x = x_of(*start);
            let on = current == Some(*i);
            let colour = if on { PEACH } else if ed.out_of_order(*i) { BAD } else { white(150) };
            clip.line_segment([pos2(x, line_area.top() + 8.0), pos2(x, ticks_y - 14.0)], Stroke::new(if on { 2.0_f32 } else { 1.3 }, colour));
            let label_right = marks.get(k + 1).map_or(line_area.right() - 8.0, |(_, next)| x_of(*next) - 8.0);
            if x >= line_area.left() && label_right.min(line_area.right()) - x > 22.0 {
                let label = clip.with_clip_rect(Rect::from_min_max(pos2(x, line_area.top()), pos2(label_right, line_area.top() + 32.0)).intersect(line_area));
                let number = label.text(pos2(x + 6.0, line_area.top() + 17.0), Align2::LEFT_CENTER, format!("{}", i + 1), theme::bold(11.5), colour);
                let space = label_right.min(line_area.right()-8.) - number.right() - 6.;
                if space > 14. {
                    // Two rows, smaller if need be. With no room for the
                    // whole line its number stands for it: the words are in
                    // the list below, and shown when pointed at.
                    let ink = if on { TEXT } else { DIM };
                    if let Some(line) = widgets::whole(&label, &ed.lines[*i].text, theme::sans(12.5).at(&hand), 9.5, ink, vec2(space, 30.)) {
                        let anchor = pos2(number.right()+6.,line_area.top()+17.-line.size().y*0.5);
                        label.galley(anchor,line,ink);
                    } else {
                        let area = Rect::from_min_max(pos2(x+6., line_area.top()+2.), pos2(label_right.min(line_area.right()-8.), line_area.top()+32.));
                        ui.interact(area, ui.id().with(("lyr-words", *i)), Sense::hover()).on_hover_text(&ed.lines[*i].text);
                    }
                }
            }
            if !tapping {
                let handle = ui.interact(Rect::from_min_max(pos2(x - 6.0, line_area.top() + 4.0), pos2(x + 6.0, ticks_y - 12.0)), ui.id().with(("lyr-mark", *i)), Sense::drag());
                if handle.hovered() || handle.dragged() {
                    ctx.set_cursor_icon(CursorIcon::ResizeHorizontal);
                }
                if handle.drag_started() {
                    todo.push(Do::DragStart(*i));
                }
                if let Some(p) = handle.interact_pointer_pos().filter(|_| handle.dragged()) {
                    todo.push(Do::DragTo(*i, t_of(p.x)));
                }
                if handle.drag_stopped() {
                    todo.push(Do::DragEnd);
                }
            }
        }
        let head = x_of(heard);
        if (lane.left() - 2.0..=lane.right() + 2.0).contains(&head) {
            clip.line_segment([pos2(head, line_area.top() + 4.0), pos2(head, ticks_y - 12.0)], Stroke::new(2.0_f32, egui::Color32::WHITE));
        }

        // The whole song in one strip: where it is sung, where lines
        // start, the part shown above. A click plays from there.
        let strip = Rect::from_min_max(pos2(left, line_area.bottom() + 12.0), pos2(right, line_area.bottom() + 24.0));
        painter.rect_filled(strip, 6.0, white(12));
        let sx = |t: f64| strip.left() + (t / duration) as f32 * strip.width();
        for (s, e) in &ed.stretches {
            painter.rect_filled(Rect::from_min_max(pos2(sx(*s), strip.center().y - 2.0), pos2(sx(*e).max(sx(*s) + 1.0), strip.center().y + 2.0)), 1.0, alpha(ICE, 0.4));
        }
        for (_, l) in ed.sung() {
            if let Some(s) = l.start {
                painter.line_segment([pos2(sx(s), strip.top() + 1.0), pos2(sx(s), strip.bottom() - 1.0)], Stroke::new(1.0_f32, alpha(PEACH, 0.7)));
            }
        }
        painter.rect_stroke(Rect::from_min_max(pos2(sx(from), strip.top() - 2.0), pos2(sx(from + span), strip.bottom() + 2.0)), 5.0, Stroke::new(1.0_f32, white(110)), StrokeKind::Outside);
        painter.circle_filled(pos2(sx(heard), strip.center().y), 4.0, egui::Color32::WHITE);
        let whole = ui.interact(strip.expand2(vec2(0.0, 6.0)), ui.id().with("lyr-strip"), Sense::click_and_drag());
        if whole.hovered() {
            ctx.set_cursor_icon(CursorIcon::PointingHand);
        }
        if let Some(p) = whole.interact_pointer_pos().filter(|_| whole.clicked() || whole.dragged()) {
            todo.push(Do::Seek(((p.x - strip.left()) / strip.width()).clamp(0.0, 1.0) as f64 * duration));
            clicked = true;
        }

        // Words on the left, their times on the right.
        let bar_top = full.bottom() - 26.0 - 50.0;
        let cols_top = strip.bottom() + 18.0;
        let text_width = ((right - left) * 0.36).clamp(320.0, 460.0);
        let text_card = Rect::from_min_max(pos2(left, cols_top), pos2(left + text_width, bar_top - 14.0));
        let list_card = Rect::from_min_max(pos2(text_card.right() + 14.0, cols_top), pos2(right, bar_top - 14.0));

        theme::glass(&painter, text_card, 22.0);
        let inner = text_card.shrink(18.0);
        if let Some(result) = ed.recognition.as_ref().and_then(|job| job.poll()) {
            ed.recognition = None;
            ed.note = None;
            match result {
                Ok(text) => ed.transcript = Some(text),
                Err(e) => ed.note = Some(e),
            }
        }
        let demo = self.launch.screenshot.as_ref().and(self.launch.screen.as_deref());
        let cy = inner.top()+11.;
        let busy = ed.recognition.is_some() || demo==Some("lyrics-busy");
        let ready = ed.transcript.is_some() || demo==Some("lyrics-ready");
        let label = if busy { tr("取消") } else if ready { tr("采用歌词") } else { tr("识别歌词") };
        let icon = !busy && !ready && widgets::pill_width(&painter,label,true,30.)+185. <= inner.width();
        let btn = pos2(inner.right() - widgets::pill_width(&painter,label,icon,30.), cy);
        let mut available = btn.x-10.;
        if busy {
            let percent = ed.recognition.as_ref().map_or(63,|job|job.progress());
            let status = if percent>0 {format!("Qwen3-ASR  ·  {percent}%")} else {"Qwen3-ASR".into()};
            let text = painter.text(pos2(available-5.,cy),Align2::RIGHT_CENTER,status,theme::sans(12.5),ICE);
            let centre = pos2(text.left()-17.,cy);
            let angle = ui.input(|i|i.time) as f32 * 4.5;
            for k in 0..18 {
                let arc = |i:i32| centre + egui::Vec2::angled(angle+i as f32*0.29)*7.;
                painter.line_segment([arc(k),arc(k+1)],Stroke::new(2.2_f32,alpha(ICE,(k+2) as f32/20.)));
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(32));
            available = centre.x-17.;
        } else if ready {
            let align = tr("仅对时");
            let x = available-widgets::pill_width(&painter,align,false,30.);
            if widgets::pill(ui,"asr-align",pos2(x,cy),30.,None,align,Pill::On,!tapping)
                .0.on_hover_text(tr("保留文字，按识别人声重新对齐时间。可撤销。")).clicked()
                && !ed.align_transcript(&song.melody,duration) {
                ed.note=Some(tr("可靠匹配不足，已保留原时间。").into());
            }
            if widgets::glyph(ui,"discard-asr",pos2(x-19.,cy),16.,&icons::CLOSE,false,true,DIM,tr("取消")).clicked(){
                ed.transcript=None;
            }
            available = x-38.;
        } else {
            let width = (available-inner.left()-6.).clamp(92.,120.);
            let rect = Rect::from_min_size(pos2(available-width,cy-15.),vec2(width,30.));
            asr_language(ui,rect,&mut ed.language,!tapping,demo==Some("lyrics-language"));
            available = rect.left()-8.;
        }
        let name = tr("文字");
        if inner.left()+widgets::text_width(&painter,name,theme::bold(15.)) <= available {
            let title = painter.text(pos2(inner.left(),cy), Align2::LEFT_CENTER, name, theme::bold(15.0), TEXT);
            ui.interact(title, ui.id().with("lyr-text-title"), Sense::hover()).on_hover_text(tr("一行一句。【副歌】这类段落标记和「作词：」这类署名不计时，也不会保存。"));
        }
        let auto_fill = !tapping && ed.transcript.is_some() && ed.text.trim().is_empty();
        let apply = widgets::pill(ui, "transcribe", btn, 30., icon.then_some(&icons::WAND), label, if busy || ready {Pill::Frost} else {Pill::On}, !tapping).0;
        if let Some(text) = &ed.transcript {
            apply.clone().on_hover_text(text.lines().take(6).collect::<Vec<_>>().join("\n"));
        }
        // Start, with the folder of the model files if one was chosen now.
        let mut recognise: Option<Option<std::path::PathBuf>> = None;
        if apply.clicked() || auto_fill {
            if busy { ed.recognition = None; ed.note = None; }
            else if let Some(lrc) = ed.transcript.take() {
                if let Ok(lyrics) = ams_sing::parse_lrc(&lrc, "Qwen3-ASR-1.7B") {
                    ed.snapshot();
                    ed.lines = lyrics.lines.iter().map(|l| Line::new(&l.text,Some(l.start))).collect();
                    ed.text = join(&ed.lines);
                    ed.read = ed.text.clone();
                    ed.source = "Qwen3-ASR-1.7B".into();
                    ed.dirty = true;
                    ed.note = Some(tr("已识别人声，请校对后保存。").into());
                }
            } else {
                if self.writer.busy_for_asr() || self.job.is_some() || self.stems.busy() || crate::lyric_tools::recognizing() {
                    ed.note = Some(tr("请等待当前模型任务结束。").into());
                } else {
                    match crate::lyric_tools::recognizer() {
                        Recognizer::Ready => recognise = Some(None),
                        missing => ed.missing = Some(missing),
                    }
                }
            }
        }
        let mut well_top = inner.top() + 37.0;
        let missing = match demo {
            Some("lyrics-no-runtime") => Some(Recognizer::NoRuntime),
            Some("lyrics-no-model") => Some(Recognizer::NoModel),
            _ => ed.missing.filter(|_| !busy && !ready),
        };
        if let Some(missing) = missing {
            let (height, pressed) = missing_strip(ui, pos2(inner.left(), well_top), inner.width(), missing);
            well_top += height + 10.0;
            match pressed {
                Some(Pressed::Close) => ed.missing = None,
                Some(Pressed::Folder) => if let Some(folder) = rfd::FileDialog::new().set_title(tr("选择包含 Qwen3-ASR-1.7B Q8_0 和 mmproj 的文件夹")).pick_folder() {
                    if crate::lyric_tools::holds(&folder, &crate::lyric_tools::ASR_WEIGHTS) {
                        recognise = Some(Some(folder));
                    } else {
                        ed.note = Some(tr("所选文件夹缺少歌词识别所需的模型文件。").into());
                    }
                },
                None => {}
            }
        }
        if let Some(selected) = recognise {
            (ed.note, ed.missing) = (None, None);
            ed.recognition = Some(crate::lyric_tools::Task::recognize(ctx.clone(),
                song.dir.asset_path(&song.parts.vocals), ed.language, selected, self.writer.yield_for_asr()));
        }
        let well = Rect::from_min_max(pos2(inner.left(), well_top), inner.max);
        theme::well(&painter, well, 14.0);
        let mut area = child(ui, well.shrink2(vec2(12.0, 10.0)), "lyr-text");
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut area, |ui| {
            let size = vec2(ui.available_width(), (well.height() - 22.0).max(40.0));
            let edit = egui::TextEdit::multiline(&mut ed.text)
                .font(theme::sans(15.0).at(&hand))
                .text_color(TEXT)
                .frame(false)
                .min_size(size)
                .desired_width(size.x)
                .hint_text(RichText::new(tr("把歌词粘贴到这里，一行一句。")).color(FAINT))
                .interactive(!tapping);
            ui.add(edit);
        });

        theme::glass(&painter, list_card, 22.0);
        let inner = list_card.shrink(18.0);
        let title = painter.text(pos2(inner.left(),inner.top()+11.), Align2::LEFT_CENTER, tr("时间"), theme::bold(15.0), TEXT);
        let total = ed.sung().count();
        let untimed = ed.sung().filter(|(_, l)| l.start.is_none()).count();
        let (summary, colour) = match (total, untimed) {
            (0, _) => (String::new(), DIM),
            (n, 0) => (tf!("{n} 句", n = n), DIM),
            (n, m) => (tf!("{n} 句 · {m} 句还没有时间", n = n, m = m), WARN),
        };
        painter.text(pos2(title.right() + 12.0, inner.top() + 11.0), Align2::LEFT_CENTER, summary, theme::sans(12.0), colour);
        ui.interact(title, ui.id().with("lyr-time-title"), Sense::hover()).on_hover_text(tr("点时间从那里播放 · ± 微调 0.1 秒 · 旗子定在播放位置"));
        let list = Rect::from_min_max(pos2(inner.left(), inner.top() + 37.0), inner.max);
        if !ed.lines.is_empty() {
            let follow = if tapping { ed.tapping } else if playing { current } else { None };
            let pointer_on_list = ui.rect_contains_pointer(list);
            let time_width = widgets::pill_width(&painter, "0:00.00", false, 26.0) + 8.0;
            let mut scrolled = ed.scrolled_to;
            let mut rows = child(ui, list, "lyr-list");
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut rows, |ui| {
                for (i, line) in ed.lines.iter().enumerate() {
                    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, 36.0), Sense::hover());
                    if follow == Some(i) && scrolled != Some(i) && !pointer_on_list {
                        ui.scroll_to_rect(row, Some(Align::Center));
                        scrolled = Some(i);
                    }
                    // Allocate every row for scroll/follow, shape only visible text.
                    if !ui.is_rect_visible(row) { continue; }
                    let p = ui.painter().clone();
                    let y = row.center().y;
                    if current == Some(i) {
                        p.rect_filled(row.shrink2(vec2(0.0, 2.0)), 10.0, white(16));
                        p.rect_filled(Rect::from_min_max(pos2(row.left(), y - 9.0), pos2(row.left() + 3.0, y + 9.0)), 1.5, PEACH);
                    }
                    if ed.tapping == Some(i) {
                        p.rect_stroke(row.shrink2(vec2(1.0, 2.0)), 10.0, Stroke::new(1.3_f32, PEACH), StrokeKind::Inside);
                    }
                    let bad = ed.out_of_order(i);
                    p.text(pos2(row.left() + 30.0, y), Align2::RIGHT_CENTER, format!("{}", i + 1), theme::sans(11.5), if bad { BAD } else { FAINT });
                    let words_left = row.left() + 40.0 + time_width + 96.0;
                    let words_at = |left: f32, size: f32, ink: egui::Color32| {
                        let width = row.right() - left - 6.0;
                        let words = widgets::whole(&p, &line.text, theme::sans(size).at(&hand), 9.0, ink, vec2(width, 35.0))
                            .unwrap_or_else(|| widgets::wrap(&p, &line.text, theme::sans(6.0).at(&hand), ink, width));
                        p.galley(pos2(left, y - words.size().y * 0.5), words, ink);
                    };
                    if !line.sung {
                        p.text(pos2(row.left() + 46.0, y), Align2::LEFT_CENTER, tr("不计时"), theme::sans(12.0), FAINT);
                        words_at(words_left, 14.0, FAINT);
                        continue;
                    }
                    match line.start {
                        Some(start) => {
                            let response = widgets::pill(ui, ("lyr-time", i), pos2(row.left() + 40.0, y), 26.0, None, &stamp(start), Pill::Frost, !tapping).0;
                            let response = if bad { response.on_hover_text(tr("这一句不晚于上一句，请调整")) } else { response };
                            if response.clicked() {
                                todo.push(Do::PlayFrom(start));
                                clicked = true;
                            }
                        }
                        None => {
                            p.text(pos2(row.left() + 50.0, y), Align2::LEFT_CENTER, tr("未定时"), theme::sans(12.5), WARN);
                        }
                    }
                    let cx = row.left() + 40.0 + time_width;
                    let timed = line.start.is_some() && !tapping;
                    if widgets::glyph(ui, ("lyr-earlier", i), pos2(cx + 14.0, y), 12.0, &icons::MINUS, false, timed, egui::Color32::WHITE, tr("早 0.1 秒")).clicked() {
                        todo.push(Do::Nudge(i, -0.1));
                        clicked = true;
                    }
                    if widgets::glyph(ui, ("lyr-later", i), pos2(cx + 42.0, y), 12.0, &icons::PLUS, false, timed, egui::Color32::WHITE, tr("晚 0.1 秒")).clicked() {
                        todo.push(Do::Nudge(i, 0.1));
                        clicked = true;
                    }
                    if widgets::glyph(ui, ("lyr-now", i), pos2(cx + 72.0, y), 14.0, &icons::FLAG, false, !tapping, egui::Color32::WHITE, tr("把这一句定在现在的播放位置")).clicked() {
                        todo.push(Do::SetNow(i));
                        clicked = true;
                    }
                    let colour = if current == Some(i) { egui::Color32::WHITE } else { TEXT };
                    words_at(words_left, 14.5, colour);
                }
            });
            ed.scrolled_to = scrolled;
        }

        // Along the bottom: playing, estimating, tapping, undoing.
        let bar = Rect::from_min_max(pos2(left, bar_top), pos2(right, full.bottom() - 26.0));
        theme::glass(&painter, bar, 25.0);
        let y = bar.center().y;
        let (icon, tip) = if playing { (&icons::PAUSE, tr("暂停（空格）")) } else { (&icons::PLAY, tr("播放（空格）")) };
        if widgets::glyph(ui, "lyr-play", pos2(bar.left() + 34.0, y), 22.0, icon, true, !tapping, egui::Color32::WHITE, tip).clicked() {
            todo.push(Do::TogglePlay);
            clicked = true;
        }
        painter.text(pos2(bar.left() + 62.0, y), Align2::LEFT_CENTER, format!("{} / {}", clock(heard), clock(duration)), theme::sans(13.0), DIM);
        let actions_left = bar.left() + 190.0;
        match ed.tapping {
            Some(i) => {
                let label = painter.text(pos2(actions_left, y), Align2::LEFT_CENTER, tf!("听到第 {n} 句开口时按空格", n = i + 1), theme::bold(15.0), PEACH);
                let stop = tr("停止打拍（Esc）");
                let stop_width = widgets::pill_width(&painter, stop, false, 34.0);
                let back = tr("退回一句（Backspace）");
                let back_width = widgets::pill_width(&painter, back, false, 34.0);
                let stop_x = bar.right() - 16.0 - stop_width;
                if widgets::pill(ui, "lyr-stop", pos2(stop_x, y), 34.0, None, stop, Pill::Frost, true).0.clicked() {
                    todo.push(Do::StopTap);
                    clicked = true;
                }
                if widgets::pill(ui, "lyr-back", pos2(stop_x - 8.0 - back_width, y), 34.0, None, back, Pill::Ghost, !ed.taps.is_empty()).0.clicked() {
                    todo.push(Do::TapBack);
                    clicked = true;
                }
                let room = stop_x - 8.0 - back_width - label.right() - 30.0;
                if room > 60.0 {
                    let words = tf!("「{line}」", line = ed.lines[i].text);
                    if let Some(words) = widgets::whole(&painter, &words, theme::sans(14.0).at(&hand), 9.0, DIM, vec2(room, 44.0)) {
                        painter.galley(pos2(label.right() + 14.0, y - words.size().y * 0.5), words, DIM);
                    }
                }
            }
            None => {
                let has_melody = song.melody.voiced_frames() > 0;
                let label = if ed.has_timed() && ed.has_untimed() { tr("补齐没有时间的句子") } else if ed.has_timed() { tr("按旋律重排") } else { tr("按旋律排时间") };
                let (place, width) = widgets::pill(ui, "lyr-place", pos2(actions_left, y), 36.0, Some(&icons::WAND), label, Pill::Frost, has_melody && total > 0);
                let tip = if has_melody { tr("按原唱旋律的乐句估计每一句从哪里开始。句与句之间有停顿时很准；一句紧接一句时可能错位，请播放检查。") } else { tr("这首歌没有提取到旋律，没法按旋律排；可以打拍定时。") };
                if place.on_hover_text(tip).clicked() {
                    todo.push(Do::Place);
                    clicked = true;
                }
                let (tap, _) = widgets::pill(ui, "lyr-tap", pos2(actions_left + width + 10.0, y), 36.0, Some(&icons::DOT), tr("打拍定时"), Pill::Peach, total > 0);
                if tap.on_hover_text(tr("从播放位置之后的那一句开始：边听边在每一句开口时按空格。按下的时间会自动对到附近的开口处。")).clicked() {
                    todo.push(Do::StartTap);
                    clicked = true;
                }
                let undo = tr("撤销");
                let undo_width = widgets::pill_width(&painter, undo, true, 34.0);
                if let Some((label, form)) = ed.other_script() {
                    let left = bar.right() - 16.0 - undo_width - 8.0 - widgets::pill_width(&painter, label, false, 34.0);
                    if widgets::pill(ui, "lyr-script", pos2(left, y), 34.0, None, label, Pill::Ghost, true).0.on_hover_text(tr("只改这份歌词的字形，时间不变，可撤销。")).clicked() {
                        todo.push(Do::Convert(form));
                        clicked = true;
                    }
                }
                if widgets::pill(ui, "lyr-undo", pos2(bar.right() - 16.0 - undo_width, y), 34.0, Some(&icons::UNDO), undo, Pill::Ghost, !ed.undo.is_empty()).0.on_hover_text(tr("撤销（Ctrl+Z）")).clicked() {
                    todo.push(Do::Undo);
                    clicked = true;
                }
            }
        }

        // Keys, when no text is being typed.
        if !ctx.wants_keyboard_input() {
            let (space, back, escape, undo) = ctx.input(|i| (i.key_pressed(Key::Space), i.key_pressed(Key::Backspace), i.key_pressed(Key::Escape), i.modifiers.command && i.key_pressed(Key::Z)));
            if space {
                todo.push(if tapping { Do::Tap } else { Do::TogglePlay });
            }
            if tapping && back {
                todo.push(Do::TapBack);
            }
            if tapping && escape {
                todo.push(Do::StopTap);
            }
            if !tapping && undo {
                todo.push(Do::Undo);
            }
        }

        let mut close = false;
        let mut info = ed.note.take();
        let mut error = None;
        for action in todo {
            match action {
                Do::Save => match ed.problem() {
                    Some(problem) => error = Some(problem),
                    None => {
                        let lyrics = ed.to_lyrics(&song.melody, duration);
                        let n = lyrics.as_ref().map_or(0, |l| l.lines.len());
                        match song.set_lyrics(lyrics) {
                            Ok(()) => {
                                close = true;
                                info = Some(if n == 0 { tr("歌词已清空。").to_string() } else { tf!("已保存 {n} 句歌词。", n = n) });
                            }
                            Err(e) => error = Some(tf!("歌词没有保存成功：{e}", e = e)),
                        }
                    }
                },
                Do::Cancel => close = true,
                Do::Import => {
                    if let Some(file) = rfd::FileDialog::new().add_filter(tr("歌词"), &["lrc", "srt", "txt"]).set_title(tr("选择歌词文件（LRC、SRT 或 TXT）")).pick_file() {
                        match ed.load(&file, &song.melody) {
                            Ok(message) => info = Some(message),
                            Err(e) => error = Some(tf!("歌词导入失败：{e}", e = e)),
                        }
                    }
                }
                Do::Export => match (ed.problem(), ed.to_lyrics(&song.melody, duration)) {
                    (Some(problem), _) => error = Some(problem),
                    (None, None) => error = Some(tr("还没有歌词可以导出。").to_string()),
                    (None, Some(lyrics)) => {
                        let folder = crate::works::Works::folder(&self.env.library);
                        let _ = std::fs::create_dir_all(&folder);
                        let name = format!("{}.lrc", song.name());
                        if let Some(path) = rfd::FileDialog::new().set_directory(&folder).set_file_name(name).add_filter("LRC", &["lrc"]).save_file() {
                            match write_lrc(&path, song.name(), &lyrics) {
                                Ok(()) => info = Some(tf!("已导出到 {file}。", file = path.display())),
                                Err(e) => error = Some(tf!("导出失败：{e}", e = e)),
                            }
                        }
                    }
                },
                Do::Place => match ed.place(&song.melody, duration) {
                    Ok(message) => info = Some(message),
                    Err(message) => error = Some(message),
                },
                Do::StartTap => {
                    if ed.start_tapping(heard) {
                        song.stop_preview();
                        if song.deck.ended() {
                            song.deck.seek(0.0);
                        }
                        song.deck.play();
                    }
                }
                Do::Tap => {
                    ed.tap(heard, &song.melody);
                    if ed.tapping.is_none() {
                        info = Some(tr("每一句都有时间了。从头播放检查一遍，不准的再微调。").to_string());
                    }
                }
                Do::TapBack => {
                    if let Some(at) = ed.tap_back() {
                        song.deck.seek(at);
                    }
                }
                Do::StopTap => ed.tapping = None,
                Do::Undo => ed.step_back(),
                Do::Convert(form) => ed.convert_script(form),
                Do::TogglePlay => {
                    if playing {
                        song.deck.pause();
                    } else {
                        song.stop_preview();
                        if song.deck.ended() {
                            song.deck.seek(0.0);
                        }
                        song.deck.play();
                    }
                }
                Do::Seek(t) => song.deck.seek(t),
                Do::PlayFrom(t) => {
                    song.stop_preview();
                    song.deck.seek((t - 1.0).max(0.0));
                    song.deck.play();
                }
                Do::Nudge(i, secs) => ed.nudge(i, secs),
                Do::SetNow(i) => ed.set(i, heard),
                Do::DragStart(i) => {
                    ed.snapshot();
                    ed.dragging = Some(i);
                }
                Do::DragTo(i, t) => ed.drag(i, t),
                Do::DragEnd => ed.dragging = None,
            }
        }
        // A key that was clicked keeps the keyboard otherwise, and the next
        // space would press it again instead of tapping.
        if clicked {
            ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        if close {
            song.apply_gains(&self.settings);
        } else {
            self.lyrics = Some(ed);
        }
        if let Some(text) = info {
            self.info(text);
        }
        if let Some(text) = error {
            self.error(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(spec: &[(&str, Option<f64>)]) -> Vec<Line> {
        spec.iter().map(|(t, s)| Line::new(t, *s)).collect()
    }

    #[test]
    fn edited_text_keeps_the_times_it_can() {
        let old = lines(&[("一", Some(1.0)), ("二", Some(2.0)), ("三", Some(3.0)), ("四", Some(4.0))]);
        // A typo fixed in line two, a line added after three, four kept.
        let new = reread(&old, &["一", "贰", "三", "三点五", "四"]);
        let got: Vec<(&str, Option<f64>)> = new.iter().map(|l| (l.text.as_str(), l.start)).collect();
        assert_eq!(got, vec![("一", Some(1.0)), ("贰", Some(2.0)), ("三", Some(3.0)), ("三点五", None), ("四", Some(4.0))]);
        // A line split in two: the first half keeps the time.
        let split = reread(&old, &["一", "二上", "二下", "三", "四"]);
        assert_eq!((split[1].start, split[2].start), (Some(2.0), None));
        // Lines removed.
        assert_eq!(reread(&old, &["一", "四"]).iter().map(|l| l.start).collect::<Vec<_>>(), vec![Some(1.0), Some(4.0)]);
    }

    #[test]
    fn marks_and_credits_are_not_sung() {
        for text in ["【副歌】", "[Chorus]", "作词：某人", "作曲 : 某人", "作詞作曲：某人", "錄音：某人", "詞曲：某人", "監製：某人", "Lyrics: someone", "작사: 누군가", "Paroles\u{a0}: quelqu’un", "Text: jemand"] {
            assert!(is_mark(text), "{text}");
        }
        for text in ["把晚风折成一只纸船", "时间：是一条河", "[00:12.00]不是标记吗", "Oh: yeah"] {
            assert!(!is_mark(text), "{text}");
        }
        assert!(looks_like_lrc("[ti:歌]\n[00:01.00]一\n[00:02.50]二\n"));
        assert!(!looks_like_lrc("【副歌】\n一\n二"));
    }

    #[test]
    fn aligns_human_lines_in_order_without_replacing_text() {
        let mut ed = editor(&[("[Verse]",None),("Hold the light!",Some(0.1)),("走在星光里",None),("Hold the light!",None)]);
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![60.; 1000], confidence: vec![1.;1000] };
        let original = ed.text.clone();
        ed.transcript = Some("[00:01.20]hold the Light\n[00:04.50]走在星光里\n[00:07.12]Hold the light".into());
        assert!(ed.align_transcript(&melody,10.));
        assert_eq!(ed.text,original);
        assert_eq!(ed.lines.iter().map(|l|l.start).collect::<Vec<_>>(),[None,Some(1.2),Some(4.5),Some(7.12)]);
        ed.step_back();
        assert_eq!(ed.lines[1].start,Some(0.1));
        ed.transcript = Some("[00:01.20]nothing\n[00:02.30]matches".into());
        assert!(!ed.align_transcript(&melody,10.));
        assert_eq!(ed.lines[1].start,Some(0.1));
    }

    /// Without the recogniser the page says so and offers no folder; where
    /// only the model is missing it says which files, and only its own key
    /// asks for a folder.
    #[test]
    fn a_missing_recogniser_is_said_in_the_page() {
        let _language = crate::lang::IN_USE.read().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        theme::setup(&ctx, crate::lang::current());
        let frame = |missing, events: Vec<egui::Event>| {
            let input = egui::RawInput { events, screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(420.0, 300.0))), ..Default::default() };
            let mut got = (0.0, None);
            let out = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| got = missing_strip(ui, pos2(20.0, 20.0), 367.0, missing));
            });
            let texts: Vec<_> = out.shapes.into_iter().filter_map(|s| if let egui::Shape::Text(t) = s.shape { Some((t.galley.text().replace('\n', ""), t.pos + t.galley.size() * 0.5)) } else { None }).collect();
            (got, texts)
        };
        let click = |missing, pos| {
            let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            frame(missing, vec![egui::Event::PointerMoved(pos)]);
            frame(missing, vec![button(true)]);
            frame(missing, vec![button(false)]).0.1
        };
        frame(Recognizer::NoRuntime, vec![]);
        let ((_, pressed), texts) = frame(Recognizer::NoRuntime, vec![]);
        assert_eq!(pressed, None);
        assert!(texts[0].0.contains("未安装歌词识别组件") && texts.iter().all(|t| !t.0.contains("文件夹")));
        let ((height, pressed), texts) = frame(Recognizer::NoModel, vec![]);
        assert_eq!(pressed, None, "no folder is asked for by itself");
        for (file, _) in crate::lyric_tools::ASR_WEIGHTS { assert!(texts[0].0.contains(file), "{file}"); }
        assert!(texts[0].0.contains("2.5 GB"));
        let key = texts.iter().find(|t| t.0 == "选择文件夹").expect("the key").1;
        assert!(key.y < 20.0 + height);
        assert_eq!(click(Recognizer::NoModel, key), Some(Pressed::Folder));
        assert_eq!(click(Recognizer::NoRuntime, pos2(20.0 + 367.0 - 17.0, 37.0)), Some(Pressed::Close));
    }

    /// Words in Traditional are found in what the recogniser heard, which
    /// may be in Simplified, and the other way round; they are not changed.
    #[test]
    fn aligns_across_the_two_chinese_scripts() {
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![60.; 1000], confidence: vec![1.;1000] };
        let traditional = ["頭髮亂了還沒發現", "妳聽見鐘聲嗎", "這裡還為妳點著燈"];
        let simplified = ["头发乱了还没发现", "你听见钟声吗", "这里还为你点着灯"];
        for (mine, heard) in [(traditional, simplified), (simplified, traditional)] {
            let mut ed = editor(&mine.map(|line| (line, None)));
            ed.transcript = Some(format!("[00:01.20]{}\n[00:04.50]{}\n[00:07.12]{}", heard[0], heard[1], heard[2]));
            assert!(ed.align_transcript(&melody, 10.), "{mine:?}");
            assert_eq!(ed.lines.iter().map(|l| (l.text.as_str(), l.start)).collect::<Vec<_>>(), [(mine[0], Some(1.2)), (mine[1], Some(4.5)), (mine[2], Some(7.12))]);
        }
    }

    fn editor(spec: &[(&str, Option<f64>)]) -> LyricsEditor {
        let lines = lines(spec);
        let text = join(&lines);
        LyricsEditor { recognition: None, missing: None, transcript: None, language: "auto", read: text.clone(), text, lines, tapping: None, taps: Vec::new(), undo: Vec::new(), typed: None, view_start: 0.0, dragging: None, dirty: false, source: String::new(), stretches: Vec::new(), scrolled_to: None, note: None }
    }

    #[test]
    fn tapping_along_and_stepping_back() {
        let melody = PitchTrack::default();
        let mut ed = editor(&[("【前奏】", None), ("一", None), ("二", Some(9.0)), ("三", Some(9.5))]);
        assert!(ed.start_tapping(0.0));
        assert_eq!(ed.tapping, Some(1), "marks are skipped");
        ed.tap(5.0, &melody);
        assert_eq!(ed.lines[1].start, Some(4.95));
        ed.tap(9.6, &melody);
        // Line three started before the new time of line two: cleared.
        assert_eq!((ed.lines[2].start, ed.lines[3].start, ed.tapping), (Some(9.55), None, Some(3)));
        assert!((ed.tap_back().unwrap() - 6.6).abs() < 1e-9);
        assert_eq!((ed.lines[2].start, ed.lines[3].start, ed.tapping), (Some(9.0), Some(9.5), Some(2)));
        ed.tap(9.2, &melody);
        ed.tap(11.0, &melody);
        assert_eq!(ed.tapping, None, "done after the last line");
        assert_eq!(ed.problem(), None);
        ed.step_back();
        assert_eq!(ed.lines[1].start, None, "undo goes back to before the tapping");
    }

    #[test]
    fn undo_import_restores_the_original_source() {
        let mut ed = editor(&[("original", Some(0.5))]);
        ed.source = "track.lrc".into();
        ed.snapshot();
        ed.source = "Qwen3-ASR-1.7B".into();
        ed.text.clear();
        ed.step_back();
        assert_eq!(ed.source,"track.lrc");
        assert_eq!(ed.lines[0].start,Some(0.5));
        assert_eq!(ed.text,"original");
    }

    #[test]
    fn chinese_words_change_script_only_when_asked_and_can_be_undone() {
        let before = [("春天的风吹过头发", Some(1.25)), ("【副歌】", None), ("我们在这里等", Some(4.5))];
        let mut ed = editor(&before);
        let (_, form) = ed.other_script().expect("Simplified words can become Traditional");
        assert!(form.traditional());
        ed.convert_script(form);
        assert_eq!(ed.text, "春天的風吹過頭髮\n【副歌】\n我們在這裡等");
        assert_eq!(ed.lines.iter().map(|l| (l.text.as_str(), l.start)).collect::<Vec<_>>(),
            [("春天的風吹過頭髮", Some(1.25)), ("【副歌】", None), ("我們在這裡等", Some(4.5))]);
        // The next frame must not take it for typing and read it anew.
        ed.sync();
        assert_eq!((ed.lines[0].start, ed.undo.len(), ed.dirty), (Some(1.25), 1, true));
        assert_eq!(ed.other_script().map(|(_, form)| form.traditional()), Some(false));
        ed.step_back();
        assert_eq!(ed.text, "春天的风吹过头发\n【副歌】\n我们在这里等");
        assert_eq!(ed.lines[2].start, Some(4.5));
        // Not offered for other languages, kanji or not.
        for words in ["今日の海は静かだ", "오늘 바다는 고요해", "The sea is calm today", "Das Meer ist heute still", ""] {
            assert!(editor(&[(words, Some(1.0))]).other_script().is_none(), "{words}");
        }
    }

    /// The lines and the text are converted alike, each line as part of the
    /// song: only the Cantonese ones around it tell that
    /// this 晒 is not 曬.
    #[test]
    fn the_script_key_reads_the_song_as_a_whole() {
        let mut ed = editor(&[("我哋喺度唱歌", Some(1.0)), ("今晚松晒领带", Some(4.0)), ("佢话唔会返嚟", Some(8.0))]);
        ed.convert_script(Form::HongKong);
        assert_eq!(ed.text, "我哋喺度唱歌\n今晚鬆晒領帶\n佢話唔會返嚟");
        assert_eq!(ed.lines.iter().map(|line| line.text.as_str()).collect::<Vec<_>>().join("\n"), ed.text);
    }

    #[test]
    fn the_keys_along_the_bottom_fit_in_every_language() {
        for lang in crate::lang::Lang::ALL {
            let ctx = egui::Context::default();
            theme::setup(&ctx, lang);
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                let painter = ctx.debug_painter();
                let width = |text: &'static str, icon: bool, height: f32| widgets::pill_width(&painter, lang.text(text), icon, height);
                let place = ["补齐没有时间的句子", "按旋律重排", "按旋律排时间"].map(|t| width(t, true, 36.0)).into_iter().fold(0.0, f32::max);
                let script = width("转为繁体", false, 34.0).max(width("转为简体", false, 34.0));
                // The smallest window is 1120 wide, less a margin each side.
                let used = 190.0 + place + 10.0 + width("打拍定时", true, 36.0) + 10.0 + script + 8.0 + width("撤销", true, 34.0) + 16.0;
                assert!(used <= 1120.0 - 64.0, "{lang:?}: {used}");
            });
        }
    }

    #[test]
    fn a_long_line_is_shown_whole_or_not_at_all() {
        let ctx = egui::Context::default();
        theme::setup(&ctx, crate::lang::current());
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let painter = ctx.debug_painter();
            let line = "Und der Wind trägt meine Worte über das Meer zu dir";
            for width in [40.0, 90.0, 160.0, 400.0] {
                let Some(laid) = widgets::whole(&painter, line, theme::sans(12.5), 9.5, TEXT, vec2(width, 30.0)) else {
                    assert!(width < 160.0, "{width}");
                    continue;
                };
                let shown: String = laid.rows.iter().map(|r| r.text()).collect();
                assert_eq!(shown.split_whitespace().collect::<String>(), line.split_whitespace().collect::<String>());
                assert!(laid.size().x <= width + 0.5 && laid.size().y <= 30.0);
            }
        });
    }

    #[test]
    fn problems_block_saving() {
        let ed = editor(&[("一", Some(1.0)), ("二", None)]);
        assert!(ed.problem().unwrap().contains('1'));
        let ed = editor(&[("一", Some(3.0)), ("作词：某人", None), ("二", Some(2.0))]);
        assert!(ed.problem().unwrap().contains('3'), "{:?}", ed.problem());
        let ed = editor(&[("作词：某人", None)]);
        assert_eq!(ed.problem(), None);
        assert!(ed.to_lyrics(&PitchTrack::default(), 60.0).is_none(), "nothing sung: the lyrics are removed");
    }

    #[test]
    fn reads_real_lrc_and_srt_timestamps_in_the_editor() {
        let temp = tempfile::tempdir().unwrap();
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., confidence: vec![], midi: vec![] };
        for (name, text) in [("song.lrc", "[00:01.72]窗边的雨声\n[00:04.240]慢慢停下"),
            ("song.srt","1\n00:00:01,720 --> 00:00:03,000\n窗边的雨声\n\n2\n00:00:04,240 --> 00:00:06,000\n慢慢停下\n")] {
            let path = temp.path().join(name);
            std::fs::write(&path, text).unwrap();
            let mut ed = editor(&[]);
            ed.load(&path,&melody).unwrap();
            let result = ed.to_lyrics(&melody,10.).unwrap();
            assert_eq!(result.lines.len(), 2);
            for (line, start) in result.lines.iter().zip([1.72,4.24]) {
                assert!((line.start-start).abs() < 0.001);
            }
        }
    }

    #[test]
    fn lrc_files_written_for_players() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("夜航 - 我的演唱.lrc");
        let lyrics = Lyrics { lines: vec![LyricLine { start: 1.0, end: None, text: "一".into() }, LyricLine { start: 2.5, end: Some(4.0), text: "二".into() }], provenance: Provenance::User, source: String::new() };
        write_lrc(&path, "夜航 [demo]", &lyrics).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        let text = String::from_utf8(bytes[3..].to_vec()).unwrap();
        assert!(text.starts_with("[ti:夜航 demo]\n[00:01.00]一\n[00:02.50]二\n[00:04.00]\n"), "{text}");
        let again = ams_sing::parse_lyrics_file(&path).unwrap();
        assert_eq!(again.lines.len(), 2);
    }
}
