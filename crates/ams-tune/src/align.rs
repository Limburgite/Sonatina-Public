//! Singing in time with the original singer: the take is matched with the
//! separated original vocal (the guide), one line of the song at a time,
//! by dynamic time warping on what both sound like moment by moment: the
//! pitch (an octave either way does not matter, the karaoke key change is
//! allowed for), whether there is voice at all, how loud it is and where
//! syllables begin (quick rises in level). Where the start and the end of
//! each note of the take land on the guide says how early or late it was
//! sung; the note is then moved that way by a chosen share, never further
//! than a chosen limit (see [`crate::timing`] for how a move sounds).
//!
//! Both voices are on the song's timeline, so a take already placed after
//! the latency of the recording was compensated is compared where it is
//! heard: what is left is the singer's own timing. A note is left where
//! it is when most of it does not land on the guide's voice near its pitch
//! (a note the original does not have, an ad lib, a wrong note): there the
//! guide says nothing about when it should be.

use crate::timing;
use crate::Note;
use ams_dsp::pitch::PitchTrack;
use serde::{Deserialize, Serialize};

/// The grid both voices are compared on.
const HOP_SECS: f64 = 0.01;
/// Searched on each side of a line besides the furthest shift allowed.
const LINE_PAD_SECS: f64 = 0.3;
/// Moves shorter than this are not made.
const MIN_MOVE_SECS: f64 = 0.005;
/// Share of a note's voiced frames that has to land on the guide's voice,
/// near its pitch, for the note to be moved.
const MIN_MATCH: f32 = 0.5;
/// Semitones (an octave either way not counted) that still count as the
/// same note.
const SAME_NOTE: f32 = 1.5;
/// Added for each step of the warp off the diagonal: without a reason the
/// take stays as it was.
const WARP_PENALTY: f32 = 0.15;
/// Levels this far under the loudest moment of a stretch count as silence.
const RANGE_DB: f32 = 50.0;

/// How loud a voice is over time: decibels (full scale) every `hop_secs`,
/// the first at `offset_secs`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub hop_secs: f64,
    pub offset_secs: f64,
    pub db: Vec<f32>,
}

impl Level {
    /// The level of `samples` (interleaved, `channels` per frame, the first
    /// at 0 s) from `from_secs` to `to_secs`, every [`HOP_SECS`], each
    /// measured over twice that.
    pub fn of(samples: &[f32], channels: usize, rate: u32, from_secs: f64, to_secs: f64) -> Level {
        let channels = channels.max(1);
        let frames = (samples.len() / channels) as i64;
        let count = (((to_secs - from_secs) / HOP_SECS).ceil().max(0.0) as usize) + 1;
        // The energy of each stretch of one hop, every sample read once: a
        // moment's level is that of the hop before it and the hop after it.
        let edge = |k: i64| (((from_secs + (k as f64 - 1.0) * HOP_SECS) * rate as f64).round() as i64).clamp(0, frames);
        let blocks: Vec<(f64, i64)> = (0..=count as i64)
            .map(|k| {
                let (a, b) = (edge(k) as usize, edge(k + 1) as usize);
                let energy = samples[a * channels..b * channels].iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>();
                (energy, (b - a) as i64 * channels as i64)
            })
            .collect();
        let db = (0..count)
            .map(|k| {
                let (energy, n) = (blocks[k].0 + blocks[k + 1].0, blocks[k].1 + blocks[k + 1].1);
                if n == 0 {
                    return -120.0;
                }
                (10.0 * (energy / n as f64).max(1e-12).log10()) as f32
            })
            .collect();
        Level { hop_secs: HOP_SECS, offset_secs: from_secs, db }
    }

    /// The same level on another timeline, `secs` later.
    pub fn moved_by(mut self, secs: f64) -> Level {
        self.offset_secs += secs;
        self
    }

    fn at(&self, secs: f64) -> f32 {
        if self.hop_secs <= 0.0 {
            return -120.0;
        }
        let i = ((secs - self.offset_secs) / self.hop_secs).round();
        if i < 0.0 {
            return -120.0;
        }
        self.db.get(i as usize).copied().unwrap_or(-120.0)
    }
}

/// One voice as the alignment hears it, on the song's timeline.
#[derive(Clone, Copy, Debug)]
pub struct Voice<'a> {
    pub pitch: &'a PitchTrack,
    pub level: &'a Level,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlignOptions {
    /// Share of the way to the guide's timing each note is moved, 0 to 1.
    pub strength: f32,
    /// No edge of a note moves further than this.
    pub max_shift_secs: f64,
    /// Semitones the take was sung above the guide (the karaoke key change).
    pub key_shift: f32,
}

/// What the alignment found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Alignment {
    /// For each note, how far to move its start and its end (seconds; the
    /// end of a note that runs straight into the next is that one's start,
    /// see [`timing`]). `None`: not compared with the guide, left alone.
    pub moves: Vec<Option<(f64, f64)>>,
    /// Notes that had something on the guide to go by.
    pub compared: usize,
    /// Notes that move, and how far on average (the larger of the start's
    /// and the end's move, seconds).
    pub moved: usize,
    pub mean_shift_secs: f64,
}

/// Where each note of a take (`notes`, as sung, on the song's timeline)
/// should be heard to sing with `guide`, comparing one line of the song
/// (`lines`: start and end) at a time. `current`: how far each note's start
/// and end are moved now (see [`crate::NoteEdit::shifts`]), kept for the
/// notes the guide says nothing about. `bounds` are the take's first and
/// last moment on the song's timeline.
pub fn align(take: &Voice, guide: &Voice, lines: &[(f64, f64)], notes: &[Note], current: &[(f64, f64)], opts: &AlignOptions, bounds: (f64, f64)) -> Alignment {
    let max = opts.max_shift_secs.clamp(0.0, timing::MAX_SHIFT_SECS);
    let strength = opts.strength.clamp(0.0, 1.0) as f64;
    let mut result = Alignment { moves: vec![None; notes.len()], ..Default::default() };
    if notes.is_empty() || max <= 0.0 || strength <= 0.0 {
        return result;
    }
    // Each note is compared within the line its middle falls in (or the
    // nearest one, half a pad away at most), else in a stretch of its own.
    let pad = max + LINE_PAD_SECS;
    let mut groups: Vec<((f64, f64), Vec<usize>)> = lines.iter().map(|&(a, b)| ((a - pad, b + pad), Vec::new())).collect();
    let mut lonely: Vec<((f64, f64), Vec<usize>)> = Vec::new();
    for (i, note) in notes.iter().enumerate() {
        let middle = (note.start_secs + note.end_secs) / 2.0;
        let away = |&(a, b): &(f64, f64)| if middle < a { a - middle } else if middle > b { middle - b } else { 0.0 };
        let nearest = lines.iter().enumerate().min_by(|x, y| away(x.1).total_cmp(&away(y.1))).filter(|(_, line)| away(line) <= pad / 2.0);
        match nearest {
            Some((line, _)) => groups[line].1.push(i),
            // Outside every line: with the notes next to it, if they are
            // outside too and near enough.
            None => match lonely.last_mut().filter(|(window, _)| note.start_secs - pad <= window.1) {
                Some((window, members)) => {
                    window.1 = note.end_secs + pad;
                    members.push(i);
                }
                None => lonely.push(((note.start_secs - pad, note.end_secs + pad), vec![i])),
            },
        }
    }
    groups.extend(lonely);
    let mut found: Vec<Option<(f64, f64)>> = vec![None; notes.len()];
    for ((a, b), members) in groups.iter().filter(|(_, members)| !members.is_empty()) {
        let first = members.iter().map(|i| notes[*i].start_secs).fold(f64::INFINITY, f64::min);
        let last = members.iter().map(|i| notes[*i].end_secs).fold(f64::NEG_INFINITY, f64::max);
        let window = (a.min(first - pad), b.max(last + pad));
        let warp = Warp::new(take, guide, window, opts.key_shift);
        let path = warp.path(((max / HOP_SECS).ceil() as usize) + 3);
        for &i in members {
            found[i] = warp.offsets(&path, &notes[i]);
        }
    }
    // A share of the way, never further than the limit; a note keeps at
    // least half its length.
    let mut shifts: Vec<(f64, f64)> = (0..notes.len()).map(|i| current.get(i).copied().unwrap_or_default()).collect();
    for (i, note) in notes.iter().enumerate() {
        let Some((start, end)) = found[i] else { continue };
        let towards = |secs: f64| {
            let secs = (secs * strength).clamp(-max, max);
            if secs.abs() < MIN_MOVE_SECS {
                0.0
            } else {
                secs
            }
        };
        let (start, mut end) = (towards(start), towards(end));
        let length = note.end_secs - note.start_secs;
        if length + end - start < 0.5 * length {
            end = start;
        }
        shifts[i] = (start, end);
    }
    // Made possible (lines compared apart may not overlap) and read back as
    // moves of each note's edges.
    let spans = timing::heard(notes, |i| shifts[i], bounds);
    for (i, note) in notes.iter().enumerate() {
        if found[i].is_none() {
            continue;
        }
        result.compared += 1;
        let (start, end) = (spans[i].0 - note.start_secs, spans[i].1 - note.end_secs);
        let (start, end) = (if start.abs() < 1e-9 { 0.0 } else { start }, if end.abs() < 1e-9 { 0.0 } else { end });
        result.moves[i] = Some((start, end));
        if start != 0.0 || end != 0.0 {
            result.moved += 1;
            result.mean_shift_secs += start.abs().max(end.abs());
        }
    }
    if result.moved > 0 {
        result.mean_shift_secs /= result.moved as f64;
    }
    result
}

/// Both voices over one stretch of the song, on a common grid.
struct Warp {
    from: f64,
    take: Features,
    guide: Features,
}

/// What a voice sounds like at each moment of the grid.
struct Features {
    /// MIDI number, 0 where there is no voice.
    pitch: Vec<f32>,
    /// Level from 0 (silence) to 1 (the loudest of the stretch).
    level: Vec<f32>,
    /// How quickly the level rises there, 0 to 1: syllables beginning.
    onset: Vec<f32>,
}

impl Features {
    fn new(voice: &Voice, from: f64, count: usize, transpose: f32) -> Features {
        let time = |i: usize| from + i as f64 * HOP_SECS;
        let pitch: Vec<f32> = (0..count).map(|i| voice.pitch.at(time(i)).map_or(0.0, |m| m + transpose)).collect();
        let db: Vec<f32> = (0..count).map(|i| voice.level.at(time(i))).collect();
        let top = db.iter().copied().fold(-120.0f32, f32::max);
        let level: Vec<f32> = db.iter().map(|d| ((d - (top - RANGE_DB)) / RANGE_DB).clamp(0.0, 1.0)).collect();
        let rise: Vec<f32> = (0..count).map(|i| (level[i] - level[i.saturating_sub(3)]).max(0.0)).collect();
        let most = rise.iter().copied().fold(0.0f32, f32::max);
        let onset = if most > 0.05 { rise.iter().map(|r| r / most).collect() } else { vec![0.0; count] };
        Features { pitch, level, onset }
    }
}

/// Semitones between two pitches, an octave either way not counted.
fn apart(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(12.0);
    d.min(12.0 - d)
}

impl Warp {
    fn new(take: &Voice, guide: &Voice, (from, to): (f64, f64), key_shift: f32) -> Warp {
        let count = ((to - from) / HOP_SECS).ceil().max(1.0) as usize + 1;
        Warp { from, take: Features::new(take, from, count, 0.0), guide: Features::new(guide, from, count, key_shift) }
    }

    fn len(&self) -> usize {
        self.take.pitch.len()
    }

    /// How unlike take frame `i` is guide frame `j`.
    fn cost(&self, i: usize, j: usize) -> f32 {
        let (t, g) = (&self.take, &self.guide);
        let pitch = match (t.pitch[i] > 0.0, g.pitch[j] > 0.0) {
            (true, true) => (apart(t.pitch[i], g.pitch[j]) / 3.0).min(1.0),
            (false, false) => 0.0,
            _ => 1.0,
        };
        pitch + 0.8 * (t.onset[i] - g.onset[j]).abs() + 0.4 * (t.level[i] - g.level[j]).abs()
    }

    /// The cheapest way through both, from their first frames to their
    /// last, never more than `band` frames apart: for each take frame, the
    /// guide frame it matches (the middle, where it matches several).
    fn path(&self, band: usize) -> Vec<f64> {
        let n = self.len();
        let width = 2 * band + 1;
        let cell = |i: usize, j: usize| -> Option<usize> { (j + band >= i && j <= i + band && j < n).then(|| i * width + (j + band - i)) };
        let mut total = vec![f32::INFINITY; n * width];
        for i in 0..n {
            for j in i.saturating_sub(band)..(i + band + 1).min(n) {
                let c = self.cost(i, j);
                let best = if i == 0 && j == 0 {
                    0.0
                } else {
                    let diagonal = (i > 0 && j > 0).then(|| cell(i - 1, j - 1)).flatten().map_or(f32::INFINITY, |k| total[k]);
                    let down = (i > 0).then(|| cell(i - 1, j)).flatten().map_or(f32::INFINITY, |k| total[k] + WARP_PENALTY);
                    let across = (j > 0).then(|| cell(i, j - 1)).flatten().map_or(f32::INFINITY, |k| total[k] + WARP_PENALTY);
                    diagonal.min(down).min(across)
                };
                if let Some(k) = cell(i, j) {
                    total[k] = best + c;
                }
            }
        }
        // Back from the end.
        let (mut sum, mut count) = (vec![0.0f64; n], vec![0usize; n]);
        let (mut i, mut j) = (n - 1, n - 1);
        loop {
            sum[i] += j as f64;
            count[i] += 1;
            if i == 0 && j == 0 {
                break;
            }
            let at = |i: usize, j: usize, penalty: f32| cell(i, j).map_or(f32::INFINITY, |k| total[k] + penalty);
            let diagonal = if i > 0 && j > 0 { at(i - 1, j - 1, 0.0) } else { f32::INFINITY };
            let down = if i > 0 { at(i - 1, j, WARP_PENALTY) } else { f32::INFINITY };
            let across = if j > 0 { at(i, j - 1, WARP_PENALTY) } else { f32::INFINITY };
            if diagonal <= down && diagonal <= across {
                (i, j) = (i - 1, j - 1);
            } else if down <= across {
                i -= 1;
            } else {
                j -= 1;
            }
        }
        (0..n).map(|i| if count[i] > 0 { sum[i] / count[i] as f64 } else { i as f64 }).collect()
    }

    /// How far `note`'s start and end are from where they land on the guide
    /// (guide minus take, seconds), or `None` when the note mostly does not
    /// land on the guide's voice near its pitch.
    fn offsets(&self, path: &[f64], note: &Note) -> Option<(f64, f64)> {
        let n = self.len();
        let frame = |secs: f64| (((secs - self.from) / HOP_SECS).round().max(0.0) as usize).min(n - 1);
        let (first, last) = (frame(note.start_secs), frame(note.end_secs).saturating_sub(1).max(frame(note.start_secs)));
        let (mut voiced, mut matched) = (0usize, 0usize);
        for (i, at) in path.iter().enumerate().take(last + 1).skip(first) {
            if self.take.pitch[i] <= 0.0 {
                continue;
            }
            voiced += 1;
            let j = (at.round() as usize).min(n - 1);
            if self.guide.pitch[j] > 0.0 && apart(self.take.pitch[i], self.guide.pitch[j]) <= SAME_NOTE {
                matched += 1;
            }
        }
        if voiced == 0 || (matched as f32) < MIN_MATCH * voiced as f32 {
            return None;
        }
        // Where the edges land: the middle of a few frames at each, so one
        // uncertain frame does not decide.
        let shift = |frames: std::ops::RangeInclusive<usize>| {
            let mut d: Vec<f64> = frames.map(|i| path[i] - i as f64).collect();
            d.sort_by(f64::total_cmp);
            d[d.len() / 2] * HOP_SECS
        };
        let start = shift(first..=(first + 2).min(last));
        let end = shift(last.saturating_sub(2).max(first)..=last);
        Some((start, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A voice singing `notes` (start, end, MIDI) on a 10 ms grid from 0 to
    /// `secs`, loud where it sings and silent elsewhere.
    fn voice(notes: &[(f64, f64, f32)], secs: f64) -> (PitchTrack, Level) {
        let count = (secs / HOP_SECS) as usize;
        let mut midi = vec![0.0f32; count];
        let mut db = vec![-90.0f32; count];
        for &(a, b, m) in notes {
            for k in ((a / HOP_SECS).round() as usize)..((b / HOP_SECS).round() as usize).min(count) {
                midi[k] = m;
                // A little louder at the start of each note.
                let into = k as f64 * HOP_SECS - a;
                db[k] = if into < 0.05 { -8.0 } else { -12.0 };
            }
        }
        let confidence = vec![1.0; count];
        (PitchTrack { hop_secs: HOP_SECS, offset_secs: 0.0, midi, confidence }, Level { hop_secs: HOP_SECS, offset_secs: 0.0, db })
    }

    fn note(a: f64, b: f64, m: f32) -> Note {
        Note { start_secs: a, end_secs: b, sung: m, placed: m, edited: false, glide_ms: None, drift: 0.0, heard_start_secs: a, heard_end_secs: b }
    }

    #[test]
    fn known_offsets_between_two_voices_are_found() {
        // The guide: two notes sung without a break, then two after pauses.
        let guide = [(1.0, 1.5, 60.0), (1.5, 2.0, 62.0), (2.4, 3.0, 64.0), (3.5, 4.2, 65.0)];
        // The take: 80 ms late into the first pair (and 50 ms late out of
        // it), 60 ms early on the third, 120 ms late on the fourth and an
        // octave down; and an ad lib the guide does not have.
        let sung = [(1.08, 1.58, 60.0), (1.58, 2.05, 62.0), (2.34, 2.94, 64.0), (3.62, 4.25, 53.0), (4.6, 4.9, 67.0)];
        let (gp, gl) = voice(&guide, 6.0);
        let (tp, tl) = voice(&sung, 6.0);
        let notes: Vec<Note> = sung.iter().map(|&(a, b, m)| note(a, b, m)).collect();
        let lines = [(0.9, 2.1), (2.3, 4.3)];
        let run = |strength: f32, max: f64| {
            let opts = AlignOptions { strength, max_shift_secs: max, key_shift: 0.0 };
            align(&Voice { pitch: &tp, level: &tl }, &Voice { pitch: &gp, level: &gl }, &lines, &notes, &[], &opts, (0.0, 6.0))
        };
        let full = run(1.0, 0.2);
        let close = |a: f64, b: f64| (a - b).abs() <= 0.011;
        let moves: Vec<(f64, f64)> = full.moves[..4].iter().map(|m| m.expect("compared")).collect();
        assert!(close(moves[0].0, -0.08) && close(moves[1].0, -0.08) && close(moves[1].1, -0.05), "{full:?}");
        assert!(close(moves[2].0, 0.06) && close(moves[2].1, 0.06), "{full:?}");
        assert!(close(moves[3].0, -0.12) && close(moves[3].1, -0.05), "{full:?}");
        // The ad lib is left alone; the end of the first note is the start
        // of the second.
        assert_eq!(full.moves[4], None);
        assert!(close(moves[0].1, moves[1].0));
        assert_eq!((full.compared, full.moved), (4, 4));
        assert!((full.mean_shift_secs - (0.08 + 0.08 + 0.06 + 0.12) / 4.0).abs() < 0.01, "{full:?}");

        // Half of the way; and never further than 50 ms.
        let half = run(0.5, 0.2);
        assert!(close(half.moves[2].unwrap().0, 0.03) && close(half.moves[3].unwrap().0, -0.06), "{half:?}");
        let near = run(1.0, 0.05);
        assert!(near.moves.iter().flatten().all(|(a, b)| a.abs() <= 0.05 + 1e-9 && b.abs() <= 0.05 + 1e-9), "{near:?}");
        assert!(close(near.moves[3].unwrap().0, -0.05));
        // Nothing to do at 0 %.
        assert_eq!(run(0.0, 0.2).moved, 0);
    }

    #[test]
    fn a_take_in_time_stays_and_a_silent_guide_says_nothing() {
        let sung = [(1.0, 1.6, 60.0), (2.0, 2.5, 64.0)];
        let (p, l) = voice(&sung, 4.0);
        let notes: Vec<Note> = sung.iter().map(|&(a, b, m)| note(a, b, m)).collect();
        let opts = AlignOptions { strength: 1.0, max_shift_secs: 0.2, key_shift: 0.0 };
        // Moved by hand before: back where it was sung, as the guide has it.
        let same = align(&Voice { pitch: &p, level: &l }, &Voice { pitch: &p, level: &l }, &[(0.9, 2.6)], &notes, &[(0.1, 0.1), (0.0, 0.0)], &opts, (0.0, 4.0));
        assert_eq!(same.moves, vec![Some((0.0, 0.0)); 2]);
        assert_eq!((same.compared, same.moved), (2, 0), "{same:?}");
        let (quiet, hush) = voice(&[], 4.0);
        let none = align(&Voice { pitch: &p, level: &l }, &Voice { pitch: &quiet, level: &hush }, &[], &notes, &[], &opts, (0.0, 4.0));
        assert_eq!((none.compared, none.moved), (0, 0));
        assert_eq!(none.moves, vec![None; 2]);
        // Sung three semitones up after a key change of +3, 50 ms late: the
        // same notes, moved back.
        let late = [(1.05, 1.65, 63.0), (2.05, 2.55, 67.0)];
        let (up, up_level) = voice(&late, 4.0);
        let notes_up: Vec<Note> = late.iter().map(|&(a, b, m)| note(a, b, m)).collect();
        let shifted = AlignOptions { key_shift: 3.0, ..opts };
        let moved = align(&Voice { pitch: &up, level: &up_level }, &Voice { pitch: &p, level: &l }, &[(0.9, 2.6)], &notes_up, &[], &shifted, (0.0, 4.0));
        assert_eq!((moved.compared, moved.moved), (2, 2), "{moved:?}");
        assert!(moved.moves.iter().flatten().all(|(a, b)| (a + 0.05).abs() <= 0.011 && (b + 0.05).abs() <= 0.011), "{moved:?}");
        // Without the key change those are other notes: left alone.
        let wrong = align(&Voice { pitch: &up, level: &up_level }, &Voice { pitch: &p, level: &l }, &[(0.9, 2.6)], &notes_up, &[], &opts, (0.0, 4.0));
        assert_eq!(wrong.compared, 0, "{wrong:?}");
    }

    #[test]
    fn the_level_is_measured_where_asked() {
        let rate = 1000;
        let mut x = vec![0.0f32; 2 * rate as usize * 2];
        for s in &mut x[2000..4000] {
            *s = 0.5;
        }
        let level = Level::of(&x, 2, rate, 0.5, 1.5);
        assert_eq!(level.offset_secs, 0.5);
        assert!(level.at(0.6) < -100.0 && (level.at(1.3) - 20.0 * 0.5f32.log10()).abs() < 0.01, "{level:?}");
    }
}
