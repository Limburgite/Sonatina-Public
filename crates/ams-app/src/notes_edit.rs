//! The note editor of the tuning page: the take as notes on a piano roll.
//! Each note can be put on another pitch by dragging it up or down, moved
//! earlier or later by dragging it sideways, made longer or shorter by
//! dragging one of its ends, left exactly as sung, or given its own
//! vibrato, level and timbre. Notes that were not touched follow the
//! automatic correction chosen in the header.
//!
//! Changes are kept with the project (they belong to one take) and the
//! finished song is rebuilt in the background as soon as a control is let
//! go. A note can be split in two (each part then has its own target) and
//! notes sung without a pause joined into one; how each glides in from the
//! note before and how much slow drift is taken out of it can be set too.
//! All the notes, or the chosen ones, can be moved toward the timing of
//! the original singer (对齐原唱). Notes are drawn where they will be heard.

use crate::app::{child, clock, Act, App};
use crate::icons;
use crate::lang::{tk, tr};
use crate::pro::{block, card, chip_row, note as say, slider, stepper, TUNE_PRESETS};
use crate::river::{fold_to, note_name};
use crate::theme::{self, alpha, white, DIM, FAINT, ICE, PEACH, TEXT};
use crate::widgets::{self, Pill};
use crate::song::Song;
use ams_sing::align::timing::{self, Edge, TimeMap};
use ams_sing::align::{AlignOptions, Alignment};
use ams_sing::session::{edit_for, Note as SungNote, NoteEdit, EDIT_REACH_SECS, JOIN_GAP_SECS, MIN_NOTE_SECS};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CursorIcon, Key, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, Vec2};

/// Seconds the roll shows when it opens, and the limits of zooming.
const SPAN: f64 = 12.0;
const SPANS: (f64, f64) = (3.0, 60.0);
/// Steps back that are remembered.
const UNDO_STEPS: usize = 100;
/// A press this close to either end of a note takes that end.
const EDGE_POINTS: f32 = 6.0;
/// A drag in time comes to rest on a boundary of the original melody (or
/// back where it was sung) this close to it, unless Alt is held.
const SNAP_POINTS: f32 = 8.0;
/// How far a press in the middle of a note moves before it is known
/// whether it goes up and down (pitch) or sideways (time).
const AXIS_POINTS: f32 = 5.0;
/// One step of the timing buttons and keys.
const NUDGE_SECS: f64 = 0.01;
/// With the status under the title: how far the title goes up from the
/// middle of the header and the status down.
const TITLE_RAISED: f32 = 9.0;
const STATUS_LOWERED: f32 = 13.0;

#[derive(Default)]
pub(crate) struct NoteView {
    pub open: bool,
    /// Start (song seconds) of the chosen note.
    pub selected: Option<f64>,
    /// Self-check: choose the note with this index once the notes are known.
    pub pick: Option<usize>,
    /// Self-check: and put it this many semitones from where it is.
    pub pick_move: Option<f32>,
    /// Self-check: also choose this many notes after it, then "split" the
    /// chosen note in the middle or "merge" the chosen notes.
    pub pick_more: usize,
    pub pick_then: Option<&'static str>,
    /// Left edge of the roll in song seconds, and how many seconds it shows.
    from: f64,
    span: f64,
    /// The roll has been put on the first notes.
    placed: bool,
    /// Bring the chosen note into the roll.
    reveal: bool,
    /// Where listening starts: the last place heard or clicked.
    pub cursor: f64,
    drag: Option<Drag>,
    /// The other end of a run of chosen notes (start, song seconds), from
    /// Shift + click or Shift + arrow.
    range: Option<f64>,
    /// Where the chosen note would be split, while the pointer is on the
    /// button that does it.
    split_hint: Option<f64>,
    /// Why a split or a join just asked for cannot be done.
    refused: Option<&'static str>,
    /// The chosen note's edit while one of its controls is being moved.
    draft: Option<NoteEdit>,
    /// Whose steps these are ([`Song::history`]; 0: nobody's yet).
    history: u64,
    /// The edits before each change, newest last.
    undo: Vec<Vec<NoteEdit>>,
    redo: Vec<Vec<NoteEdit>>,
    /// A press in the middle of a note, its direction not known yet.
    grab: Option<Grab>,
    /// A note (or the chosen run) being moved in time, or an end of it.
    time: Option<TimeDrag>,
    /// The settings and actions of aligning to the original singer are
    /// shown, below the header button at `align_anchor`.
    pub align_open: bool,
    align_anchor: Option<Rect>,
    /// Where that panel was drawn.
    align_rect: Option<Rect>,
}

impl NoteView {
    pub fn set_open(&mut self, open: bool) {
        *self = NoteView { open, span: SPAN, history: self.history, undo: std::mem::take(&mut self.undo), redo: std::mem::take(&mut self.redo), selected: self.selected, ..Default::default() };
        self.reveal = self.selected.is_some();
    }

    /// Forget the history and the selection: they belong to one take of one
    /// song, and taking a step back in another would write the old take's
    /// edits over the new one's.
    pub fn forget(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.selected = None;
        self.draft = None;
        self.range = None;
    }

    /// The edits at hand are those of `history`: steps back that led to
    /// others are forgotten.
    pub fn belong_to(&mut self, history: u64) {
        if std::mem::replace(&mut self.history, history) != history && !(self.undo.is_empty() && self.redo.is_empty()) {
            self.forget();
        }
    }
}

/// A note being dragged up or down.
struct Drag {
    start: f64,
    /// Its pitch when the drag began, and how far the pointer has moved.
    base: f32,
    moved: f32,
}

/// A press in the middle of note `index` (which starts at `start` and is
/// shown at `base`), and how far the pointer has gone since.
struct Grab {
    index: usize,
    start: f64,
    base: f32,
    moved: Vec2,
}

/// Notes `first..=last` moved in time as a whole, or the start of `first`
/// or the end of `last`, by a drag on note `anchor`.
struct TimeDrag {
    first: usize,
    last: usize,
    anchor: usize,
    edge: Edge,
    /// How far the pointer has gone sideways (points).
    moved: f32,
    /// How far the edges may go (seconds), from when the drag began.
    reach: (f64, f64),
}

impl TimeDrag {
    /// Seconds moved, whole milliseconds within reach; when not `free`,
    /// on the nearest of `magnets` (times) within reach of the pointer,
    /// which is then the second value. `edge_now`: where the moving edge
    /// is heard before the drag.
    fn by(&self, secs_per_point: f64, free: bool, magnets: &[f64], edge_now: f64) -> (f64, Option<f64>) {
        let within = |secs: f64| secs.clamp(self.reach.0, self.reach.1);
        let raw = within((self.moved as f64 * secs_per_point * 1000.0).round() / 1000.0);
        if free {
            return (raw, None);
        }
        let near = SNAP_POINTS as f64 * secs_per_point;
        let target = edge_now + self.moved as f64 * secs_per_point;
        let nearest = magnets.iter().copied().filter(|m| (m - target).abs() <= near).min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()));
        match nearest {
            Some(m) if (within(m - edge_now) - (m - edge_now)).abs() < 1e-6 => (m - edge_now, Some(m)),
            _ => (raw, None),
        }
    }
}

impl Drag {
    /// Whole semitones; with `fine`, hundredths.
    fn pitch(&self, row: f32, fine: bool, range: (f32, f32)) -> f32 {
        let raw = self.base - self.moved / row;
        let snapped = if fine { (raw * 100.0).round() / 100.0 } else { raw.round() };
        snapped.clamp(range.0, range.1)
    }
}

pub(crate) enum Change {
    Set(NoteEdit),
    All(Vec<NoteEdit>),
    /// A note split or notes joined: all the edits after it.
    Layout(Vec<NoteEdit>),
    /// Notes (all, or the run given) moved toward the original singer's
    /// timing, or their timing back as sung.
    Align(Option<(usize, usize)>),
    AsSung(Option<(usize, usize)>),
    Undo,
    Redo,
    LoopSelection,
    /// Hear the take as sung (true) or as corrected.
    Compare(bool),
}

fn same(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

/// "A3", or "A3 −30 音分" when it is not on the note.
fn pitch_text(pitch: f32) -> String {
    let cents = ((pitch - pitch.round()) * 100.0).round() as i32;
    if cents == 0 {
        note_name(pitch)
    } else {
        tf!("{name} {cents} 音分", name = note_name(pitch), cents = format!("{cents:+}"))
    }
}

/// Song seconds at which the take begins (edits are kept in the take's
/// own time).
fn take_start(song: &Song) -> f64 {
    song.take.as_ref().map_or(0.0, |t| t.song_start_secs)
}

/// Whether `note` can be split at `at` (song seconds): both parts at least
/// as long as the shortest note the correction keeps.
fn can_split(note: &SungNote, at: f64) -> bool {
    at - note.start_secs >= MIN_NOTE_SECS - 1e-6 && note.end_secs - at >= MIN_NOTE_SECS - 1e-6
}

/// How note `i` of `notes`, heard at `heard[i]`, is read by the correction
/// (see [`timing::note_map`]): where a moment heard in it was sung, and
/// back.
fn note_map(notes: &[SungNote], heard: &[(f64, f64)], i: usize) -> TimeMap {
    let n = &notes[i];
    let runs_on = notes.get(i + 1).is_some_and(|next| timing::connected(n, next));
    timing::note_map((n.start_secs, n.end_secs), heard[i], runs_on)
}

/// Where note `i` (heard at `heard[i]`) is split, as sung (song seconds): at
/// `cursor`, a moment heard, when that is inside the note and leaves both
/// parts long enough, else in its middle as heard or, when that does not,
/// as sung. The cursor and the notes on the roll are where they are heard,
/// which a note moved or stretched in time is not where it was sung.
fn split_at(notes: &[SungNote], heard: &[(f64, f64)], i: usize, cursor: f64) -> f64 {
    let (n, (hs, he)) = (&notes[i], heard[i]);
    let map = note_map(notes, heard, i);
    [cursor, (hs + he) / 2.0]
        .into_iter()
        .filter(|t| (hs..he).contains(t))
        .map(|t| map.sung_at(t))
        .find(|at| can_split(n, *at))
        .unwrap_or((n.start_secs + n.end_secs) / 2.0)
}

/// Whole milliseconds, never −0.
fn whole_ms(secs: f64) -> f32 {
    let ms = (secs * 1000.0).round() as f32;
    if ms == 0.0 {
        0.0
    } else {
        ms
    }
}

/// [`split`] of note `i` of the song.
fn split_edits(song: &Song, heard: &[(f64, f64)], i: usize, at: f64) -> Result<Vec<NoteEdit>, &'static str> {
    split(&song.sung_notes, take_start(song), &song.edits, heard, i, at)
}

/// `edits` with note `i` of `notes` (song seconds, of a take that starts
/// at `base`; heard at `heard`) split at `at` (as sung), or why it cannot
/// be. The second part starts out as the note was (same pitch, same
/// settings) and is heard where the cut was heard, so a note moved or
/// stretched in time is cut where it is shown and nothing moves; next to
/// where two notes were joined, the join is taken back.
fn split(notes: &[SungNote], base: f64, edits: &[NoteEdit], heard: &[(f64, f64)], i: usize, at: f64) -> Result<Vec<NoteEdit>, &'static str> {
    let secs = at - base;
    let Some(note) = notes.get(i).filter(|n| can_split(n, at)) else {
        return Err(tk("离音的开头或结尾太近，不能在这里拆开。"));
    };
    if edits.iter().any(|e| e.split && (e.start_secs - secs).abs() < MIN_NOTE_SECS) {
        return Err(tk("离音的开头或结尾太近，不能在这里拆开。"));
    }
    let map = note_map(notes, heard, i);
    let shift = |sung: f64| whole_ms(map.heard_at(sung) - sung);
    let own = edit_for(edits, note.start_secs - base).copied().unwrap_or_default();
    let second = NoteEdit { start_secs: secs, split: true, joined: false, glide_ms: None, start_shift_ms: shift(at), ..own };
    let mut edits = edits.to_vec();
    match edits.iter().position(|e| e.joined && (e.start_secs - secs).abs() <= EDIT_REACH_SECS) {
        // The note that was joined on comes back where it is heard now, and
        // the pause before it (if any) moves with it.
        Some(k) => {
            let start = edits.remove(k).start_secs;
            edits.retain(|e| !(e.joined && (e.start_secs - secs).abs() <= EDIT_REACH_SECS));
            let moved = shift(start + base);
            let found = NoteEdit { start_secs: start, split: false, start_shift_ms: moved, ..second };
            let at = note.start_secs - base;
            let first = NoteEdit { end_shift_ms: moved, ..edit_for(&edits, at).copied().unwrap_or(NoteEdit { start_secs: at, ..Default::default() }) };
            edits.retain(|e| e.joined || (e.start_secs - at).abs() > EDIT_REACH_SECS);
            edits.extend([first, found].into_iter().filter(|e| !e.is_empty()));
        }
        None => edits.push(second),
    }
    edits.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    Ok(edits)
}

/// [`merged`] notes of the song.
fn merge_edits(song: &Song, run: &[SungNote]) -> Result<Vec<NoteEdit>, &'static str> {
    merged(run, take_start(song), &song.edits)
}

/// `edits` with the notes of `run` (song seconds, of a take that starts at
/// `base`; in order, at least two) joined into one, or why they cannot be.
/// A boundary made by a split goes with the split; one that was found is
/// marked joined. The joined note keeps the first note's changes and its
/// start, and ends where the last one did: that end is moved as the last
/// note's own end was (nothing when the next note's start owns it).
fn merged(run: &[SungNote], base: f64, edits: &[NoteEdit]) -> Result<Vec<NoteEdit>, &'static str> {
    if run.windows(2).any(|w| w[1].start_secs - w[0].end_secs > JOIN_GAP_SECS + 1e-6) {
        return Err(tk("中间有较长的停顿：只能合并连着唱的音。"));
    }
    let (Some(first), Some(last)) = (run.first(), run.last()) else { return Ok(edits.to_vec()) };
    let end_shift = edit_for(edits, last.start_secs - base).map_or(0.0, |e| e.end_shift_ms);
    let mut edits = edits.to_vec();
    for note in run.iter().skip(1) {
        let secs = note.start_secs - base;
        let split = edits.iter().any(|e| e.split && !e.joined && (e.start_secs - secs).abs() <= EDIT_REACH_SECS);
        edits.retain(|e| (e.start_secs - secs).abs() > EDIT_REACH_SECS);
        if !split {
            edits.push(NoteEdit { start_secs: secs, joined: true, ..Default::default() });
        }
    }
    let at = first.start_secs - base;
    let mut edit = edit_for(&edits, at).copied().unwrap_or(NoteEdit { start_secs: at, ..Default::default() });
    if edit.end_shift_ms != end_shift {
        edit.end_shift_ms = end_shift;
        edits.retain(|e| e.joined || (e.start_secs - at).abs() > EDIT_REACH_SECS);
        if !edit.is_empty() {
            edits.push(edit);
        }
    }
    edits.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    Ok(edits)
}

/// All the edits with `change` made to each note of `run`, as
/// [`Song::set_edit`] makes it to one (the joins inside the run stay).
fn run_edits(song: &Song, run: &[SungNote], change: impl Fn(&SungNote, NoteEdit) -> NoteEdit) -> Vec<NoteEdit> {
    let mut edits = song.edits.clone();
    for note in run {
        let edit = change(note, song.edit_of(note));
        edits.retain(|e| e.joined || (e.start_secs - edit.start_secs).abs() > EDIT_REACH_SECS);
        if !edit.is_empty() {
            edits.push(edit);
        }
    }
    edits.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    edits
}

/// The chosen notes as a range of indices: the chosen note and, after
/// Shift + click, everything up to the other end.
fn chosen_run(notes: &[SungNote], selected: Option<f64>, range: Option<f64>) -> Option<(usize, usize)> {
    let index = |at: Option<f64>| at.and_then(|s| notes.iter().position(|n| same(n.start_secs, s)));
    let a = index(selected)?;
    let b = index(range).unwrap_or(a);
    Some((a.min(b), a.max(b)))
}

/// `edits` with notes `first..=last` moved `by` seconds from where they are
/// heard now (`heard`), or only the start of `first` or the end of `last`.
/// A note sung straight into the next does not own its end: that follows
/// the next note's start, which is moved instead (see `timing`).
fn time_edits(song: &Song, edits: &[NoteEdit], heard: &[(f64, f64)], first: usize, last: usize, edge: Edge, by: f64) -> Vec<NoteEdit> {
    retimed(&song.sung_notes, take_start(song), edits, heard, (first, last), edge, by)
}

/// [`time_edits`] of `notes` (song seconds) of a take that starts at `base`.
fn retimed(notes: &[SungNote], base: f64, edits: &[NoteEdit], heard: &[(f64, f64)], (first, last): (usize, usize), edge: Edge, by: f64) -> Vec<NoteEdit> {
    let mut edits = edits.to_vec();
    let ms = whole_ms;
    let mut put = |i: usize, start: Option<f64>, end: Option<f64>| {
        let (Some(n), Some(&(hs, he))) = (notes.get(i), heard.get(i)) else { return };
        let at = n.start_secs - base;
        let mut edit = edit_for(&edits, at).copied().unwrap_or(NoteEdit { start_secs: at, ..Default::default() });
        if let Some(by) = start {
            edit.start_shift_ms = ms(hs + by - n.start_secs);
        }
        if let Some(by) = end {
            edit.end_shift_ms = ms(he + by - n.end_secs);
        }
        edits.retain(|e| e.joined || (e.start_secs - at).abs() > EDIT_REACH_SECS);
        if !edit.is_empty() {
            edits.push(edit);
        }
    };
    let connected = |i: usize| notes.get(i + 1).is_some_and(|next| timing::connected(&notes[i], next));
    match edge {
        Edge::Whole => {
            for i in first..=last {
                put(i, Some(by), (!connected(i)).then_some(by));
            }
        }
        Edge::Start => put(first, Some(by), None),
        Edge::End => {}
    }
    if edge != Edge::Start && connected(last) {
        put(last + 1, Some(by), None);
    } else if edge == Edge::End {
        put(last, None, Some(by));
    }
    edits.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    edits
}

/// "+40 ms", or "原位" for an edge where it was sung.
fn shift_text(secs: f64) -> String {
    if secs.abs() < 5e-4 {
        tr("原位").to_string()
    } else {
        format!("{:+.0} ms", secs * 1000.0)
    }
}

/// What aligning did, in a sentence.
fn aligned_text(found: &Alignment, asked: usize) -> String {
    let left = asked.saturating_sub(found.compared);
    match (found.moved, left) {
        (0, 0) => tf!("{n} 个音已经和原唱对齐，没有移动。", n = found.compared),
        (0, _) => tf!("没有移动：{n} 个音在原唱里找不到对得上的地方。", n = left),
        (moved, 0) => tf!("对齐了 {n} 个音，平均移动 {ms} 毫秒。", n = moved, ms = format!("{:.0}", found.mean_shift_secs * 1000.0)),
        (moved, _) => tf!("已对齐 {n} 个音，平均移动 {ms} 毫秒；{m} 个音在原唱中没有对应位置，未移动。", n = moved, ms = format!("{:.0}", found.mean_shift_secs * 1000.0), m = left),
    }
}

/// Where a note is shown and heard: where it was put by hand, as sung
/// when it is left alone, else where the automatic correction put it.
fn shown_pitch(note: &SungNote, edit: &NoteEdit) -> f32 {
    match (edit.bypass, edit.pitch) {
        (true, _) => note.sung,
        (false, Some(pitch)) => pitch,
        (false, None) => note.placed,
    }
}

/// Align the notes `run` to the original singer (`align`: what the button
/// says, and whether aligning moves anything), and, when they are
/// `retimed`, put them back as sung: one row when both fit, else two.
fn timing_pills(ui: &mut Ui, width: f32, id: &str, (align, can_align): (&str, bool), retimed: bool, run: (usize, usize), change: &mut Option<Change>) {
    let back = tr("还原时间");
    let painter = ui.painter().clone();
    let both = widgets::pill_width(&painter, align, false, 34.0) + 8.0 + widgets::pill_width(&painter, back, true, 34.0) <= width;
    let r = block(ui, width, 40.0);
    let (pill, used) = widgets::pill(ui, (id, "align"), pos2(r.left(), r.center().y), 34.0, None, align, Pill::Frost, can_align);
    let tip = if can_align { tr("移向原唱的时间。力度和最大移动量在上方的「对齐原唱」中设置。") } else { tr("力度为 0%：不会移动任何音。") };
    if pill.on_hover_text(tip).clicked() {
        *change = Some(Change::Align(Some(run)));
    }
    let at = if both {
        pos2(r.left() + used + 8.0, r.center().y)
    } else {
        let r = block(ui, width, 40.0);
        pos2(r.left(), r.center().y)
    };
    if widgets::pill(ui, (id, "back"), at, 34.0, Some(&icons::UNDO), back, Pill::Frost, retimed).0.on_hover_text(tr("位置和长度回到你唱的样子。")).clicked() {
        *change = Some(Change::AsSung(Some(run)));
    }
}

/// A line of the lyrics within `width`: whole, on one line or two, set
/// smaller if need be. `None` when even that does not fit.
fn words_in(painter: &egui::Painter, text: &str, width: f32) -> Option<std::sync::Arc<egui::Galley>> {
    [(11.5, 1), (10.5, 1), (9.5, 1), (10.5, 2), (9.5, 2)].into_iter().find_map(|(size, rows)| {
        let font = theme::sans(size);
        // Latin words are not broken in the middle.
        let whole = text.split_whitespace().all(|word| !word.is_ascii() || widgets::text_width(painter, word, font.clone()) <= width);
        let galley = widgets::wrap(painter, text, font, FAINT, width);
        (whole && galley.rows.len() <= rows && galley.size().x <= width + 0.5).then_some(galley)
    })
}

/// Taking everything back, when it is only an icon.
const RESET_ICON: f32 = 32.0;
/// Undo and redo: how large, from middle to middle, and the room around
/// the two.
const STEP_KEY: f32 = 30.0;
const STEP_PITCH: f32 = 33.0;
const STEP_ROOM: f32 = 6.0;
const STEPS_WIDTH: f32 = STEP_KEY + STEP_PITCH + 2.0 * STEP_ROOM;

/// How many notes were changed by hand, in a word or two.
fn changed_text(n: usize) -> String {
    if n == 1 { tr("手动改了 1 个音").to_string() } else { tf!("手动改了 {n} 个音", n = n) }
}

/// How the header of the note editor is laid out.
struct HeaderLayout {
    /// The way back shows its name (else only its arrow, the name on hover).
    named: bool,
    /// The status beside the title (`Some(false)`), under it, or nowhere.
    status_under: Option<bool>,
    /// The label before the modes shows.
    show_label: bool,
    /// Taking everything back shows its name (else only its icon).
    reset_named: bool,
    /// The place of the listen button: its longest words.
    listen_width: f32,
}

/// How the header fits `width` points, with the controls for a song when
/// there is one (`song`) and `edited` notes changed by hand. The room is
/// counted with the longest of the listen button's words and of the
/// statuses, so nothing moves when they change. Where the words are long,
/// the status goes under the title, then the label before the modes goes,
/// then the way back keeps only its arrow, then taking everything back its
/// icon.
fn header_layout(painter: &egui::Painter, width: f32, song: bool, edited: usize) -> HeaderLayout {
    let width_of = |text: &str, icon: bool, height: f32| widgets::pill_width(painter, text, icon, height);
    let listen_width = [tr("正在生成…"), tr("停止试听"), tr("试听成品")].into_iter().map(|text| width_of(text, true, 36.0)).fold(0.0, f32::max);
    let modes: f32 = TUNE_PRESETS.iter().map(|(_, label)| width_of(tr(label), false, 32.0) + 6.0).sum();
    let right_side = if song { listen_width + STEPS_WIDTH + 8.0 + width_of(tr("对齐原唱"), false, 32.0) + 14.0 + modes } else { 0.0 };
    let label_width = widgets::text_width(painter, tr("自动修音"), theme::sans(12.5)) + 8.0;
    let title_width = widgets::text_width(painter, tr("逐音修正"), theme::bold(20.0));
    let statuses = [tr("正在生成成品…").to_string(), tr("可以听了，成品生成中…").to_string(), changed_text(edited.max(100)), tr("成品已是最新").to_string()];
    let widest = |font: egui::FontId| statuses.iter().map(|text| widgets::text_width(painter, text, font.clone())).fold(0.0, f32::max);
    let beside = title_width + 14.0 + widest(theme::sans(12.5));
    let under = title_width.max(widest(theme::sans(11.5)));
    let back_width = width_of(tr("专业调整"), true, 36.0);
    let reset_width = if song { width_of(tr("全部还原"), false, 32.0) } else { 0.0 };
    // In order of preference: the way back with its name, where the status
    // goes (beside the title, under it, nowhere), the label, taking
    // everything back with its name.
    let layouts = [
        (true, Some(false), true, true),
        (true, Some(true), true, true),
        (true, Some(true), false, true),
        (false, Some(true), false, true),
        (false, Some(true), false, false),
        (false, None, false, false),
    ];
    let spare = |&(named, under_title, label, reset): &(bool, Option<bool>, bool, bool)| {
        let middle = match under_title {
            Some(false) => beside,
            Some(true) => under,
            None => title_width,
        };
        width - (if named { back_width } else { 36.0 } + 16.0 + middle + 16.0 + if label { label_width } else { 0.0 } + if reset || !song { reset_width } else { RESET_ICON } + right_side)
    };
    let (named, status_under, show_label, reset_named) = layouts.into_iter().find(|layout| spare(layout) >= 0.0).unwrap_or((false, None, false, false));
    HeaderLayout { named, status_under, show_label, reset_named, listen_width }
}

impl App {
    pub(crate) fn notes_view(&mut self, ui: &mut Ui, area: Rect, acts: &mut Vec<Act>) {
        let mut change = None;
        self.notes_header(ui, Rect::from_min_size(area.min, vec2(area.width(), 44.0)), acts, &mut change);
        let top = area.top() + 58.0;
        let side = (area.width() * 0.27).clamp(270.0, 340.0);
        let roll = Rect::from_min_max(pos2(area.left(), top), pos2(area.right() - side - 14.0, area.bottom()));
        let panel = Rect::from_min_max(pos2(roll.right() + 14.0, top), area.max);
        self.notes_roll(ui, roll, &mut change);
        self.notes_panel(ui, panel, &mut change);
        if !ui.ctx().wants_keyboard_input() {
            self.notes_keys(ui, panel, acts, &mut change);
        }
        if self.note_view.align_open {
            self.align_pop(ui, &mut change, acts);
        }
        if let Some(why) = self.note_view.refused.take() {
            self.info(tr(why));
        }
        if let Some(change) = change {
            self.notes_change(change, acts);
        }
    }

    /// How aligning to the original singer is set.
    fn align_options(&self) -> AlignOptions {
        let studio = &self.settings.studio;
        AlignOptions {
            strength: studio.align_strength.clamp(0.0, 1.0),
            max_shift_secs: (studio.align_max_ms as f64 / 1000.0).clamp(0.0, timing::MAX_SHIFT_SECS),
            key_shift: self.song.as_ref().map_or(0.0, |s| s.take_key as f32),
        }
    }

    /// Make a change to the notes: remembered for undo, kept with the
    /// project, and the finished song built again.
    pub(crate) fn notes_change(&mut self, change: Change, acts: &mut Vec<Act>) {
        // Aligning, and timing back as sung, become a set of edits, with a
        // sentence about what they did.
        let mut said = None;
        let change = match change {
            Change::Align(only) => {
                let opts = self.align_options();
                if opts.strength <= 0.0 {
                    self.info(tr("力度为 0%：不会移动任何音。"));
                    return;
                }
                let Some(song) = self.song.as_ref() else { return };
                let asked = only.map_or(song.sung_notes.len(), |(a, b)| b.abs_diff(a) + 1);
                match song.aligned(only, &opts) {
                    Ok(aligned) => {
                        said = Some(aligned_text(&aligned.alignment, asked));
                        Change::All(aligned.edits)
                    }
                    Err(why) => {
                        self.info(tr(why));
                        return;
                    }
                }
            }
            Change::AsSung(only) => {
                let Some(song) = self.song.as_ref() else { return };
                said = Some(if only.is_some() { tr("选中的音已恢复到你演唱的时间。") } else { tr("所有音回到了你唱的时间。") }.to_string());
                Change::All(song.timing_reset(only))
            }
            other => other,
        };
        let Some(song) = self.song.as_mut() else { return };
        self.note_view.belong_to(song.history);
        let before = song.edits.clone();
        let undone = matches!(change, Change::Undo);
        let redone = matches!(change, Change::Redo);
        let cleared = matches!(&change, Change::All(edits) if edits.is_empty() && said.is_none()).then_some(before.len());
        match change {
            Change::Compare(raw) => {
                song.set_comparing(raw);
                return;
            }
            Change::LoopSelection => {
                let view=&self.note_view;
                let Some((a,b))=chosen_run(&song.sung_notes,view.selected,view.range) else {return};
                let heard=song.heard();
                let start=(heard[a].0-0.18).max(0.);
                let end=(heard[b].1+0.24).max(start+0.55);
                let was=song.work.looping && (song.work.from-start).abs()<0.001 && (song.work.to-end).abs()<0.001;
                song.work.from=start;
                song.work.to=end;
                song.work.looping=!was;
                if let Err(e)=song.update_loop(){self.error(e);return;}
                if !was {
                    if let Some(deck)=&song.preview {deck.seek(start);deck.play();}
                    else if let Err(e)=song.start_preview_at(&self.settings,start){self.error(e);}
                }
                return;
            }
            Change::Redo => match self.note_view.redo.pop() {
                Some(edits) => song.set_edits(edits),
                None => return,
            },
            Change::Undo => match self.note_view.undo.pop() {
                Some(edits) => song.set_edits(edits),
                None => return,
            },
            Change::Set(edit) => song.set_edit(edit),
            Change::All(edits) => song.set_edits(edits),
            Change::Layout(edits) => {
                self.note_view.range = None;
                song.set_edits(edits);
            }
            Change::Align(_) | Change::AsSung(_) => return,
        }
        if song.edits == before {
            if let Some(text) = said {
                self.info(text);
            }
            return;
        }
        if undone {
            self.note_view.redo.push(before);
        } else {
            if !redone {self.note_view.redo.clear();}
            self.note_view.undo.push(before);
            let extra = self.note_view.undo.len().saturating_sub(UNDO_STEPS);
            self.note_view.undo.drain(..extra);
        }
        self.note_view.draft = None;
        // What was just changed cannot be heard in the unprocessed take.
        song.set_comparing(false);
        if song.edits_unsaved.is_some() {
            // The frame loop says so.
            acts.push(Act::Studio);
            return;
        }
        if let Some(n) = cleared {
            said = Some(if n == 1 { tr("已还原 1 个音的手动修改。").to_string() } else { tf!("已还原 {n} 个音的手动修改。", n = n) });
        }
        if let Some(text) = said {
            self.undo_toast = Some(text.clone());
            self.info(text);
        }
        acts.push(Act::Studio);
    }

    /// Whether a change to the notes can be taken back.
    pub(crate) fn can_undo_notes(&self) -> bool {
        !self.note_view.undo.is_empty() && self.song.as_ref().is_some_and(|s| s.history == self.note_view.history)
    }

    /// Take back the last change to the notes. True when there was one.
    pub(crate) fn undo_notes(&mut self) -> bool {
        let Some(song) = self.song.as_mut() else { return false };
        self.note_view.belong_to(song.history);
        let Some(edits) = self.note_view.undo.pop() else { return false };
        self.note_view.redo.push(song.edits.clone());
        song.set_edits(edits);
        song.set_comparing(false);
        self.note_view.draft = None;
        true
    }

    /// Back to the console, the automatic correction, undo, listening.
    fn notes_header(&mut self, ui: &mut Ui, rect: Rect, acts: &mut Vec<Act>, change: &mut Option<Change>) {
        let painter = ui.painter().clone();
        let y = rect.center().y;
        let listen = self.song.as_ref().map(|song| {
            if song.preview_pending() {
                (&icons::STOP, tr("正在生成…"))
            } else if song.preview.is_some() {
                (&icons::STOP, tr("停止试听"))
            } else {
                (&icons::HEAD, tr("试听成品"))
            }
        });
        let edited = self.song.as_ref().map_or(0, |song| song.edits.len());
        let HeaderLayout { named, status_under, show_label, reset_named, listen_width } = header_layout(&painter, rect.width(), listen.is_some(), edited);
        let width_of = |text: &str, icon: bool, height: f32| widgets::pill_width(&painter, text, icon, height);
        let width = if named {
            let (back, width) = widgets::pill(ui, "notes-back", pos2(rect.left(), y), 36.0, Some(&icons::BACK), tr("专业调整"), Pill::Frost, true);
            if back.clicked() {
                acts.push(Act::Notes(false));
            }
            width
        } else {
            if widgets::round(ui, "notes-back", pos2(rect.left() + 18.0, y), 36.0, &icons::BACK, true, tr("专业调整")).clicked() {
                acts.push(Act::Notes(false));
            }
            36.0
        };
        let title_y = if status_under == Some(true) { y - TITLE_RAISED } else { y };
        let title = painter.text(pos2(rect.left() + width + 16.0, title_y), Align2::LEFT_CENTER, tr("逐音修正"), theme::bold(20.0), TEXT);
        let (Some(song), Some((icon, text))) = (self.song.as_ref(), listen) else { return };

        // Listening, at the right end of a place as wide as its longest words.
        let mut right = rect.right();
        if widgets::pill(ui, "notes-preview", pos2(right - width_of(text, true, 36.0), y), 36.0, Some(icon), text, Pill::Solid, true).0.on_hover_text(tr("从上次听到或点到的地方开始（空格键）。")).clicked() {
            acts.push(Act::PreviewAt(self.note_view.cursor));
        }
        right -= listen_width + STEP_ROOM + STEP_KEY / 2.0;
        if widgets::round(ui, "notes-redo", pos2(right, y), STEP_KEY, &icons::REDO, !self.note_view.redo.is_empty(), tr("重做（Ctrl+Y）")).clicked() {
            *change = Some(Change::Redo);
        }
        right -= STEP_PITCH;
        if widgets::round(ui, "notes-undo", pos2(right, y), STEP_KEY, &icons::UNDO, !self.note_view.undo.is_empty(), tr("撤销上一步（Ctrl+Z）")).clicked() {
            *change = Some(Change::Undo);
        }
        right -= STEP_KEY / 2.0 + STEP_ROOM;
        let reset = tr("全部还原");
        let tip = tr("去掉所有手动修改，每个音都回到自动修音。");
        let pressed = if reset_named {
            right -= widgets::pill_width(&painter, reset, false, 32.0);
            widgets::pill(ui, "notes-reset", pos2(right, y), 32.0, None, reset, Pill::Ghost, !song.edits.is_empty()).0.on_hover_text(tip).clicked()
        } else {
            right -= RESET_ICON;
            widgets::round(ui, "notes-reset", pos2(right + RESET_ICON / 2.0, y), RESET_ICON, &icons::RESTART, !song.edits.is_empty(), &format!("{reset}\n{tip}")).clicked()
        };
        if pressed {
            *change = Some(Change::All(Vec::new()));
        }
        // Aligning to the original singer: its settings and actions open
        // below the button.
        right -= 8.0;
        let align = tr("对齐原唱");
        right -= widgets::pill_width(&painter, align, false, 32.0);
        let open = self.note_view.align_open;
        let (pill, _) = widgets::pill(ui, "notes-align", pos2(right, y), 32.0, None, align, if open { Pill::On } else { Pill::Frost }, song.take.is_some());
        self.note_view.align_anchor = Some(pill.rect);
        if pill.on_hover_text(tr("将音移向原唱的时间，可设置力度和最大移动量。")).clicked() {
            self.note_view.align_open = !open;
        }
        right -= 14.0;
        // The automatic correction every untouched note follows.
        for (key, label) in TUNE_PRESETS.iter().rev() {
            right -= widgets::pill_width(&painter, tr(label), false, 32.0);
            let on = self.settings.tune_mode == *key;
            if widgets::pill(ui, ("notes-auto", key), pos2(right, y), 32.0, None, tr(label), if on { Pill::On } else { Pill::Frost }, true).0.on_hover_text(tr("自动修音：没有手动改过的音跟着这里选的模式。")).clicked() && !on {
                acts.push(Act::Tune(key));
            }
            right -= 6.0;
        }
        if show_label {
            painter.text(pos2(right - 4.0, y), Align2::RIGHT_CENTER, tr("自动修音"), theme::sans(12.5), DIM);
        }
        // Whether the song is being built, beside the title or under it
        // (there is room for the longest of these, counted above).
        let status = if song.heard_early() {
            tr("可以听了，成品生成中…").to_string()
        } else if song.building() {
            tr("正在生成成品…").to_string()
        } else if !song.edits.is_empty() {
            changed_text(song.edits.len())
        } else if song.finished_current() {
            tr("成品已是最新").to_string()
        } else {
            String::new()
        };
        let colour = if song.building() { FAINT } else { DIM };
        match status_under {
            Some(false) => {
                painter.text(pos2(title.right() + 14.0, y + 1.0), Align2::LEFT_CENTER, status, theme::sans(12.5), colour);
            }
            Some(true) => {
                painter.text(pos2(title.left(), y + STATUS_LOWERED), Align2::LEFT_CENTER, status, theme::sans(11.5), colour);
            }
            None => {}
        }
    }

    /// The piano roll: what was sung, where each note is put, the original
    /// melody behind it.
    fn notes_roll(&mut self, ui: &mut Ui, rect: Rect, change: &mut Option<Change>) {
        let painter = ui.painter().clone();
        theme::glass(&painter, rect, 26.0);
        let inner = rect.shrink(14.0);
        let strip = inner.bottom() - 14.0;
        let well = Rect::from_min_max(inner.min, pos2(inner.right(), inner.bottom() - 38.0));
        theme::well(&painter, well, 14.0);
        let view = &mut self.note_view;
        let Some(song) = self.song.as_ref() else { return };
        let notes = &song.sung_notes;
        if notes.is_empty() {
            let text = if song.building() { tr("正在找出这段录音里的每个音…") } else { tr("这段录音里没有找到可以修的音。") };
            painter.text(well.center(), Align2::CENTER_CENTER, text, theme::sans(14.0), DIM);
            return;
        }
        if let Some(pick) = view.pick.take() {
            let note = &notes[pick.min(notes.len() - 1)];
            view.selected = Some(note.start_secs);
            view.reveal = true;
            if let Some(by) = view.pick_move.take() {
                *change = Some(Change::Set(NoteEdit { pitch: Some(note.placed + by), ..song.edit_of(note) }));
            }
            let (first, last) = (pick.min(notes.len() - 1), (pick + view.pick_more).min(notes.len() - 1));
            view.range = (last > first).then_some(notes[last].start_secs);
            // Self-check: the note moved 80 ms later and made 120 ms longer,
            // or every note aligned to the original singer.
            match view.pick_then {
                Some("time") => {
                    view.pick_then = None;
                    let later = time_edits(song, &song.edits, &song.heard(), first, first, Edge::Whole, 0.08);
                    let longer = time_edits(song, &later, &song.heard_with(&later), first, first, Edge::End, 0.12);
                    *change = Some(Change::All(longer));
                }
                Some("align") => {
                    view.pick_then = None;
                    view.align_open = true;
                    *change = Some(Change::Align(None));
                }
                _ => {}
            }
            let heard = song.heard();
            let at = split_at(notes, &heard, first, view.cursor);
            let done = match view.pick_then.take() {
                Some("split") => Some((split_edits(song, &heard, first, at), Some(at))),
                Some("merge") => Some((merge_edits(song, &notes[first..=last]), None)),
                _ => None,
            };
            match done {
                Some((Ok(edits), second)) => {
                    *change = Some(Change::Layout(edits));
                    view.selected = second.or(view.selected);
                }
                Some((Err(why), _)) => view.refused = Some(why),
                None => {}
            }
        }
        // After a split or a join the notes are found again: the choice
        // stays with the note that starts (nearly) where it did or, once
        // they are found (a split taken back), the note it now falls in.
        let found = song.notes_current();
        for end in [&mut view.selected, &mut view.range] {
            if let Some(at) = end.filter(|at| !notes.iter().any(|n| same(n.start_secs, *at))) {
                let within = || notes.iter().find(|n| found && n.start_secs <= at && at < n.end_secs);
                if let Some(n) = notes.iter().find(|n| (n.start_secs - at).abs() <= EDIT_REACH_SECS).or_else(within) {
                    *end = Some(n.start_secs);
                }
            }
        }
        let run = chosen_run(notes, view.selected, view.range);
        const KEYS: f32 = 46.0;
        let plot = Rect::from_min_max(pos2(well.left() + KEYS, well.top() + 6.0), pos2(well.right() - 6.0, well.bottom() - 20.0));

        // Rows: every semitone from a little below the lowest note to a
        // little above the highest, at least an octave and a bit.
        let (mut lo, mut hi) = notes.iter().fold((f32::MAX, f32::MIN), |(lo, hi), n| {
            let shown = shown_pitch(n, &song.edit_of(n));
            (lo.min(n.sung).min(shown), hi.max(n.sung).max(shown))
        });
        (lo, hi) = ((lo - 3.0).floor(), (hi + 3.0).ceil());
        if hi - lo < 14.0 {
            let pad = ((14.0 - (hi - lo)) / 2.0).ceil();
            (lo, hi) = (lo - pad, hi + pad);
        }
        let row = plot.height() / (hi - lo + 1.0);
        let y_of = |midi: f32| plot.bottom() - (midi - lo + 0.5) * row;

        // The window in time: dragging the background and the wheel move
        // it, Ctrl + wheel zooms about the pointer, playing carries it along.
        let duration = song.deck.duration_secs();
        if view.span <= 0.0 {
            view.span = SPAN;
        }
        if !view.placed {
            view.placed = true;
            view.from = notes[0].start_secs - 1.0;
            view.cursor = view.from.max(0.0);
        }
        if std::mem::take(&mut view.reveal) {
            if let Some(at) = view.selected.filter(|at| *at < view.from + view.span * 0.05 || *at > view.from + view.span * 0.85) {
                view.from = at - view.span * 0.25;
            }
        }
        let background = ui.interact(plot, ui.id().with("notes-roll"), Sense::click_and_drag());
        if background.dragged() {
            view.from -= (background.drag_delta().x / plot.width()) as f64 * view.span;
        }
        let over_panel = |p: &Pos2| view.align_open && view.align_rect.is_some_and(|r| r.contains(*p));
        if let Some(pointer) = ui.ctx().pointer_hover_pos().filter(|p| plot.contains(*p) && !over_panel(p)) {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta()));
            if (zoom - 1.0).abs() > 1e-3 {
                let fraction = ((pointer.x - plot.left()) / plot.width()) as f64;
                let at = view.from + fraction * view.span;
                view.span = (view.span / zoom as f64).clamp(SPANS.0, SPANS.1);
                view.from = at - fraction * view.span;
            } else if scroll != egui::Vec2::ZERO {
                view.from -= ((scroll.x + scroll.y) / plot.width()) as f64 * view.span;
            }
        }
        let playing = song.preview.as_ref().is_some_and(|p| p.is_playing());
        if let Some(preview) = &song.preview {
            view.cursor = preview.position_secs();
            if playing && view.drag.is_none() && !background.dragged() && (view.cursor < view.from || view.cursor > view.from + view.span * 0.92) {
                view.from = view.cursor - view.span * 0.08;
            }
        }
        view.from = view.from.clamp(-1.0, (duration - view.span + 1.0).max(-1.0));
        let (from, span) = (view.from, view.span);
        let x_of = |secs: f64| plot.left() + ((secs - from) / span) as f32 * plot.width();
        let secs_at = |x: f32| from + ((x - plot.left()) / plot.width()) as f64 * span;
        if background.clicked() {
            if let Some(pointer) = background.interact_pointer_pos() {
                let at = (from + ((pointer.x - plot.left()) / plot.width()) as f64 * span).clamp(0.0, duration);
                view.cursor = at;
                if let Some(preview) = &song.preview {
                    preview.seek(at);
                }
            }
        }

        // The keyboard rows and the seconds.
        let clip = painter.with_clip_rect(plot.intersect(painter.clip_rect()));
        for m in lo as i32..=hi as i32 {
            let (top, bottom) = (y_of(m as f32 + 0.5), y_of(m as f32 - 0.5));
            let class = m.rem_euclid(12);
            if matches!(class, 1 | 3 | 6 | 8 | 10) {
                clip.rect_filled(Rect::from_min_max(pos2(plot.left(), top), pos2(plot.right(), bottom)), 0.0, Color32::from_black_alpha(34));
            }
            if class == 0 {
                clip.line_segment([pos2(plot.left(), bottom), pos2(plot.right(), bottom)], Stroke::new(1.0_f32, white(24)));
            }
            if row >= 13.0 || class == 0 {
                painter.text(pos2(plot.left() - 8.0, (top + bottom) / 2.0), Align2::RIGHT_CENTER, note_name(m as f32), theme::sans(10.5), if class == 0 { DIM } else { FAINT });
            }
        }
        let step = if span <= 16.0 {
            1.0
        } else if span <= 40.0 {
            5.0
        } else {
            10.0
        };
        let mut tick = (from / step).ceil().max(0.0) * step;
        while tick <= from + span {
            let x = x_of(tick);
            clip.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.0_f32, white(10)));
            if x > plot.left() + 14.0 && x < plot.right() - 14.0 {
                painter.text(pos2(x, plot.bottom() + 10.0), Align2::CENTER_CENTER, clock(tick), theme::sans(10.5), FAINT);
            }
            tick += step;
        }
        // The words, where each line begins; shown on hover where there is
        // no room for them.
        let mut words = None;
        for (start, end, text) in song.spans.iter().filter(|(start, end, _)| *end >= from && *start <= from + span) {
            let x = x_of(*start);
            clip.line_segment([pos2(x, plot.top()), pos2(x, plot.top() + 16.0)], Stroke::new(1.0_f32, white(40)));
            let room = x_of(*end) - x - 10.0;
            if room > 24.0 {
                match words_in(&painter, text, room) {
                    Some(galley) => {
                        clip.galley(pos2(x + 5.0, plot.top() + 2.0), galley, FAINT);
                    }
                    None => {
                        let place = Rect::from_min_max(pos2(x.max(plot.left()), plot.top()), pos2(x_of(*end), plot.top() + 18.0));
                        if ui.ctx().pointer_hover_pos().is_some_and(|p| place.contains(p)) {
                            words = Some(text);
                        }
                    }
                }
            }
        }

        // The original melody, moved by octaves to where it was sung.
        let key = song.take_key as f32;
        let first = song.notes.partition_point(|n| n.end < from);
        for n in song.notes[first..].iter().take_while(|n| n.start <= from + span) {
            let near = notes.get(notes.partition_point(|s| s.end_secs < n.start)).filter(|s| s.start_secs <= n.end).map_or((lo + hi) / 2.0, |s| s.sung);
            let y = y_of(fold_to(n.midi + key, near));
            clip.line_segment([pos2(x_of(n.start), y), pos2(x_of(n.end), y)], Stroke::new(3.0_f32, white(30)));
        }

        // Unvoiced sounds (s, t, breaths) that the correction leaves alone:
        // a faint column and a mark along the bottom.
        let protected: &[(f64, f64)] = song.tuned.as_ref().map_or(&[], |t| t.unvoiced.as_slice());
        let mut bands = Vec::new();
        for (a, b) in protected.iter().filter(|(a, b)| *b >= from && *a <= from + span) {
            let band = Rect::from_min_max(pos2(x_of(*a), plot.top()), pos2(x_of(*b).max(x_of(*a) + 1.5), plot.bottom()));
            clip.rect_filled(band, 0.0, white(9));
            clip.rect_filled(Rect::from_min_max(pos2(band.left(), plot.bottom() - 4.0), band.right_bottom()), 1.0, white(70));
            bands.push(band.expand2(vec2(2.0, 0.0)));
        }
        let mut any_hot = false;

        // The notes: first what the pointer does to them, then the drawing.
        // A note dragged up or down moves in pitch, sideways in time; its
        // ends make it longer or shorter. Ctrl + click splits a note where
        // it is clicked, Shift + click chooses a run of notes.
        let fine = ui.input(|i| i.modifiers.alt);
        let (cutting, extending) = ui.input(|i| (i.modifiers.command, i.modifiers.shift));
        let origin = ui.input(|i| i.pointer.press_origin());
        let bounds = song.take_bounds().unwrap_or((f64::MIN / 4.0, f64::MAX / 4.0));
        let now = song.heard();
        let secs_per_point = span / plot.width().max(1.0) as f64;
        // Where a drag in time puts the notes: as dragged, or on a boundary
        // of the original melody or back where it was sung when near one.
        let resolve = |t: &TimeDrag| {
            // The notes may have been found again since the drag began.
            if t.first > t.last || t.last >= notes.len() {
                return None;
            }
            let edge_now = if t.edge == Edge::End { now[t.last].1 } else { now[t.first].0 };
            let sung = if t.edge == Edge::End { notes[t.last].end_secs } else { notes[t.first].start_secs };
            let near = timing::MAX_SHIFT_SECS + 0.1;
            let magnets: Vec<f64> = song.notes.iter().flat_map(|m| [m.start, m.end]).filter(|m| (m - edge_now).abs() <= near).chain([sung]).collect();
            let (by, snapped) = t.by(secs_per_point, fine, &magnets, edge_now);
            Some((by, snapped, time_edits(song, &song.edits, &now, t.first, t.last, t.edge, by)))
        };
        let moving = view.time.as_ref().and_then(resolve);
        let heard = match &moving {
            Some((_, _, edits)) => song.heard_with(edits),
            None => now.clone(),
        };
        let reach = timing::MAX_SHIFT_SECS + 0.2;
        let first = notes.partition_point(|n| n.end_secs < from - reach);
        for (i, n) in notes.iter().enumerate().skip(first).take_while(|(_, n)| n.start_secs <= from + span + reach) {
            let (hs, he) = heard[i];
            if he < from - 0.05 || hs > from + span + 0.05 {
                continue;
            }
            let edit = song.edit_of(n);
            let resting = shown_pitch(n, &edit);
            let height = (row * 0.86).clamp(7.0, 22.0);
            let (left, right) = (x_of(hs), x_of(he).max(x_of(hs) + 5.0));
            let blob_at = |pitch: f32| Rect::from_min_max(pos2(left, y_of(pitch) - height / 2.0), pos2(right, y_of(pitch) + height / 2.0));
            let held = view.drag.as_ref().filter(|d| same(d.start, n.start_secs)).map(|d| d.pitch(row, fine, (lo, hi)));
            let touch = blob_at(held.unwrap_or(resting)).expand2(vec2(2.0, 3.0)).intersect(plot);
            // A moment heard inside the note, as sung, and back, read the
            // way the correction reads the take.
            let map = note_map(notes, &heard, i);
            // A press this close to an end takes that end, where the note is
            // wide enough to have a middle too.
            let grip = if right - left >= 3.0 * EDGE_POINTS { EDGE_POINTS } else { 0.0 };
            let edge_at = |p: Option<Pos2>| match p {
                Some(p) if grip > 0.0 && p.x <= left + grip => Some(Edge::Start),
                Some(p) if grip > 0.0 && p.x >= right - grip => Some(Edge::End),
                _ => None,
            };
            let in_run = run.filter(|(a, b)| a < b && (*a..=*b).contains(&i));
            let mut hot = false;
            if touch.is_positive() {
                let response = ui.interact(touch, ui.id().with(("note", i)), Sense::click_and_drag());
                if response.drag_started() {
                    if in_run.is_none() {
                        (view.selected, view.range) = (Some(n.start_secs), None);
                    }
                    let gone = match (origin, response.interact_pointer_pos()) {
                        (Some(from), Some(to)) => to - from,
                        _ => Vec2::ZERO,
                    };
                    match edge_at(origin) {
                        Some(edge) if !cutting => {
                            view.time = Some(TimeDrag { first: i, last: i, anchor: i, edge, moved: gone.x, reach: timing::reach(notes, &now, i, i, edge, bounds) });
                        }
                        _ => view.grab = Some(Grab { index: i, start: n.start_secs, base: resting, moved: gone }),
                    }
                } else if let Some(grab) = view.grab.as_mut().filter(|g| g.index == i) {
                    grab.moved += response.drag_delta();
                } else if let Some(drag) = view.drag.as_mut().filter(|d| same(d.start, n.start_secs)) {
                    drag.moved += response.drag_delta().y;
                } else if let Some(time) = view.time.as_mut().filter(|t| t.anchor == i) {
                    time.moved += response.drag_delta().x;
                }
                // A press in the middle goes the way it first moves.
                if let Some(grab) = view.grab.take_if(|g| g.index == i && g.moved.length() >= AXIS_POINTS) {
                    if grab.moved.x.abs() > grab.moved.y.abs() {
                        let (a, b) = in_run.unwrap_or((i, i));
                        view.time = Some(TimeDrag { first: a, last: b, anchor: i, edge: Edge::Whole, moved: grab.moved.x, reach: timing::reach(notes, &now, a, b, Edge::Whole, bounds) });
                    } else {
                        view.drag = Some(Drag { start: grab.start, base: grab.base, moved: grab.moved.y });
                    }
                }
                if response.drag_stopped() {
                    view.grab = None;
                    if let Some(drag) = view.drag.take() {
                        let pitch = drag.pitch(row, fine, (lo, hi));
                        if (pitch - resting).abs() > 0.004 {
                            *change = Some(Change::Set(NoteEdit { pitch: Some(pitch), bypass: false, ..edit }));
                        }
                    }
                    if let Some((_, _, edits)) = view.time.take_if(|t| t.anchor == i).and_then(|t| resolve(&t)).filter(|(by, _, _)| *by != 0.0) {
                        *change = Some(Change::All(edits));
                    }
                }
                if response.double_clicked() {
                    *change = Some(Change::Set(NoteEdit { pitch: None, bypass: false, ..edit }));
                } else if response.clicked() && cutting {
                    // The part after the cut is chosen (once the notes
                    // are found again): it is the one usually moved.
                    (view.selected, view.range) = (Some(n.start_secs), None);
                    if let Some(at) = response.interact_pointer_pos().map(|p| map.sung_at(secs_at(p.x))) {
                        match split_edits(song, &heard, i, at) {
                            Ok(edits) => (*change, view.selected) = (Some(Change::Layout(edits)), Some(at)),
                            Err(why) => view.refused = Some(why),
                        }
                    }
                } else if response.clicked() && extending && view.selected.is_some() {
                    view.range = Some(n.start_secs);
                } else if response.clicked() {
                    (view.selected, view.range) = (Some(n.start_secs), None);
                    view.cursor = hs.max(0.0);
                    if let Some(preview) = &song.preview {
                        preview.seek(view.cursor);
                    }
                }
                hot = response.hovered() || response.dragged();
                any_hot |= hot;
                if hot {
                    let timing_here = view.time.as_ref().filter(|t| t.anchor == i);
                    let icon = match timing_here {
                        Some(t) if t.edge == Edge::Whole => CursorIcon::Grabbing,
                        Some(_) => CursorIcon::ResizeHorizontal,
                        None if view.drag.is_some() => CursorIcon::ResizeVertical,
                        None if cutting => CursorIcon::Crosshair,
                        None if edge_at(response.hover_pos()).is_some() => CursorIcon::ResizeHorizontal,
                        None => CursorIcon::Move,
                    };
                    ui.ctx().set_cursor_icon(icon);
                }
            }
            let dragged = view.drag.as_ref().filter(|d| same(d.start, n.start_secs)).map(|d| d.pitch(row, fine, (lo, hi)));
            let pitch = dragged.unwrap_or(resting);
            let chosen = view.selected.is_some_and(|s| same(s, n.start_secs)) || run.is_some_and(|(a, b)| (a..=b).contains(&i));
            let blob = blob_at(pitch);
            let by_hand = dragged.is_some() || edit.pitch.is_some();
            let retimed = (hs - n.start_secs).abs() > 5e-4 || (he - n.end_secs).abs() > 5e-4;
            let tint = if edit.bypass && dragged.is_none() {
                white(200)
            } else if by_hand {
                PEACH
            } else {
                ICE
            };
            if (pitch - n.sung).abs() > 0.08 || retimed {
                // Where and when it was sung, and the way from there.
                let sung = Rect::from_min_max(pos2(x_of(n.start_secs), y_of(n.sung) - height / 2.0), pos2(x_of(n.end_secs).max(x_of(n.start_secs) + 5.0), y_of(n.sung) + height / 2.0));
                clip.rect_stroke(sung, 4.0, Stroke::new(1.0_f32, white(48)), StrokeKind::Inside);
                clip.line_segment([pos2(sung.left() + 3.0, sung.center().y), pos2(left + 3.0, blob.center().y)], Stroke::new(1.0_f32, white(48)));
            }
            clip.rect_filled(blob, 4.0, alpha(tint, if chosen { 0.80 } else if hot { 0.62 } else { 0.42 }));
            if edit.gain_db != 0.0 || edit.formant != 0.0 || edit.vibrato.is_some() || retimed {
                // Something other than the pitch was changed.
                clip.circle_filled(pos2(right - 5.0, blob.top() + 4.0), 2.0, PEACH);
            }
            if chosen {
                clip.rect_stroke(blob, 4.0, Stroke::new(1.6_f32, TEXT), StrokeKind::Outside);
            }
            if hot && grip > 0.0 && view.drag.is_none() && !cutting {
                // The ends can be taken.
                for x in [left + 2.5, right - 2.5] {
                    clip.line_segment([pos2(x, blob.top() + height * 0.25), pos2(x, blob.bottom() - height * 0.25)], Stroke::new(1.6_f32, white(170)));
                }
            }
            // Where it would be split: under the pointer with Ctrl held, or
            // where the panel's button would split it.
            let hint = view.split_hint.filter(|_| view.selected.is_some_and(|s| same(s, n.start_secs)));
            let pointer = ui.ctx().pointer_hover_pos().filter(|p| hot && cutting && view.drag.is_none() && blob.x_range().contains(p.x)).map(|p| map.sung_at(secs_at(p.x)));
            if let Some(at) = pointer.or(hint) {
                let x = x_of(map.heard_at(at));
                let colour = if can_split(n, at) { TEXT } else { theme::WARN };
                clip.line_segment([pos2(x, blob.top() - 4.0), pos2(x, blob.bottom() + 4.0)], Stroke::new(1.6_f32, colour));
            }
            let above = blob.top() - 10.0 > plot.top() + 18.0;
            let label_y = if above { blob.top() - 9.0 } else { blob.bottom() + 9.0 };
            match view.time.as_ref().filter(|t| (t.edge == Edge::End && t.last == i) || (t.edge != Edge::End && t.first == i)) {
                // How far the moving edge is from where it was sung.
                Some(t) if t.edge == Edge::End => {
                    clip.text(pos2(right, label_y), Align2::RIGHT_CENTER, shift_text(he - n.end_secs), theme::sans(11.0), TEXT);
                }
                Some(_) => {
                    clip.text(pos2(left, label_y), Align2::LEFT_CENTER, shift_text(hs - n.start_secs), theme::sans(11.0), TEXT);
                }
                None if (chosen && !run.is_some_and(|(a, b)| a != b)) || dragged.is_some() => {
                    clip.text(pos2(left, label_y), Align2::LEFT_CENTER, pitch_text(pitch), theme::sans(11.0), TEXT);
                }
                None => {}
            }
        }
        // What a drag in time came to rest on.
        if let Some((_, Some(at), _)) = &moving {
            let x = x_of(*at);
            clip.extend(Shape::dashed_line(&[pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.2_f32, white(150)), 4.0, 4.0));
        }
        // A drag whose note is gone (the notes were found again) ends.
        if !ui.input(|i| i.pointer.any_down()) {
            view.grab = None;
            if view.time.take().is_some() || view.drag.take().is_some() {
                ui.ctx().request_repaint();
            }
        }

        // Splits and joins asked for that the notes do not show yet (they
        // are being found again): a line where a note will begin, a bridge
        // where two will become one, where they are heard.
        if !song.notes_current() {
            let base = take_start(song);
            for e in song.edits.iter().filter(|e| e.split || e.joined) {
                let at = e.start_secs + base;
                match (e.joined, notes.iter().position(|n| (n.start_secs - at).abs() <= EDIT_REACH_SECS)) {
                    (false, None) => {
                        let x = x_of(at + e.shifts().0);
                        clip.extend(Shape::dashed_line(&[pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.4_f32, PEACH), 5.0, 4.0));
                    }
                    (true, Some(q)) if q > 0 => {
                        let (p, n) = (&notes[q - 1], &notes[q]);
                        let (a, b) = (y_of(shown_pitch(p, &song.edit_of(p))), y_of(shown_pitch(n, &song.edit_of(n))));
                        clip.line_segment([pos2(x_of(heard[q - 1].1), a), pos2(x_of(heard[q].0), b)], Stroke::new(2.4_f32, PEACH));
                    }
                    _ => {}
                }
            }
        }

        if let Some(words) = words.filter(|_| view.drag.is_none()) {
            background.clone().on_hover_text_at_pointer(words);
        }
        // A faint column explains itself when the pointer rests on it.
        let on_band = ui.ctx().pointer_hover_pos().is_some_and(|p| plot.contains(p) && bands.iter().any(|b| b.x_range().contains(p.x)));
        if on_band && !any_hot && words.is_none() && view.drag.is_none() {
            background.clone().on_hover_text_at_pointer(tr("淡色竖条是齿音保护：s、t、换气这些不带音高的声音保持原样，不修。"));
        }

        // The take's pitch and the corrected pitch, as heard.
        let curve = |points: &[(f64, f32)], colour: Color32, width: f32| {
            let start = points.partition_point(|(t, _)| *t < from - 0.1);
            let mut line: Vec<Pos2> = Vec::new();
            let mut last = (f64::MIN, 0.0f32);
            for (t, midi) in points[start..].iter().take_while(|(t, _)| *t <= from + span + 0.1) {
                if t - last.0 > 0.05 || (midi - last.1).abs() > 3.0 {
                    if line.len() >= 2 {
                        clip.add(Shape::line(std::mem::take(&mut line), Stroke::new(width, colour)));
                    }
                    line.clear();
                }
                line.push(pos2(x_of(*t), y_of(midi.clamp(lo - 0.5, hi + 0.5))));
                last = (*t, *midi);
            }
            if line.len() >= 2 {
                clip.add(Shape::line(line, Stroke::new(width, colour)));
            }
        };
        curve(&song.take_points, alpha(ICE, 0.75), 1.2);
        curve(&song.tuned_points, PEACH, 1.6);
        let x = x_of(view.cursor);
        clip.line_segment([pos2(x, plot.top()), pos2(x, plot.bottom())], Stroke::new(1.2_f32, white(if playing { 190 } else { 110 })));

        // Below: what the colours mean, the stretch shown, zooming.
        let mut x = inner.left() + 4.0;
        let mut legend = |text: &str, colour: Color32, bar: bool| {
            if bar {
                painter.rect_filled(Rect::from_center_size(pos2(x + 7.0, strip), vec2(14.0, 8.0)), 3.0, colour);
            } else {
                painter.line_segment([pos2(x, strip), pos2(x + 14.0, strip)], Stroke::new(1.6_f32, colour));
            }
            x = painter.text(pos2(x + 19.0, strip), Align2::LEFT_CENTER, text, theme::sans(10.5), DIM).right() + 14.0;
        };
        legend(tr("录音音高"), alpha(ICE, 0.75), false);
        legend(tr("修音后"), PEACH, false);
        legend(tr("自动修的音"), alpha(ICE, 0.5), true);
        legend(tr("手动放的音"), alpha(PEACH, 0.7), true);
        legend(tr("原唱旋律"), white(60), true);
        // The key to the faint columns where there is room for it before
        // the stretch shown (they also explain themselves on hover).
        let stretch = format!("{} – {}", clock(from.max(0.0)), clock(from + span));
        let room = inner.right() - 72.0 - widgets::text_width(&painter, &stretch, theme::sans(10.5)) - 12.0;
        if !protected.is_empty() && x + 19.0 + widgets::text_width(&painter, tr("齿音保护"), theme::sans(10.5)) <= room {
            painter.rect_filled(Rect::from_center_size(pos2(x + 7.0, strip), vec2(14.0, 8.0)), 1.0, white(22));
            painter.rect_filled(Rect::from_center_size(pos2(x + 7.0, strip + 2.5), vec2(14.0, 3.0)), 1.0, white(90));
            painter.text(pos2(x + 19.0, strip), Align2::LEFT_CENTER, tr("齿音保护"), theme::sans(10.5), DIM);
        }
        let mut zoom = 1.0;
        if widgets::round(ui, "notes-zoom-in", pos2(inner.right() - 15.0, strip), 28.0, &icons::PLUS, span > SPANS.0, tr("放大（Ctrl + 滚轮）")).clicked() {
            zoom = 1.0 / 1.5;
        }
        if widgets::round(ui, "notes-zoom-out", pos2(inner.right() - 49.0, strip), 28.0, &icons::MINUS, span < SPANS.1, tr("缩小（Ctrl + 滚轮）")).clicked() {
            zoom = 1.5;
        }
        if zoom != 1.0 {
            let middle = view.from + view.span / 2.0;
            view.span = (view.span * zoom).clamp(SPANS.0, SPANS.1);
            view.from = middle - view.span / 2.0;
        }
        painter.text(pos2(inner.right() - 72.0, strip), Align2::RIGHT_CENTER, stretch, theme::sans(10.5), FAINT);
    }

    /// The chosen note's controls, or how the editor is used.
    fn notes_panel(&mut self, ui: &mut Ui, rect: Rect, change: &mut Option<Change>) {
        let painter = ui.painter().clone();
        let (general, general_drift) = self.settings.tune_spec().map_or((1.0, 0.0), |spec| (spec.options.vibrato, spec.options.drift));
        let end = self.launch.screen.as_deref() == Some("tune-notes-end");
        let time_block = self.launch.screen.as_deref() == Some("tune-notes-time");
        let can_align = self.settings.studio.align_strength > 0.0;
        let custom = self.settings.tune_mode == "custom";
        let view = &mut self.note_view;
        view.split_hint = None;
        let Some(song) = self.song.as_ref() else { return };
        let chosen = view.selected.and_then(|s| song.sung_notes.iter().position(|n| same(n.start_secs, s)));
        let run = chosen_run(&song.sung_notes, view.selected, view.range).filter(|(a, b)| a != b);
        let title = match run {
            Some((a, b)) => tf!("已选中 {n} 个音", n = b - a + 1),
            None => (if chosen.is_some() { tr("选中的音") } else { tr("使用说明") }).to_string(),
        };
        let inner = card(&painter, rect, &title);
        let mut body = child(ui, Rect::from_min_max(pos2(inner.left(), inner.top() + 36.0), pos2(inner.right() + 12.0, inner.bottom())), "notes-panel");
        let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if end {
            // Self-check: the last of the controls.
            scroll = scroll.vertical_scroll_offset(1000.0);
        }
        scroll.show(&mut body, |ui| {
            let width = ui.available_width() - 12.0;
            ui.horizontal_wrapped(|ui| {
                let key = |ui: &mut Ui, id: &str, label: &str, on: bool, enabled: bool| {
                    let (r, _) = ui.allocate_exact_size(vec2(widgets::pill_width(ui.painter(), label, false, 27.0), 28.0), egui::Sense::hover());
                    widgets::pill(ui, ("notes-top", id), pos2(r.left(), r.center().y), 27.0, None, label, if on { Pill::On } else { Pill::Frost }, enabled).0
                };
                for (raw, id, label) in [(false, "processed", tr("处理后")), (true, "raw", tr("原始"))] {
                    let tip = format!("{}\n{}", tr("处理前后两版先调到同样的响度，比较才公平。原始 = 不修音、不加效果。"), tr("按 B 键切换。"));
                    if key(ui, id, label, song.comparing == raw, song.original.is_some()).on_hover_text(tip).clicked() {
                        *change = Some(Change::Compare(raw));
                    }
                }
                if chosen.is_some() && key(ui, "loop", tr("循环选区"), song.work.looping, true).clicked() {
                    *change = Some(Change::LoopSelection);
                }
            });
            ui.add_space(4.0);
            if custom && chosen.is_none() {
                say(ui, width, tr("当前是自定义修音：没有手动改过的音跟着「专业调整」里的设置。在上面另选一种会替换它。"), PEACH);
                ui.add_space(6.0);
            }
            if let Some((a, b)) = run {
                // A run of notes: what can be done to them together.
                let notes = &song.sung_notes[a..=b];
                ui.horizontal_wrapped(|ui|{
                    for (label,gain,delta) in [("−1 dB",true,-1.),("+1 dB",true,1.),("−1 ct",false,-0.01),("+1 ct",false,0.01)] {
                        let (r,_)=ui.allocate_exact_size(vec2(widgets::pill_width(ui.painter(),label,false,26.),28.),egui::Sense::hover());
                        if widgets::pill(ui,("notes-run-step",label),pos2(r.left(),r.center().y),26.,None,label,Pill::Frost,true).0.clicked() {
                            *change=Some(Change::All(run_edits(song,notes,|n,mut e|{
                                if gain { e.gain_db=(e.gain_db+delta).clamp(-12.,12.); }
                                else {e.pitch=Some(((shown_pitch(n,&e)+delta)*100.).round()/100.);e.bypass=false;}
                                e
                            })));
                        }
                    }
                });
                say(ui, width, &tf!("第 {a} 到 {b} 个音", a = a + 1, b = b + 1), DIM);
                ui.add_space(6.0);
                let merged = merge_edits(song, notes);
                let r = block(ui, width, 40.0);
                let (merge, _) = widgets::pill(ui, "notes-merge", pos2(r.left(), r.center().y), 34.0, None, tr("合并成一个音"), Pill::Frost, merged.is_ok());
                if merge.on_hover_text(tr("把选中的音并成一个音，修到同一个音高（M）。")).clicked() {
                    if let Ok(edits) = &merged {
                        *change = Some(Change::Layout(edits.clone()));
                    }
                }
                match merged {
                    Ok(_) => say(ui, width, tr("合并后的音沿用第一个音的手动修改；以后还能在原来的地方再拆开。"), DIM),
                    Err(why) => say(ui, width, tr(why), theme::WARN),
                }
                ui.add_space(6.0);
                let touched = notes.iter().any(|n| {
                    let edit = song.edit_of(n);
                    edit.cleared() != edit
                });
                let r = block(ui, width, 40.0);
                let (reset, _) = widgets::pill(ui, "notes-run-reset", pos2(r.left(), r.center().y), 34.0, Some(&icons::UNDO), tr("还原这些音"), Pill::Frost, touched);
                if reset.on_hover_text(tr("去掉选中的这些音上的所有手动修改（Delete）。")).clicked() {
                    *change = Some(Change::All(run_edits(song, notes, |_, e| e.cleared())));
                }
                say(ui, width, tr("↑ ↓ 把选中的音一起移动一个半音，按住 Shift 每次移动 10 音分。"), DIM);
                ui.add_space(6.0);
                // Their timing, together.
                let heard = song.heard();
                let retimed = (a..=b).any(|i| (heard[i].0 - song.sung_notes[i].start_secs).abs() > 5e-4 || (heard[i].1 - song.sung_notes[i].end_secs).abs() > 5e-4);
                timing_pills(ui, width, "notes-run", (tr("对齐选中的音"), can_align), retimed, (a, b), change);
                say(ui, width, tr("左右拖动其中一个音，选中的音一起提前或推后；Alt + ←/→ 每次 10 毫秒。"), DIM);
                ui.add_space(6.0);
                say(ui, width, tr("按住 Shift 点音符或按 Shift + ←/→ 改变范围；单击一个音只选中它。"), FAINT);
                return;
            }
            if chosen.is_none() && view.selected.is_some() && !song.notes_current() {
                // Just split: the part chosen is not found yet.
                say(ui, width, tr("正在找出这段录音里的每个音…"), DIM);
                return;
            }
            let Some(i) = chosen else {
                say(ui, width, tr("点击音符可选中；上下拖动可改变音高，松开后即可试听。"), TEXT);
                say(ui, width, tr("按住 Alt 拖动可以按音分微调；双击音符让它回到自动修音。"), DIM);
                say(ui, width, tr("滚轮左右移动，Ctrl + 滚轮缩放。点空白处或音符，再按空格，就从那里开始听。"), DIM);
                say(ui, width, tr("没有手动改过的音，跟随上面选的自动修音（原声 = 不修）。"), DIM);
                ui.add_space(6.0);
                say(ui, width, &tf!("这段录音里找到 {n} 个音，手动改过 {m} 个。", n = song.sung_notes.len(), m = song.edits.len()), FAINT);
                say(ui, width, tr("按住 Ctrl 点音符，就在那里把它拆成两个音；按住 Shift 点另一个音，选中连着的几个音后可以合并。"), DIM);
                if song.tuned.as_ref().is_some_and(|t| !t.unvoiced.is_empty()) {
                    say(ui, width, tr("淡色竖条是齿音保护：s、t、换气这些不带音高的声音保持原样，不修。"), DIM);
                }
                say(ui, width, tr("左右拖动音符可改变位置，拖动两端可改变长短；会自动贴齐原唱音符的起点和终点，按住 Alt 则不贴齐。"), DIM);
                say(ui, width, tr("上方的「对齐原唱」将所有音移向原唱的时间，可设置力度和最大移动量。"), DIM);
                return;
            };
            let n = song.sung_notes[i];
            let stored = song.edit_of(&n);
            let mut edit = view.draft.filter(|d| same(d.start_secs, stored.start_secs)).unwrap_or(stored);
            let (mut changed, mut settled) = (false, false);

            // Which note, and its neighbours.
            let r = block(ui, width, 40.0);
            let y = r.center().y;
            let mut go = None;
            if widgets::round(ui, "note-prev", pos2(r.left() + 16.0, y), 32.0, &icons::PREV, i > 0, tr("上一个音（←）")).clicked() {
                go = Some(i - 1);
            }
            if widgets::round(ui, "note-next", pos2(r.left() + 54.0, y), 32.0, &icons::NEXT, i + 1 < song.sung_notes.len(), tr("下一个音（→）")).clicked() {
                go = Some(i + 1);
            }
            if let Some(to) = go {
                view.selected = Some(song.sung_notes[to].start_secs);
                view.reveal = true;
            }
            let secs = n.start_secs.max(0.0);
            let at = format!("{}:{:04.1}", (secs / 60.0) as u32, secs % 60.0);
            ui.painter().text(pos2(r.left() + 82.0, y), Align2::LEFT_CENTER, tf!("第 {i} / {n} 个 · {at}", i = i + 1, n = song.sung_notes.len(), at = at), theme::sans(12.5), DIM);
            say(ui, width, &tf!("唱的是 {sung}", sung = pitch_text(n.sung)), TEXT);
            if n.drift >= 0.08 {
                say(ui, width, &tf!("音内缓慢漂移最多 {n} 音分", n = format!("{:.0}", n.drift * 100.0)), DIM);
            }
            ui.add_space(4.0);

            // Walk through larger automatic corrections without losing zoom.
            let labels = [tr("下一处偏差"), tr("贴近半音")];
            if let Some(action) = chip_row(ui, "note-quick", width, &labels, usize::MAX) {
                if action == 0 {
                    let notes = &song.sung_notes;
                    let to = ((i+1)..notes.len()).chain(0..i)
                        .filter(|&j| (notes[j].sung - notes[j].placed).abs() >= 0.25).next();
                    if let Some(j) = to {
                        view.selected = Some(notes[j].start_secs);
                        view.cursor = notes[j].start_secs.max(0.);
                        view.reveal = true;
                        if let Some(p) = &song.preview { p.seek(view.cursor); }
                    } else { view.refused = Some(tr("其余音符的修正量都小于 25 音分。").into()); }
                } else {
                    edit.pitch = Some(shown_pitch(&n, &edit).round());
                    edit.bypass = false;
                    (changed, settled) = (true,true);
                }
            }

            // How its pitch is decided.
            let mode = if edit.bypass {
                2
            } else if edit.pitch.is_some() {
                1
            } else {
                0
            };
            if let Some(picked) = chip_row(ui, "note-mode", width, &[tr("自动"), tr("手动"), tr("不修")], mode).filter(|p| *p != mode) {
                (edit.pitch, edit.bypass) = match picked {
                    0 => (None, false),
                    1 => (Some((shown_pitch(&n, &NoteEdit { bypass: false, ..edit }) * 100.0).round() / 100.0), false),
                    _ => (None, true),
                };
                (changed, settled) = (true, true);
            }
            let hint = match mode {
                0 => tr("跟随自动修音：现在选的模式把它放在哪里，它就在哪里。"),
                1 => tr("这个音放在你定的音高上，离多远都照办。"),
                _ => tr("这个音的音高保持你唱的样子，不修。"),
            };
            say(ui, width, hint, DIM);
            // Split where the play cursor is (or in the middle).
            let heard = song.heard();
            let at = split_at(&song.sung_notes, &heard, i, view.cursor);
            if can_split(&n, at) {
                let r = block(ui, width, 40.0);
                let split = widgets::pill(ui, "note-split", pos2(r.left(), r.center().y), 34.0, Some(&icons::CUT), tr("拆成两个音"), Pill::Frost, true).0;
                let split = split.on_hover_text(tr("在光标处拆开，光标不在这个音里就从中间拆开；两部分各自修音（S，或按住 Ctrl 点音符）。"));
                if split.hovered() {
                    view.split_hint = Some(at);
                }
                if split.clicked() {
                    match split_edits(song, &heard, i, at) {
                        Ok(edits) => (*change, view.selected) = (Some(Change::Layout(edits)), Some(at)),
                        Err(why) => view.refused = Some(why),
                    }
                }
            } else {
                say(ui, width, tr("这个音太短，不能再拆开。"), FAINT);
            }
            if !edit.bypass {
                let pitch = edit.pitch.unwrap_or(n.placed);
                let semitone = pitch.round();
                let r = block(ui, width, 34.0);
                let step = stepper(ui, "note-pitch", r, tr("音高"), &note_name(semitone), tr("每次移动一个半音（↑ ↓）。"));
                if step != 0 {
                    edit.pitch = Some(((pitch + step as f32) * 100.0).round() / 100.0);
                    (changed, settled) = (true, true);
                }
                let mut cents = (pitch - semitone) * 100.0;
                let shown = tf!("{n} 音分", n = format!("{cents:+.0}"));
                let moved = slider(ui, width, "note-cents", tr("微调"), &mut cents, -50.0..=50.0, 1.0, 0.0, &shown, tr("在这个音上下各 50 音分之内微调；双击回到正中。"));
                if moved.changed {
                    edit.pitch = Some(semitone + cents / 100.0);
                    changed = true;
                }
                settled |= moved.settled;
                let mut vibrato = edit.vibrato.unwrap_or(general);
                let shown = if edit.vibrato.is_some() { format!("{:.0}%", vibrato * 100.0) } else { tf!("{n}%（跟随）", n = format!("{:.0}", vibrato * 100.0)) };
                let moved = slider(ui, width, "note-vibrato", tr("颤音"), &mut vibrato, 0.0..=1.5, 0.05, general, &shown, tr("这个音保留多少颤音：0 拉直，100% 原样，超过 100% 加深。双击回到跟随总设置。"));
                if moved.changed {
                    edit.vibrato = if (vibrato - general).abs() < 1e-3 { None } else { Some(vibrato) };
                    changed = true;
                }
                settled |= moved.settled;
                let mut drift = edit.drift.unwrap_or(general_drift);
                let shown = if edit.drift.is_some() { format!("{:.0}%", drift * 100.0) } else { tf!("{n}%（跟随）", n = format!("{:.0}", drift * 100.0)) };
                let moved = slider(ui, width, "note-drift", tr("漂移修正"), &mut drift, 0.0..=1.0, 0.05, general_drift, &shown, tr("消除此音中缓慢的音高漂移（逐渐偏低或偏高），保留颤音和字头。双击恢复跟随总设置。"));
                if moved.changed {
                    edit.drift = if (drift - general_drift).abs() < 1e-3 { None } else { Some(drift) };
                    changed = true;
                }
                settled |= moved.settled;
                // The glide in from the note before, when the two are sung
                // without a break.
                match n.glide_ms {
                    Some(auto) => {
                        let mut glide = edit.glide_ms.unwrap_or(auto);
                        let shown = if edit.glide_ms.is_some() { format!("{glide:.0} ms") } else { tf!("自动 {n} ms", n = format!("{auto:.0}")) };
                        let moved = slider(ui, width, "note-glide", tr("过渡"), &mut glide, 0.0..=300.0, 5.0, auto, &shown, tr("从上一个音滑进这个音用的时间。自动：跟着你唱的滑音；0 是直接跳过去。双击回到自动。"));
                        if moved.changed {
                            edit.glide_ms = if (glide - auto).abs() < 0.5 { None } else { Some(glide) };
                            changed = true;
                        }
                        settled |= moved.settled;
                    }
                    None => say(ui, width, tr("前面有停顿，这个音没有过渡。"), FAINT),
                }
            }
            // When it is heard: earlier or later, longer or shorter. Its
            // end, when it runs straight into the next note, is where that
            // one starts.
            let heard = song.heard();
            let bounds = song.take_bounds().unwrap_or((f64::MIN / 4.0, f64::MAX / 4.0));
            let (hs, he) = heard[i];
            let (offset, length) = (hs - n.start_secs, he - hs);
            let longer = length - (n.end_secs - n.start_secs);
            let r = block(ui, width, 34.0);
            if time_block {
                ui.scroll_to_rect(r, Some(egui::Align::Min));
            }
            let step = stepper(ui, "note-time", r, tr("位置"), &shift_text(offset), tr("将整个音提前或推后，每次 10 毫秒（Alt + ←/→）。也可左右拖动音符。"));
            let mut nudge = |edge: Edge, step: i32| {
                let (lo, hi) = timing::reach(&song.sung_notes, &heard, i, i, edge, bounds);
                let by = (step as f64 * NUDGE_SECS).clamp(lo, hi);
                if by != 0.0 {
                    *change = Some(Change::All(time_edits(song, &song.edits, &heard, i, i, edge, by)));
                }
            };
            if step != 0 {
                nudge(Edge::Whole, step);
            }
            let r = block(ui, width, 34.0);
            let shown = if longer.abs() < 5e-4 { format!("{:.0} ms", length * 1000.0) } else { format!("{:.0} ms ({:+.0})", length * 1000.0, longer * 1000.0) };
            let step = stepper(ui, "note-length", r, tr("长度"), &shown, tr("延长或缩短此音（移动终点），每次 10 毫秒。也可拖动音符两端。"));
            if step != 0 {
                nudge(Edge::End, step);
            }
            if song.sung_notes.get(i + 1).is_some_and(|next| timing::connected(&n, next)) {
                say(ui, width, tr("后面连着下一个音：这个音拉长，下一个音就变短。"), FAINT);
            }
            timing_pills(ui, width, "note-time", (tr("对齐原唱"), can_align), offset.abs() > 5e-4 || longer.abs() > 5e-4, (i, i), change);
            ui.add_space(4.0);

            let shown = format!("{:+.1} dB", edit.gain_db);
            let moved = slider(ui, width, "note-gain", tr("音量"), &mut edit.gain_db, -12.0..=12.0, 0.5, 0.0, &shown, tr("只把这个音调大或调小。"));
            changed |= moved.changed;
            settled |= moved.settled;
            let shown = if edit.formant == 0.0 { tr("不变").to_string() } else { format!("{:+.2}", edit.formant) };
            let moved = slider(ui, width, "note-formant", tr("音色"), &mut edit.formant, -4.0..=4.0, 0.25, 0.0, &shown, tr("移动共振峰，单位是半音：往右更亮更细，往左更暗更厚。音高不变。"));
            changed |= moved.changed;
            settled |= moved.settled;

            ui.add_space(6.0);
            let r = block(ui, width, 40.0);
            if widgets::pill(ui, "note-reset", pos2(r.left(), r.center().y), 34.0, Some(&icons::UNDO), tr("还原这个音"), Pill::Frost, edit.cleared() != edit).0.on_hover_text(tr("去掉这个音上的所有手动修改（Delete）。")).clicked() {
                edit = edit.cleared();
                (changed, settled) = (true, true);
            }
            ui.add_space(4.0);
            say(ui, width, tr("手动修改仅适用于当前录音，重新录音或导入其他人声后将清空。"), FAINT);

            if changed {
                view.draft = Some(edit);
            }
            if settled {
                view.draft = None;
                *change = Some(Change::Set(edit));
            }
        });
    }

    /// Aligning to the original singer: how far, and the actions, in a
    /// panel below the header button.
    fn align_pop(&mut self, ui: &mut Ui, change: &mut Option<Change>, acts: &mut Vec<Act>) {
        const WIDTH: f32 = 330.0;
        const PAD: f32 = 18.0;
        let Some(anchor) = self.note_view.align_anchor else { return };
        let Some(song) = self.song.as_ref() else { return };
        let ctx = ui.ctx().clone();
        let measure = ui.painter().clone();
        let width = WIDTH - 2.0 * PAD;
        let intro = widgets::wrap(&measure, tr("逐句比对演唱与原唱，将每个音的起点和终点移向原唱的时间，音高不变。"), theme::sans(12.0), DIM, width);
        let chosen = chosen_run(&song.sung_notes, self.note_view.selected, self.note_view.range);
        let (all, some) = (tr("全部对齐"), tr("对齐选中的音"));
        let both = widgets::pill_width(&measure, all, false, 34.0) + 8.0 + widgets::pill_width(&measure, some, false, 34.0) <= width;
        let retimed = song.retimed();
        let status = match retimed {
            0 => tr("还没有改过哪个音的时间。").to_string(),
            1 => tr("现在有 1 个音的时间改过。").to_string(),
            n => tf!("现在有 {n} 个音的时间改过。", n = n),
        };
        let status = widgets::wrap(&measure, &status, theme::sans(11.5), FAINT, width);
        // As tall as what was in it when it was last drawn; the first time,
        // about that.
        let measured = egui::Id::new(("notes-align-height", crate::lang::current().code()));
        let height = PAD + 26.0 + 6.0 + intro.size().y + 6.0 + 8.0 + 2.0 * 52.0 + 6.0 + if both { 40.0 } else { 80.0 } + 40.0 + status.size().y + 6.0 + PAD;
        let height = ctx.data(|d| d.get_temp::<f32>(measured)).unwrap_or(height);
        let screen = ctx.screen_rect();
        let left = (anchor.right() - WIDTH).clamp(screen.left() + 8.0, (screen.right() - WIDTH - 8.0).max(screen.left() + 8.0));
        let rect = Rect::from_min_size(pos2(left, anchor.bottom() + 8.0), vec2(WIDTH, height));
        self.note_view.align_rect = Some(rect);
        let studio = &mut self.settings.studio;
        let (mut close, mut settled) = (false, false);
        egui::Area::new(egui::Id::new("notes-align-pop")).order(egui::Order::Foreground).fixed_pos(rect.min).constrain(false).show(&ctx, |ui| {
            // Presses on the panel stay on it.
            ui.allocate_rect(rect, Sense::hover());
            ui.interact(rect, ui.id().with("panel"), Sense::click_and_drag());
            let painter = ui.painter().clone();
            painter.add(egui::Shadow { offset: [0, 18], blur: 50, spread: 0, color: Color32::from_black_alpha(140) }.as_shape(rect, 16.0));
            theme::slab(&painter, rect, 16.0, Color32::from_rgb(31, 47, 92), Color32::from_rgb(17, 27, 58));
            painter.rect_stroke(rect, 16.0, Stroke::new(1.0_f32, white(28)), StrokeKind::Inside);
            let mut body = child(ui, rect.shrink(PAD), "notes-align-body");
            let ui = &mut body;
            let r = block(ui, width, 26.0);
            ui.painter().text(pos2(r.left(), r.center().y), Align2::LEFT_CENTER, tr("对齐原唱"), theme::bold(15.0), TEXT);
            close |= widgets::round(ui, "notes-align-close", pos2(r.right() - 12.0, r.center().y), 26.0, &icons::CLOSE, true, tr("收起（Esc）")).clicked();
            ui.add_space(6.0);
            let r = block(ui, width, intro.size().y + 6.0);
            ui.painter().galley(r.min, intro, DIM);
            ui.add_space(8.0);
            let v = studio.align_strength;
            settled |= slider(ui, width, "notes-align-strength", tr("力度"), &mut studio.align_strength, 0.0..=1.0, 0.05, 0.8, &format!("{:.0}%", v * 100.0), tr("每个音移向原唱时间的比例：100% 完全对齐，50% 移动一半。")).settled;
            let v = studio.align_max_ms;
            settled |= slider(ui, width, "notes-align-max", tr("最多移动"), &mut studio.align_max_ms, 30.0..=400.0, 10.0, 150.0, &format!("{v:.0} ms"), tr("单个音的最大移动量。偏差更大的音通常是有意的处理，只移动到此上限。")).settled;
            ui.add_space(6.0);
            let r = block(ui, width, 40.0);
            // At 0 % nothing would move.
            let can = studio.align_strength > 0.0;
            let (pill, used) = widgets::pill(ui, "notes-align-all", pos2(r.left(), r.center().y), 34.0, None, all, Pill::Solid, can);
            if pill.on_hover_text(if can { tr("将所有音移向原唱的时间，可以撤销。") } else { tr("力度为 0%：不会移动任何音。") }).clicked() {
                *change = Some(Change::Align(None));
            }
            let at = if both {
                pos2(r.left() + used + 8.0, r.center().y)
            } else {
                let r = block(ui, width, 40.0);
                pos2(r.left(), r.center().y)
            };
            if widgets::pill(ui, "notes-align-some", at, 34.0, None, some, Pill::Frost, can && chosen.is_some()).0.on_hover_text(if can { tr("仅移动选中的音（按住 Shift 点击音符可多选）。") } else { tr("力度为 0%：不会移动任何音。") }).clicked() {
                *change = Some(Change::Align(chosen));
            }
            let r = block(ui, width, 40.0);
            if widgets::pill(ui, "notes-align-back", pos2(r.left(), r.center().y), 30.0, Some(&icons::UNDO), tr("所有音回到唱的时间"), Pill::Ghost, retimed > 0).0.on_hover_text(tr("将所有音的位置和长度恢复为原始演唱，其他手动修改不变。")).clicked() {
                *change = Some(Change::AsSung(None));
            }
            ui.add_space(6.0);
            let r = block(ui, width, status.size().y);
            ui.painter().galley(r.min, status, FAINT);
            let used = r.bottom() + PAD - rect.top();
            if (used - height).abs() > 0.5 {
                ctx.data_mut(|d| d.insert_temp(measured, used));
                ctx.request_repaint();
            }
        });
        // A press anywhere else puts it away.
        let pressed = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None });
        if close || pressed.is_some_and(|p| !rect.contains(p) && !anchor.contains(p)) {
            self.note_view.align_open = false;
        }
        if settled {
            acts.push(Act::Studio);
        }
    }

    /// Arrow keys move the chosen note or the choice (with Shift, the end
    /// of a run of notes; with Alt, the note or the run 10 ms earlier or
    /// later, with Alt + Shift 1 ms), Delete takes the note back, S splits
    /// it, M joins the run, Ctrl+Z undoes, Escape leaves. Up, down and
    /// Delete act on every note of a run.
    fn notes_keys(&mut self, ui: &Ui, panel: Rect, acts: &mut Vec<Act>, change: &mut Option<Change>) {
        let (up, down, left, right, delete, undo, escape, shift) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                i.modifiers.command && i.key_pressed(Key::Z),
                i.key_pressed(Key::Escape),
                i.modifiers.shift,
            )
        });
        let (split, merge) = ui.input(|i| (i.key_pressed(Key::S) && !i.modifiers.command, i.key_pressed(Key::M) && !i.modifiers.command));
        let alt = ui.input(|i| i.modifiers.alt);
        // Escape first puts the alignment settings away, then lets go of a
        // run of notes, then leaves.
        if escape && !std::mem::take(&mut self.note_view.align_open) && self.note_view.range.take().is_none() {
            acts.push(Act::Notes(false));
        }
        if undo || ui.input(|i|i.modifiers.command && i.key_pressed(Key::Y)) {
            *change=Some(if undo && !shift {Change::Undo}else{Change::Redo});
            return;
        }
        if ui.input(|i| i.key_pressed(Key::B) && !i.modifiers.command) {
            if let Some(song) = self.song.as_ref().filter(|s| s.original.is_some()) {
                *change = Some(Change::Compare(!song.comparing));
            }
            return;
        }
        // Over the panel the arrows belong to the control under the pointer.
        if ui.ctx().pointer_hover_pos().is_some_and(|p| panel.contains(p)) {
            return;
        }
        let view = &mut self.note_view;
        let Some(song) = self.song.as_ref() else { return };
        let Some(i) = view.selected.and_then(|s| song.sung_notes.iter().position(|n| same(n.start_secs, s))) else { return };
        let note = song.sung_notes[i];
        let edit = song.edit_of(&note);
        // A run of notes moves and is taken back all together.
        let run = chosen_run(&song.sung_notes, view.selected, view.range).filter(|(a, b)| a < b);
        if let (Some((a, b)), true) = (run, up || down || delete) {
            let step = if alt { 0.01 } else if shift { 0.1 } else { 1.0 } * if up { 1.0 } else { -1.0 };
            let edits = run_edits(song, &song.sung_notes[a..=b], |n, e| {
                if delete {
                    e.cleared()
                } else {
                    NoteEdit { pitch: Some(((shown_pitch(n, &e) + step) * 100.0).round() / 100.0), bypass: false, ..e }
                }
            });
            *change = Some(Change::All(edits));
            return;
        }
        if alt && (left || right) {
            // Earlier or later: the chosen note, or the run, as a whole.
            let (a, b) = run.unwrap_or((i, i));
            let heard = song.heard();
            let bounds = song.take_bounds().unwrap_or((f64::MIN / 4.0, f64::MAX / 4.0));
            let (lo, hi) = timing::reach(&song.sung_notes, &heard, a, b, Edge::Whole, bounds);
            let step = if shift { 0.001 } else { NUDGE_SECS };
            let by = (if left { -step } else { step }).clamp(lo, hi);
            if by != 0.0 {
                *change = Some(Change::All(time_edits(song, &song.edits, &heard, a, b, Edge::Whole, by)));
            }
        } else if up || down {
            let step = if alt { 0.01 } else if shift { 0.1 } else { 1.0 } * if up { 1.0 } else { -1.0 };
            let pitch = ((shown_pitch(&note, &edit) + step) * 100.0).round() / 100.0;
            *change = Some(Change::Set(NoteEdit { pitch: Some(pitch), bypass: false, ..edit }));
        } else if delete {
            *change = Some(Change::Set(edit.cleared()));
        } else if shift && (left || right) {
            // The run of chosen notes grows or shrinks at its other end.
            let end = view.range.and_then(|s| song.sung_notes.iter().position(|n| same(n.start_secs, s))).unwrap_or(i);
            let to = if left { end.checked_sub(1) } else { Some(end + 1).filter(|t| *t < song.sung_notes.len()) };
            if let Some(to) = to {
                view.range = (to != i).then_some(song.sung_notes[to].start_secs);
            }
        } else if (left && i > 0) || (right && i + 1 < song.sung_notes.len()) {
            view.selected = Some(song.sung_notes[if left { i - 1 } else { i + 1 }].start_secs);
            view.range = None;
            view.reveal = true;
        } else if split {
            let heard = song.heard();
            let at = split_at(&song.sung_notes, &heard, i, view.cursor);
            match split_edits(song, &heard, i, at) {
                Ok(edits) => (*change, view.selected) = (Some(Change::Layout(edits)), Some(at)),
                Err(why) => view.refused = Some(why),
            }
        } else if merge {
            if let Some((a, b)) = chosen_run(&song.sung_notes, view.selected, view.range).filter(|(a, b)| a < b) {
                match merge_edits(song, &song.sung_notes[a..=b]) {
                    Ok(edits) => *change = Some(Change::Layout(edits)),
                    Err(why) => view.refused = Some(why),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(start: f64, end: f64) -> SungNote {
        SungNote { start_secs: start, end_secs: end, sung: 60.0, placed: 60.0, edited: false, glide_ms: None, drift: 0.0, heard_start_secs: start, heard_end_secs: end }
    }

    #[test]
    fn the_header_and_the_words_fit_in_every_language() {
        let ctx = egui::Context::default();
        let _alone = crate::lang::alone();
        let before = crate::lang::current();
        for lang in crate::lang::Lang::ALL {
            crate::lang::set(lang);
            theme::setup(&ctx, lang);
            let _ = ctx.run(egui::RawInput::default(), |_| {});
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                // The smallest window is 1120 wide, less a margin each side.
                let layout = header_layout(&ctx.debug_painter(), 1072.0, true, 12);
                assert!(layout.status_under.is_some(), "{lang:?}: no room for whether the song is being built");
            });
        }
        crate::lang::set(before);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let p = ctx.debug_painter();
            let line = "And every word of it is there to be read";
            let wide = words_in(&p, line, 400.0).unwrap();
            assert_eq!((wide.rows.len(), wide.text()), (1, line));
            let narrow = words_in(&p, line, 150.0).unwrap();
            assert!(narrow.rows.len() == 2 && narrow.size().x <= 150.5);
            assert!(words_in(&p, line, 60.0).is_none(), "no shortened words");
        });
    }

    /// Where `notes` are heard with `edits` (take starting at `base`).
    fn heard(notes: &[SungNote], base: f64, edits: &[NoteEdit]) -> Vec<(f64, f64)> {
        timing::heard(notes, |i| edit_for(edits, notes[i].start_secs - base).map_or((0.0, 0.0), NoteEdit::shifts), (base, base + 10.0))
    }

    #[test]
    fn dragging_a_note_or_its_ends_writes_the_edges_it_owns() {
        // A take from 2 s: two notes sung on into each other, a pause, a third.
        let base = 2.0;
        let notes = [note(3.0, 3.5), note(3.5, 4.0), note(4.5, 5.0)];
        let none = heard(&notes, base, &[]);
        assert_eq!(none, vec![(3.0, 3.5), (3.5, 4.0), (4.5, 5.0)]);
        let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;

        // The second, 100 ms later as a whole: the first meets it, the
        // pause before the third gets shorter.
        let later = retimed(&notes, base, &[], &none, (1, 1), Edge::Whole, 0.1);
        assert_eq!(later.len(), 1, "{later:?}");
        assert_eq!((later[0].start_secs, later[0].start_shift_ms, later[0].end_shift_ms), (1.5, 100.0, 100.0));
        let now = heard(&notes, base, &later);
        assert!(close(now[0], (3.0, 3.6)) && close(now[1], (3.6, 4.1)) && close(now[2], (4.5, 5.0)), "{now:?}");

        // The end of the first is the start of the second.
        let longer = retimed(&notes, base, &later, &now, (0, 0), Edge::End, 0.05);
        let now = heard(&notes, base, &longer);
        assert!(close(now[0], (3.0, 3.65)) && close(now[1], (3.65, 4.1)), "{now:?}");
        // The start of the third, and its end (its own before the end of
        // the take), each alone.
        let start = retimed(&notes, base, &longer, &now, (2, 2), Edge::Start, -0.2);
        let now = heard(&notes, base, &start);
        assert!(close(now[2], (4.3, 5.0)), "{now:?}");
        let end = retimed(&notes, base, &start, &now, (2, 2), Edge::End, 0.3);
        assert!(close(heard(&notes, base, &end)[2], (4.3, 5.3)));

        // A run moves together, and other settings of a note stay.
        let louder = [NoteEdit { start_secs: 1.0, gain_db: 3.0, ..Default::default() }];
        let run = retimed(&notes, base, &louder, &none, (0, 1), Edge::Whole, -0.05);
        let now = heard(&notes, base, &run);
        assert!(close(now[0], (2.95, 3.45)) && close(now[1], (3.45, 3.95)), "{now:?}");
        assert!(run.iter().any(|e| e.start_secs == 1.0 && e.gain_db == 3.0 && e.start_shift_ms == -50.0));
        // Back where it was: nothing left to keep.
        let back = retimed(&notes, base, &later, &heard(&notes, base, &later), (1, 1), Edge::Whole, -0.1);
        assert!(back.is_empty(), "{back:?}");
    }

    #[test]
    fn a_note_moved_or_stretched_is_split_where_the_cursor_is_heard() {
        // A take from 2 s, one note from 3 to 4 s with a pause on each side.
        let base = 2.0;
        let one = [note(3.0, 4.0)];
        let close = |a: f64, b: f64| (a - b).abs() < 1.5e-3;
        // The parts of `one` after a split at `at`, and where they are heard.
        let parts = |at: f64, edits: &[NoteEdit]| {
            let two = [note(3.0, at), note(at, 4.0)];
            heard(&two, base, edits)
        };

        // Moved 150 ms later (as 对齐原唱 may move it): the cursor at 3.6 s
        // heard is 3.45 s sung, and the parts stay where they were heard.
        let moved = [NoteEdit { start_secs: 1.0, start_shift_ms: 150.0, end_shift_ms: 150.0, gain_db: 2.0, ..Default::default() }];
        let now = heard(&one, base, &moved);
        let at = split_at(&one, &now, 0, 3.6);
        assert!(close(at, 3.45), "{at}");
        let edits = split(&one, base, &moved, &now, 0, at).unwrap();
        let second = edits.iter().find(|e| e.split).unwrap();
        assert!(close(second.start_secs, 1.45) && second.start_shift_ms == 150.0 && second.gain_db == 2.0, "{edits:?}");
        let after = parts(at, &edits);
        assert!(close(after[0].0, 3.15) && close(after[0].1, 3.6) && close(after[1].0, 3.6) && close(after[1].1, 4.15), "{after:?}");

        // Made 500 ms longer: the attack is not stretched, so the moment
        // heard at 3.8 s was sung later than an even reading says; the cut
        // is heard at the cursor all the same and the ends stay.
        let longer = [NoteEdit { start_secs: 1.0, end_shift_ms: 500.0, ..Default::default() }];
        let now = heard(&one, base, &longer);
        let at = split_at(&one, &now, 0, 3.8);
        let even = 3.0 + 0.8 / 1.5;
        assert!(at > even + 0.005 && at < 3.6, "{at}");
        let edits = split(&one, base, &longer, &now, 0, at).unwrap();
        let after = parts(at, &edits);
        assert!(close(after[0].0, 3.0) && close(after[0].1, 3.8) && close(after[1].0, 3.8) && close(after[1].1, 4.5), "{after:?}");
        // With the cursor outside it, in its middle as heard.
        let at = split_at(&one, &now, 0, 1.0);
        let after = parts(at, &split(&one, base, &longer, &now, 0, at).unwrap());
        assert!(close(after[0].1, 3.75), "{after:?}");
        // Too near an end: refused.
        assert!(split(&one, base, &longer, &now, 0, 3.05).is_err());

        // Joined back where it was split, as it was: the end as moved.
        let joined = merged(&[note(3.0, at), note(at, 4.0)], base, &split(&one, base, &longer, &now, 0, at).unwrap()).unwrap();
        assert_eq!(joined, longer.to_vec());
    }

    #[test]
    fn joined_notes_end_where_the_last_one_ended() {
        // Two notes with a 200 ms pause between them (a take from 2 s).
        let base = 2.0;
        let (a, b) = (note(3.0, 3.5), note(3.7, 4.2));
        // The first's end dragged 150 ms later: once joined, that end is
        // inside the note, and the joined note ends where the second did.
        let dragged = [NoteEdit { start_secs: 1.0, end_shift_ms: 150.0, pitch: Some(61.0), ..Default::default() }];
        let edits = merged(&[a, b], base, &dragged).unwrap();
        assert_eq!(edits.len(), 2, "{edits:?}");
        assert!(edits.iter().any(|e| e.joined && (e.start_secs - 1.7).abs() < 1e-9));
        let kept = edit_for(&edits, 1.0).unwrap();
        assert_eq!((kept.pitch, kept.end_shift_ms), (Some(61.0), 0.0));
        assert_eq!(heard(&[note(3.0, 4.2)], base, &edits), vec![(3.0, 4.2)]);
        // The second's end moved 80 ms: the joined note's end goes with it.
        let both = [dragged[0], NoteEdit { start_secs: 1.7, end_shift_ms: 80.0, ..Default::default() }];
        let edits = merged(&[a, b], base, &both).unwrap();
        assert!((heard(&[note(3.0, 4.2)], base, &edits)[0].1 - 4.28).abs() < 1e-6, "{edits:?}");
        // Taken apart again where they were joined: the second comes back
        // where the joined note is heard there, with its settings and its
        // end; the pause before it moves with it.
        let joined = note(3.0, 4.2);
        let now = heard(&[joined], base, &edits);
        let cut = note_map(&[joined], &now, 0).heard_at(3.7);
        let apart = split(&[joined], base, &edits, &now, 0, 3.7).unwrap();
        assert!(!apart.iter().any(|e| e.joined), "{apart:?}");
        assert!(apart.iter().all(|e| e.pitch == Some(61.0)), "{apart:?}");
        let parts = heard(&[a, b], base, &apart);
        assert!((parts[1].0 - cut).abs() < 1e-3 && (parts[1].1 - 4.28).abs() < 1e-6, "{parts:?} {cut}");
        assert!((parts[0].1 + 0.2 - parts[1].0).abs() < 1e-6 && parts[0].0 == 3.0, "{parts:?}");
    }

    /// The editor as it is used, without a window: a note is chosen, moved,
    /// heard, taken back, compared and put back, all with the pointer and
    /// the keys.
    #[test]
    #[ignore = "requires an isolated AMS_LIBRARY (an empty folder)"]
    fn a_walk_through_the_note_editor() {
        use egui::{Event, Modifiers, PointerButton};
        let library = std::path::PathBuf::from(std::env::var_os("AMS_LIBRARY").expect("AMS_LIBRARY"));
        assert!(std::fs::read_dir(&library).unwrap().next().is_none(), "an empty folder, not a library in use");
        let ctx = egui::Context::default();
        let root = tempfile::tempdir().unwrap();
        ams_engine::silent_output_only();
        let mut app = App::new(crate::app::Launch { lang: Some("zh-Hans".into()), ..Default::default() });
        theme::setup(&ctx, crate::lang::current());
        let (song, settings) = crate::song::sung_song(root.path());
        (app.settings.studio, app.settings.tune_mode) = (settings.studio.clone(), settings.tune_mode.clone());
        app.song = Some(song);
        app.note_view.set_open(true);

        // One frame of the view with `events`: every text and its middle.
        let frame = |app: &mut App, events: Vec<Event>| -> Vec<(String, Pos2)> {
            let modifiers = events.iter().find_map(|e| if let Event::Key { modifiers, .. } = e { Some(*modifiers) } else { None }).unwrap_or_default();
            let input = egui::RawInput { events, modifiers, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1120.0, 750.0))), ..Default::default() };
            let mut acts = vec![];
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.notes_view(ui, Rect::from_min_max(pos2(24.0, 60.0), pos2(1096.0, 728.0)), &mut acts));
            });
            for act in acts {
                app.apply(act, &ctx);
            }
            let settings = app.settings.clone();
            app.song.as_mut().unwrap().tick(&settings).unwrap();
            output.shapes.into_iter().filter_map(|s| if let egui::Shape::Text(t) = s.shape { Some((t.galley.text().to_string(), t.pos + t.galley.size() * 0.5)) } else { None }).collect()
        };
        let place = |app: &mut App, text: &str| frame(app, vec![]).into_iter().find(|t| t.0 == text).unwrap_or_else(|| panic!("missing {text}")).1;
        let button = |pos: Pos2, pressed: bool| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let drag = |app: &mut App, from: Pos2, to: Pos2| {
            frame(app, vec![Event::PointerMoved(from)]);
            frame(app, vec![button(from, true)]);
            for i in 1..=4 {
                frame(app, vec![Event::PointerMoved(from + (to - from) * (i as f32 / 4.0))]);
            }
            frame(app, vec![button(to, false)]);
            frame(app, vec![Event::PointerMoved(pos2(560.0, 700.0))]);
        };
        let key = |app: &mut App, key: Key, modifiers: Modifiers| {
            for pressed in [true, false] {
                frame(app, vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
            }
        };
        let settle = |app: &mut App| {
            while app.song.as_ref().is_some_and(|s| s.building() || s.preview_pending() || s.heard_early()) {
                frame(app, vec![]);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        // Where a time and a pitch are on screen, read off the rulers.
        let at = |app: &mut App, secs: f64, midi: f32| {
            let (a, b) = (place(app, &clock(3.0)), place(app, &clock(8.0)));
            let (low, high) = (place(app, &note_name(60.0)), place(app, &note_name(65.0)));
            pos2(a.x + (b.x - a.x) * ((secs - 3.0) / 5.0) as f32, low.y + (high.y - low.y) * (midi - 60.0) / 5.0)
        };
        let edits = |app: &App| app.song.as_ref().unwrap().edits.clone();
        let says = |app: &mut App, text: &str| frame(app, vec![]).iter().any(|t| t.0 == text);
        frame(&mut app, vec![]);

        // A click chooses the note; nothing is changed by it.
        let note = app.song.as_ref().unwrap().sung_notes[5];
        let middle = (note.start_secs + note.end_secs) / 2.0;
        let from = at(&mut app, middle, note.placed);
        drag(&mut app, from, from);
        assert_eq!(app.note_view.selected, Some(note.start_secs));
        assert!(edits(&app).is_empty() && says(&mut app, tr("选中的音")));

        // Dragged two semitones up while the song plays: heard early, and
        // the header says so, then the finished song.
        app.apply(Act::PreviewAt(5.0), &ctx);
        settle(&mut app);
        assert!(app.song.as_ref().unwrap().preview.is_some());
        let to = at(&mut app, middle, note.placed + 2.0);
        let from = at(&mut app, middle, note.placed);
        drag(&mut app, from, to);
        let made = edits(&app);
        assert!(made.len() == 1 && (made[0].pitch.unwrap() - note.placed - 2.0).abs() < 0.51 && !made[0].retimed(), "{made:?}");
        let (mut early, mut said) = (false, false);
        while app.song.as_ref().is_some_and(|s| s.building()) {
            let texts = frame(&mut app, vec![]);
            early |= app.song.as_ref().unwrap().heard_early();
            said |= texts.iter().any(|t| t.0 == tr("可以听了，成品生成中…"));
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(early && said, "heard early {early}, said {said}");
        settle(&mut app);
        assert!(app.song.as_ref().unwrap().finished_current() && says(&mut app, tr("手动改了 1 个音")));

        // Undo and redo with the keys and with the header's two buttons,
        // beside the button that starts and stops listening.
        key(&mut app, Key::Z, Modifiers::COMMAND);
        assert!(edits(&app).is_empty() && app.song.as_ref().unwrap().notes_current());
        key(&mut app, Key::Y, Modifiers::COMMAND);
        assert_eq!(edits(&app), made);
        let layout = header_layout(&ctx.debug_painter(), 1072.0, true, 1);
        let redo = pos2(1096.0 - layout.listen_width - STEP_ROOM - STEP_KEY / 2.0, place(&mut app, tr("停止试听")).y);
        let undo = redo - vec2(STEP_PITCH, 0.0);
        drag(&mut app, undo, undo);
        assert!(edits(&app).is_empty());
        drag(&mut app, redo, redo);
        assert_eq!(edits(&app), made);
        settle(&mut app);

        // Listening to the voice as sung ends with the next change: it
        // would not be heard.
        key(&mut app, Key::B, Modifiers::NONE);
        assert!(app.song.as_ref().unwrap().comparing);
        key(&mut app, Key::ArrowUp, Modifiers::NONE);
        assert!(!app.song.as_ref().unwrap().comparing);
        assert!((edits(&app)[0].pitch.unwrap() - made[0].pitch.unwrap() - 1.0).abs() < 0.02);

        // The note put back, then all of them; both can be taken back.
        key(&mut app, Key::Delete, Modifiers::NONE);
        assert!(edits(&app).is_empty());
        key(&mut app, Key::Z, Modifiers::COMMAND);
        assert_eq!(edits(&app).len(), 1);
        settle(&mut app);
        let reset = place(&mut app, tr("全部还原"));
        drag(&mut app, reset, reset);
        assert!(edits(&app).is_empty() && app.message.as_ref().is_some_and(|m| m.1 == tr("已还原 1 个音的手动修改。")));
        assert!(app.undo_toast == app.message.as_ref().map(|m| m.1.clone()) && app.undo_notes());
        app.apply(Act::Studio, &ctx);
        settle(&mut app);
        let song = app.song.as_ref().unwrap();
        assert!(song.finished_current() && song.notes_current());

        // The console's reset takes the settings, not the notes, and is
        // taken back whole; in between nothing else is offered.
        app.settings.use_tune_preset("electronic");
        app.settings.studio.chain = ams_sing::session::ChainSettings::spacious();
        app.song.as_mut().unwrap().solo_vocal = Some(true);
        let mine = app.settings.studio.clone();
        app.reset_console();
        let said = app.message.clone().unwrap().1;
        assert!(app.settings.tune_mode == "natural" && app.settings.studio != mine && app.song.as_ref().unwrap().solo_vocal.is_none());
        assert!(edits(&app).len() == 1 && app.can_undo_reset(&said) && !app.can_undo_reset("something else"));
        app.settings.studio.strength += 0.1;
        assert!(!app.can_undo_reset(&said), "not over a change made since");
        app.settings.studio.strength -= 0.1;
        app.undo_reset();
        assert!(app.settings.studio == mine && app.settings.tune_mode == "electronic" && app.song.as_ref().unwrap().solo_vocal == Some(true));
        assert!(app.before_reset.is_none());
    }
}
