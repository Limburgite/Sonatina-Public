//! Word-by-word lyrics: when each character (or syllable) of a lyric line is
//! sung, so the line can light up as it is sung instead of sweeping across
//! at an even pace.
//!
//! The clue is the melody of the original singer. Inside a line it is cut
//! into notes, and the sung units of the text are laid onto them:
//!
//! * Chinese, Japanese and Korean: one unit per character (Japanese small
//!   kana and the long-vowel mark belong to the character before them);
//! * space-separated languages: words, cut into syllables by their vowels.
//!
//! When there are more notes than units, a unit spans several notes (a
//! melisma); the boundaries kept are the clearest ones, a breath or
//! consonant gap before a note being clearer than a glide to a new pitch.
//! When there are fewer notes than units, the longest notes carry more than
//! one unit. When the melody says nothing usable about a line (no notes, or
//! too few for singing at any believable speed), the units are spread
//! evenly over the line.
//!
//! Lyric times are often a little off, imported ones most of all, and a
//! line without an end of its own lasts until the next one starts. So the
//! notes are not simply cut at the times of the lines:
//!
//! * each line starts on a note near its time, chosen for all lines
//!   together: close to the time (a little before it counts less, as
//!   hand-tapped times tend to come late), after a breath rather than in
//!   the middle of a phrase, and leaving every line about as many notes as
//!   it has syllables;
//! * a line's singing ends at a long rest once its notes can carry all its
//!   syllables: what follows in the gap before the next line (backing
//!   vocals, an echo, an ad-lib) is not the line.
//!
//! The result is an estimate ([`Provenance::Estimated`]) cached with the
//! other analyses of the vocal stem, under a fingerprint of the lyric lines:
//! editing the lyrics gives a different fingerprint and the timing is made
//! again.

use ams_core::{Analysis, Provenance};
use ams_dsp::PitchTrack;
use ams_project::{Asset, ProjectDir};
use serde::{Deserialize, Serialize};

pub const WORDS_ANALYZER: &str = "ams-sing.words";
/// 2: lines start on the note nearest their time and end at the rest
/// after their singing (timings made by 1 are made again).
/// 4: recompute from the cleaned reference after backing-spill rejection.
/// 5: from the melody followed over the whole song (`MELODY_VERSION` 6).
/// 6: lines end without the reverb after them (`MELODY_VERSION` 7).
pub const WORDS_VERSION: u32 = 6;

/// A stretch of the melody that stays on one pitch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MelodyNote {
    pub start: f64,
    pub end: f64,
    pub midi: f32,
}

/// One sung unit of a line's text: characters `first..end` (counted in
/// `char`s), and how much singing it takes relative to the others.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Unit {
    pub first: usize,
    pub end: usize,
    pub weight: f32,
}

/// A unit placed in time: characters `first..end` are lit from `start` to
/// `stop` seconds (song time).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimedUnit {
    pub first: u32,
    pub end: u32,
    pub start: f64,
    pub stop: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LineTiming {
    pub units: Vec<TimedUnit>,
    /// The times come from the melody; false when they were spread evenly.
    pub from_melody: bool,
}

/// What is cached: the timing of every line, and the lines it was made for.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WordTiming {
    /// Fingerprint of the lines (times and text) the timing belongs to.
    pub key: String,
    pub lines: Vec<LineTiming>,
}

/// A voiced stretch shorter than this is a glitch of the pitch estimate.
const MIN_NOTE_SECS: f64 = 0.06;
/// A move of more than this many semitones away from the note's pitch,
/// held for `SETTLE_FRAMES`, starts a new note.
const NEW_PITCH: f32 = 0.8;
const SETTLE_FRAMES: usize = 4;
/// A note may start this much before its line does and still be its own,
/// even far from any better candidate.
const EARLY_SECS: f64 = 0.1;
/// A line's singing may start up to this long before its time (the time
/// was tapped late) ...
const STAMP_LATE_SECS: f64 = 0.45;
/// ... or this long after it (tapped early).
const STAMP_EARLY_SECS: f64 = 0.3;
/// Starting a line on a note after a breath is worth up to this many
/// seconds of distance from the line's time: lines tend to start after a
/// breath, syllables inside a phrase do not.
const BREATH_CREDIT: f64 = 0.2;
/// A rest this long earns the whole [`BREATH_CREDIT`].
const BREATH_SECS: f64 = 0.3;
/// What starting a line at its own time, with no note there, costs: a
/// note much further away than this is not the line's start.
const UNSNAPPED_COST: f64 = 0.15;
/// What leaving a line one note short of its syllables costs, in the same
/// seconds, and what a note more than it needs costs (a melisma is normal,
/// so little).
const MISSING_NOTE_COST: f64 = 0.15;
const EXTRA_NOTE_COST: f64 = 0.03;
/// A rest at least this long can end a line's singing, once the notes
/// before it can carry the whole line ...
const END_REST_SECS: f64 = 0.6;
/// ... and a rest this long can end it even with fewer notes than
/// syllables, when those notes are long enough to carry them.
const LONG_REST_SECS: f64 = 1.2;
/// Sung seconds per syllable that make notes "long enough" above.
const CARRY_SECS_PER_UNIT: f64 = 0.35;
/// Fewer seconds of melody per unit than this is faster than anyone sings:
/// the notes found are not the line's.
const MIN_SECS_PER_UNIT: f64 = 0.08;
/// Evenly spread units never take longer than this each, so a line with a
/// long gap after it does not crawl.
const EVEN_SECS_PER_UNIT: f64 = 0.6;

/// Cut the melody into notes: voiced runs, split where the pitch settles
/// somewhere new. Fragments shorter than [`MIN_NOTE_SECS`] join the
/// neighbour closer in pitch.
pub fn melody_notes(melody: &PitchTrack) -> Vec<MelodyNote> {
    let hop = melody.hop_secs.max(1e-4);
    let min_frames = ((MIN_NOTE_SECS / hop).round() as usize).max(1);
    let mut out = Vec::new();
    let midi = &melody.midi;
    let mut i = 0;
    while i < midi.len() {
        if midi[i] <= 0.0 {
            i += 1;
            continue;
        }
        let run_start = i;
        while i < midi.len() && midi[i] > 0.0 {
            i += 1;
        }
        let run = &midi[run_start..i];
        if run.len() < min_frames {
            continue;
        }
        // Split points inside the run: where the pitch leaves the level of
        // the current piece and stays away.
        let mut pieces: Vec<(usize, usize)> = Vec::new();
        let mut piece_start = 0;
        let mut sum = 0.0f32;
        let mut count = 0usize;
        let mut k = 0;
        while k < run.len() {
            let level = if count > 0 { sum / count as f32 } else { run[k] };
            let away = |m: f32| (m - level).abs() > NEW_PITCH;
            if count > 0 && away(run[k]) && run[k..].iter().take(SETTLE_FRAMES).all(|m| away(*m)) && k + SETTLE_FRAMES <= run.len() {
                pieces.push((piece_start, k));
                piece_start = k;
                sum = 0.0;
                count = 0;
                continue;
            }
            sum += run[k];
            count += 1;
            k += 1;
        }
        pieces.push((piece_start, run.len()));
        // Short pieces (scoops, glitches) join the neighbour closer in
        // pitch; between two equally close, the next one (a scoop leads
        // into a note).
        let level = |p: &(usize, usize)| {
            let mut v: Vec<f32> = run[p.0..p.1].to_vec();
            v.sort_by(f32::total_cmp);
            v[v.len() / 2]
        };
        let mut j = 0;
        while pieces.len() > 1 && j < pieces.len() {
            if pieces[j].1 - pieces[j].0 >= min_frames {
                j += 1;
                continue;
            }
            let here = level(&pieces[j]);
            let into_previous = match (j.checked_sub(1).map(|p| level(&pieces[p])), pieces.get(j + 1).map(level)) {
                (Some(before), Some(after)) => (before - here).abs() < (after - here).abs(),
                (Some(_), None) => true,
                _ => false,
            };
            if into_previous {
                pieces[j - 1].1 = pieces[j].1;
                pieces.remove(j);
            } else {
                pieces[j + 1].0 = pieces[j].0;
                pieces.remove(j);
            }
        }
        for p in pieces {
            out.push(MelodyNote { start: melody.time(run_start + p.0), end: melody.time(run_start + p.1), midi: level(&p) });
        }
    }
    out
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3134F) || c == '々' || c == '〆' || c == 'ヶ'
}

fn is_kana(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x3096 | 0x309D..=0x309F | 0x30A1..=0x30FA | 0x30FC..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3131..=0x318E)
}

/// Kana that do not start a sung beat of their own: small kana make one
/// sound with the kana before them.
fn joins_previous(c: char) -> bool {
    "ぁぃぅぇぉゃゅょゎゕゖァィゥェォャュョヮヵㇰㇱㇲㇳㇴㇵㇶㇷㇸㇹㇺㇻㇼㇽㇾㇿｧｨｩｪｫｬｭｮ".contains(c)
}

/// Marks that lengthen the sound before them: the long-vowel mark and the
/// small tsu (a held stop).
fn lengthens_previous(c: char) -> bool {
    matches!(c, 'ー' | 'ｰ' | 'っ' | 'ッ' | 'ｯ')
}

fn is_vowel(c: char) -> bool {
    "aeiouyàáâãäåæèéêëìíîïòóôõöøœùúûüýÿāēīōūǎěǐǒǔAEIOUYÀÁÂÃÄÅÆÈÉÊËÌÍÎÏÒÓÔÕÖØŒÙÚÛÜÝ".contains(c)
}

/// Syllables of a word in a space-separated language, as character ranges
/// of the word: one per group of vowels, the consonants between two groups
/// split before the last one (or kept together when they are a common
/// pair such as "th"). A final silent "e" (English, French) is not a
/// syllable of its own.
pub fn syllables(word: &[char]) -> Vec<(usize, usize)> {
    let lower: Vec<char> = word.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    // 'y' is a consonant at the start of a word or before a vowel.
    let vowel = |i: usize| -> bool {
        let c = lower[i];
        if c == 'y' {
            return i > 0 && !lower.get(i + 1).map_or(false, |n| is_vowel(*n) && *n != 'y');
        }
        is_vowel(c)
    };
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < lower.len() {
        if vowel(i) {
            let start = i;
            while i < lower.len() && vowel(i) {
                i += 1;
            }
            groups.push((start, i));
        } else {
            i += 1;
        }
    }
    // Silent final e: "love", "time", "lune"; not "the", "table", "free".
    if groups.len() > 1 {
        let last = *groups.last().unwrap();
        let ends_in_e = last.1 == lower.len() && last.1 - last.0 == 1 && lower[last.0] == 'e';
        let le = last.0 >= 2 && lower[last.0 - 1] == 'l' && !vowel(last.0 - 2);
        let previous_end = groups[groups.len() - 2].1;
        if ends_in_e && !le && last.0 > previous_end {
            groups.pop();
        }
    }
    if groups.len() <= 1 {
        return vec![(0, word.len())];
    }
    const ONSETS: [&str; 5] = ["th", "sh", "ch", "ph", "wh"];
    let last_group = *groups.last().unwrap();
    let mut cuts = Vec::new();
    for pair in groups.windows(2) {
        let (from, to) = (pair[0].1, pair[1].0);
        let cluster: String = lower[from..to].iter().collect();
        let tail: String = lower[to.saturating_sub(2).max(from)..to].iter().collect();
        // A consonant and a final "le" make the last syllable: lit-tle.
        let final_le = pair[1] == last_group && to + 1 == lower.len() && lower[to] == 'e' && lower[to - 1] == 'l';
        let cut = if to - from <= 1 {
            from
        } else if final_le {
            to - 2
        } else if cluster.starts_with("ck") {
            from + 2
        } else if ONSETS.contains(&cluster.as_str()) {
            from
        } else if to - from >= 3 && ONSETS.contains(&tail.as_str()) {
            to - 2
        } else {
            from + 1
        };
        cuts.push(cut);
    }
    let mut out = Vec::new();
    let mut start = 0;
    for cut in cuts {
        if cut > start {
            out.push((start, cut));
            start = cut;
        }
    }
    out.push((start, word.len()));
    out
}

/// The sung units of a line, in order. Spaces and punctuation are not sung
/// and belong to no unit.
pub fn units(text: &str) -> Vec<Unit> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<Unit> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_han(c) || is_kana(c) || is_hangul(c) {
            let attachable = joins_previous(c) || lengthens_previous(c);
            match out.last_mut() {
                Some(last) if attachable && last.end == i => {
                    last.end = i + 1;
                    if lengthens_previous(c) {
                        last.weight += if matches!(c, 'ー' | 'ｰ') { 1.0 } else { 0.5 };
                    }
                }
                _ => out.push(Unit { first: i, end: i + 1, weight: 1.0 }),
            }
            i += 1;
        } else if c.is_alphanumeric() {
            // A word: letters, digits and apostrophes inside it.
            let start = i;
            while i < chars.len() && !is_han(chars[i]) && !is_kana(chars[i]) && !is_hangul(chars[i]) && (chars[i].is_alphanumeric() || (matches!(chars[i], '\'' | '’') && chars.get(i + 1).map_or(false, |n| n.is_alphabetic()))) {
                i += 1;
            }
            let word = &chars[start..i];
            if word.iter().all(|c| c.is_ascii_digit()) {
                // A number is sung as several syllables nobody can count here.
                out.push(Unit { first: start, end: i, weight: word.len() as f32 });
            } else {
                for (a, b) in syllables(word) {
                    out.push(Unit { first: start + a, end: start + b, weight: 1.0 });
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

/// How clearly a new syllable starts at `note`, after `previous`: a gap
/// (a consonant or a breath) says so most clearly, a change of pitch
/// without a gap less (it may be one syllable gliding over two notes).
fn boundary_strength(previous: &MelodyNote, note: &MelodyNote) -> f64 {
    let gap = (note.start - previous.end).max(0.0);
    let jump = (note.midi - previous.midi).abs() as f64;
    (gap / 0.05).min(3.0) + 0.5 * (jump / 2.0).min(1.0)
}

/// Spread the units evenly from `start`, at most [`EVEN_SECS_PER_UNIT`]
/// each, ending by `end`.
fn even(units: &[Unit], start: f64, end: f64) -> Vec<TimedUnit> {
    let total: f32 = units.iter().map(|u| u.weight).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let length = (end - start).max(0.0).min(total as f64 * EVEN_SECS_PER_UNIT);
    let mut t = start;
    units
        .iter()
        .map(|u| {
            let d = length * (u.weight / total) as f64;
            let timed = TimedUnit { first: u.first as u32, end: u.end as u32, start: t, stop: t + d };
            t += d;
            timed
        })
        .collect()
}

/// Lay `units` onto `notes` (the notes of one line, in order). `None` when
/// the notes cannot be the line's singing.
pub fn assign(units: &[Unit], notes: &[MelodyNote]) -> Option<Vec<TimedUnit>> {
    let (n, m) = (units.len(), notes.len());
    if n == 0 || m == 0 {
        return None;
    }
    let sung: f64 = notes.iter().map(|x| x.end - x.start).sum();
    let weight: f64 = units.iter().map(|u| u.weight as f64).sum();
    if sung / weight.max(1.0) < MIN_SECS_PER_UNIT {
        return None;
    }
    let timed = |u: &Unit, start: f64, stop: f64| TimedUnit { first: u.first as u32, end: u.end as u32, start, stop: stop.max(start) };
    if m >= n {
        // Keep the n - 1 clearest note boundaries; on a tie the earlier one,
        // so that a held syllable is more often the later one (lines tend
        // to end on a long, ornamented note).
        let mut boundaries: Vec<(usize, f64)> = (1..m).map(|k| (k, boundary_strength(&notes[k - 1], &notes[k]))).collect();
        boundaries.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut starts: Vec<usize> = boundaries.into_iter().take(n - 1).map(|b| b.0).collect();
        starts.push(0);
        starts.sort_unstable();
        return Some(
            units
                .iter()
                .enumerate()
                .map(|(j, u)| {
                    let first = starts[j];
                    let last = starts.get(j + 1).map_or(m, |s| *s) - 1;
                    timed(u, notes[first].start, notes[last].end)
                })
                .collect(),
        );
    }
    // Fewer notes than units: every note takes one, and each further unit
    // goes to the note whose units are then longest.
    let mut counts = vec![1usize; m];
    for _ in m..n {
        let k = (0..m).max_by(|a, b| {
            let per = |k: usize| (notes[k].end - notes[k].start) / counts[k] as f64;
            per(*a).total_cmp(&per(*b)).then(b.cmp(a))
        })?;
        counts[k] += 1;
    }
    let mut out = Vec::with_capacity(n);
    let mut next = 0;
    for (note, count) in notes.iter().zip(counts) {
        let group = &units[next..next + count];
        next += count;
        let total: f32 = group.iter().map(|u| u.weight).sum();
        let mut t = note.start;
        for u in group {
            let d = (note.end - note.start) * (u.weight / total.max(1e-6)) as f64;
            out.push(timed(u, t, t + d));
            t += d;
        }
    }
    Some(out)
}

/// The notes of a line, in order, up to where its singing ends: the first
/// rest of [`END_REST_SECS`] or more once the notes before it can carry all
/// `units` (one note each, or for a rest of [`LONG_REST_SECS`], half as
/// many notes or enough sung time). What comes after such a rest, before
/// the next line, is backing vocals, an echo or bleed, not this line; a
/// shorter rest, or one after too few notes, is a breath inside the line.
fn sung_part<'a>(notes: &'a [MelodyNote], units: &[Unit]) -> &'a [MelodyNote] {
    let weight: f64 = units.iter().map(|u| u.weight as f64).sum();
    let mut sung = 0.0;
    for k in 1..notes.len() {
        sung += notes[k - 1].end - notes[k - 1].start;
        let rest = notes[k].start - notes[k - 1].end;
        let carried = k >= units.len() || (rest >= LONG_REST_SECS && (2 * k >= units.len() || sung >= CARRY_SECS_PER_UNIT * weight));
        if rest >= END_REST_SECS && carried {
            return &notes[..k];
        }
    }
    notes
}

/// How unlikely it is that a line timed at `stamp` starts on note `k`:
/// its distance from the time (a note before the time counts less: taps
/// come late), less the credit for a breath before it.
fn start_cost(notes: &[MelodyNote], k: usize, stamp: f64) -> f64 {
    let before = stamp - notes[k].start;
    let distance = if before >= 0.0 { 0.8 * before } else { -1.2 * before };
    let rest = k.checked_sub(1).map_or(f64::INFINITY, |p| notes[k].start - notes[p].end);
    distance - BREATH_CREDIT * (rest / BREATH_SECS).min(1.0)
}

/// The notes a line timed at `stamp` may start on, as (index of its first
/// note, cost). Lines with nothing to sing keep their time: they mark
/// where the singing before them ends.
fn start_candidates(notes: &[MelodyNote], stamp: f64, sung: bool) -> Vec<(usize, f64)> {
    let at_time = notes.partition_point(|n| n.start < stamp - EARLY_SECS);
    if !sung {
        return vec![(at_time, 0.0)];
    }
    let from = notes.partition_point(|n| n.start < stamp - STAMP_LATE_SECS);
    let to = notes.partition_point(|n| n.start <= stamp + STAMP_EARLY_SECS);
    let mut out: Vec<(usize, f64)> = (from..to).map(|k| (k, start_cost(notes, k, stamp))).collect();
    // Starting where the time says is always possible, and never costs
    // more than [`UNSNAPPED_COST`].
    let plain = if at_time < notes.len() { start_cost(notes, at_time, stamp).min(UNSNAPPED_COST) } else { UNSNAPPED_COST };
    match out.iter_mut().find(|c| c.0 == at_time) {
        Some(c) => c.1 = plain,
        None => out.push((at_time, plain)),
    }
    out.sort_by_key(|c| c.0);
    out
}

/// How badly the notes `notes` (a line's, up to the next line's first)
/// fit a line of `units`: notes its singing lacks for its syllables, and
/// notes more than it needs (also those after its singing ended, which
/// may rather be the next line's first).
fn fit_cost(notes: &[MelodyNote], units: &[Unit]) -> f64 {
    if units.is_empty() {
        return 0.0;
    }
    let sung = sung_part(notes, units).len();
    MISSING_NOTE_COST * units.len().saturating_sub(sung) as f64 + EXTRA_NOTE_COST * notes.len().saturating_sub(units.len()) as f64
}

/// The index of the first note of every line, chosen for all lines
/// together (a Viterbi search over the candidates of each line). `limits`
/// is the index past the last note each line may have. `None` when the
/// lines are not in order of time.
fn line_starts(notes: &[MelodyNote], lines: &[(f64, f64, String)], units: &[Vec<Unit>], limits: &[usize]) -> Option<Vec<usize>> {
    let candidates: Vec<Vec<(usize, f64)>> = lines.iter().zip(units).map(|((start, _, _), u)| start_candidates(notes, *start, !u.is_empty())).collect();
    // best[i][c]: the lowest cost of lines 0..=i with line i starting on its
    // candidate c, and the candidate of line i - 1 on that path.
    let mut best: Vec<Vec<(f64, usize)>> = Vec::with_capacity(lines.len());
    for (i, row) in candidates.iter().enumerate() {
        let costs: Vec<(f64, usize)> = row
            .iter()
            .map(|&(first, cost)| match i.checked_sub(1) {
                None => (cost, 0),
                Some(p) => candidates[p]
                    .iter()
                    .enumerate()
                    .filter(|(_, (before, _))| *before <= first)
                    .map(|(c, (before, _))| (best[p][c].0 + fit_cost(&notes[*before..first.min(limits[p]).max(*before)], &units[p]) + cost, c))
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .unwrap_or((f64::INFINITY, 0)),
            })
            .collect();
        best.push(costs);
    }
    let last = lines.len().checked_sub(1)?;
    let (mut c, total) = candidates[last]
        .iter()
        .enumerate()
        .map(|(c, (first, _))| (c, best[last][c].0 + fit_cost(&notes[*first..limits[last].max(*first)], &units[last])))
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    if !total.is_finite() {
        return None;
    }
    let mut starts = vec![0; lines.len()];
    for i in (0..lines.len()).rev() {
        starts[i] = candidates[i][c].0;
        c = best[i][c].1;
    }
    Some(starts)
}

/// The timing of every line over the melody's `notes`. `lines` are
/// (start, end, text) in song time; a line whose end is the next line's
/// start has no end of its own.
pub fn time_lines_over(notes: &[MelodyNote], lines: &[(f64, f64, String)]) -> Vec<LineTiming> {
    let units: Vec<Vec<Unit>> = lines.iter().map(|l| units(&l.2)).collect();
    // A line with an end of its own has no notes after it.
    let open: Vec<bool> = lines.iter().enumerate().map(|(i, (_, end, _))| lines.get(i + 1).map_or(false, |next| (next.0 - end).abs() < 1e-6)).collect();
    let limits: Vec<usize> = lines.iter().zip(&open).map(|((_, end, _), open)| if *open { notes.len() } else { notes.partition_point(|n| n.start < end - EARLY_SECS) }).collect();
    // Each line's notes: from its first up to the next line's first (or
    // its own end). Lines out of order (which a lyric file should not
    // have) each take the notes between their own times instead.
    let windows: Vec<(usize, usize)> = match line_starts(notes, lines, &units, &limits) {
        Some(starts) => (0..lines.len()).map(|i| (starts[i], starts.get(i + 1).copied().unwrap_or(notes.len()).min(limits[i]).max(starts[i]))).collect(),
        None => lines
            .iter()
            .map(|(start, end, _)| {
                let first = notes.partition_point(|n| n.start < start - EARLY_SECS);
                (first, notes.partition_point(|n| n.start < end - EARLY_SECS).max(first))
            })
            .collect(),
    };
    lines
        .iter()
        .enumerate()
        .map(|(i, (start, end, _))| {
            let units = &units[i];
            if units.is_empty() {
                return LineTiming::default();
            }
            let (first, last) = windows[i];
            // A note that runs on past an end of the line's own is cut there.
            let mine: Vec<MelodyNote> = sung_part(&notes[first..last], units).iter().map(|n| if open[i] { *n } else { MelodyNote { end: n.end.min(end.max(n.start)), ..*n } }).collect();
            match assign(units, &mine) {
                Some(timed) => LineTiming { units: timed, from_melody: true },
                None => LineTiming { units: even(units, *start, *end), from_melody: false },
            }
        })
        .collect()
}

/// The timing of one line sung from `start` to `end` over `notes` (all the
/// melody's notes; the line's are picked out).
pub fn time_line(text: &str, start: f64, end: f64, notes: &[MelodyNote]) -> LineTiming {
    time_lines_over(notes, &[(start, end, text.to_string())]).remove(0)
}

/// The timing of every line. `lines` are (start, end, text) in song time.
pub fn time_lines(melody: &PitchTrack, lines: &[(f64, f64, String)]) -> Vec<LineTiming> {
    time_lines_over(&melody_notes(melody), lines)
}

/// A fingerprint of the lines (FNV-1a over times and text).
pub fn lines_key(lines: &[(f64, f64, String)]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            hash ^= *b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
        }
    };
    for (start, end, text) in lines {
        eat(&start.to_bits().to_le_bytes());
        eat(&end.to_bits().to_le_bytes());
        eat(text.as_bytes());
        eat(&[0]);
    }
    format!("{hash:016x}")
}

/// The timing of `lines` from the cache next to the vocal stem's other
/// analyses, or made now (and stored) when the lines changed. A cache that
/// cannot be written only costs making it again next time.
pub fn word_timing(dir: &ProjectDir, vocal: &Asset, melody: &PitchTrack, lines: &[(f64, f64, String)]) -> Vec<LineTiming> {
    let key = lines_key(lines);
    if let Some(cached) = dir.cached_analysis::<WordTiming>(vocal, WORDS_ANALYZER, WORDS_VERSION) {
        if cached.data.key == key && cached.data.lines.len() == lines.len() {
            return cached.data.lines;
        }
    }
    let timed = time_lines(melody, lines);
    let with_text = timed.iter().filter(|l| !l.units.is_empty()).count();
    let confidence = (with_text > 0).then(|| timed.iter().filter(|l| l.from_melody).count() as f32 / with_text as f32);
    let analysis = Analysis {
        analyzer: WORDS_ANALYZER.to_string(),
        analyzer_version: WORDS_VERSION,
        provenance: Provenance::Estimated,
        confidence,
        data: WordTiming { key, lines: timed },
    };
    let _ = dir.store_analysis(vocal, &analysis);
    analysis.data.lines
}

/// How far the wipe has got at `t` over text spans lit one after another:
/// the span it is in (`first..end` characters) and how much of it is lit.
/// Between two spans the earlier one stays fully lit; before the first,
/// nothing is lit (`None`).
pub fn wipe_at(units: &[TimedUnit], t: f64) -> Option<(usize, usize, f32)> {
    let index = units.partition_point(|u| u.start <= t).checked_sub(1)?;
    let u = &units[index];
    let fraction = if t >= u.stop { 1.0 } else { ((t - u.start) / (u.stop - u.start).max(1e-6)) as f32 };
    Some((u.first as usize, u.end as usize, fraction.clamp(0.0, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(start: f64, end: f64, midi: f32) -> MelodyNote {
        MelodyNote { start, end, midi }
    }

    /// A pitch track on a 10 ms grid holding `notes`, silence elsewhere.
    fn track(notes: &[MelodyNote], secs: f64) -> PitchTrack {
        let mut midi = vec![0.0f32; (secs / 0.01).round() as usize];
        for n in notes {
            let (a, b) = ((n.start / 0.01).round() as usize, (n.end / 0.01).round() as usize);
            midi[a..b].fill(n.midi);
        }
        PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }
    }

    fn spans(timing: &LineTiming) -> Vec<(u32, u32, f64, f64)> {
        timing.units.iter().map(|u| (u.first, u.end, (u.start * 100.0).round() / 100.0, (u.stop * 100.0).round() / 100.0)).collect()
    }

    #[test]
    fn units_of_chinese_japanese_korean_and_english() {
        let cut = |t: &str| units(t).iter().map(|u| t.chars().skip(u.first).take(u.end - u.first).collect::<String>()).collect::<Vec<_>>();
        assert_eq!(cut("把晚风，折成纸船！"), ["把", "晚", "风", "折", "成", "纸", "船"]);
        // Small kana and the long-vowel mark join the kana before them.
        assert_eq!(cut("きょうはラーメン"), ["きょ", "う", "は", "ラー", "メ", "ン"]);
        assert_eq!(cut("もっと"), ["もっ", "と"]);
        assert_eq!(cut("사랑해 baby"), ["사", "랑", "해", "ba", "by"]);
        assert_eq!(cut("Twinkle, twinkle little star"), ["Twin", "kle", "twin", "kle", "lit", "tle", "star"]);
        assert_eq!(cut("I love the beautiful time"), ["I", "love", "the", "beau", "ti", "ful", "time"]);
        assert_eq!(cut("don't cry 2024"), ["don't", "cry", "2024"]);
        assert_eq!(cut("corazón"), ["co", "ra", "zón"]);
        assert!(units("……  ！").is_empty());
        let weights: Vec<f32> = units("ラーメン").iter().map(|u| u.weight).collect();
        assert_eq!(weights, [2.0, 1.0, 1.0]);
    }

    #[test]
    fn notes_split_on_silence_and_on_new_pitches_but_not_on_vibrato_or_scoops() {
        let mut t = track(&[note(1.0, 1.5, 60.0), note(1.6, 2.0, 60.0), note(2.0, 2.4, 64.0)], 3.0);
        // Vibrato of half a semitone on the first note, a 30 ms scoop into the third.
        for i in 100..150 {
            t.midi[i] = 60.0 + 0.5 * ((i as f32) * 0.6).sin();
        }
        for i in 200..203 {
            t.midi[i] = 62.0;
        }
        let notes = melody_notes(&t);
        let got: Vec<(f64, f64, f32)> = notes.iter().map(|n| ((n.start * 100.0).round() / 100.0, (n.end * 100.0).round() / 100.0, n.midi.round())).collect();
        assert_eq!(got, [(1.0, 1.5, 60.0), (1.6, 2.0, 60.0), (2.0, 2.4, 64.0)]);
        // A 30 ms blip of voicing is not a note.
        let blip = track(&[note(1.0, 1.03, 60.0)], 2.0);
        assert!(melody_notes(&blip).is_empty());
    }

    #[test]
    fn one_unit_per_note_when_the_counts_match() {
        let notes = [note(1.0, 1.4, 60.0), note(1.5, 1.9, 62.0), note(2.0, 2.9, 64.0)];
        let timing = time_line("你好吗", 1.0, 3.5, &notes);
        assert!(timing.from_melody);
        assert_eq!(spans(&timing), [(0, 1, 1.0, 1.4), (1, 2, 1.5, 1.9), (2, 3, 2.0, 2.9)]);
    }

    #[test]
    fn more_notes_than_characters_keeps_the_clearest_boundaries() {
        // Four characters, six notes. The singer breathes (gaps) before
        // notes 1, 2 and 3; notes 3-4-5 glide without a gap: a melisma on
        // the last character.
        let notes = [
            note(1.0, 1.4, 60.0),
            note(1.5, 1.9, 62.0),
            note(2.0, 2.4, 64.0),
            note(2.5, 2.8, 65.0),
            note(2.8, 3.1, 67.0),
            note(3.1, 3.6, 65.0),
        ];
        let timing = time_line("我们回家", 1.0, 4.0, &notes);
        assert_eq!(spans(&timing), [(0, 1, 1.0, 1.4), (1, 2, 1.5, 1.9), (2, 3, 2.0, 2.4), (3, 4, 2.5, 3.6)]);
        // A melisma in the middle: the glide is on the second character.
        let notes = [note(1.0, 1.4, 60.0), note(1.5, 1.8, 62.0), note(1.8, 2.1, 64.0), note(2.2, 2.6, 62.0)];
        let timing = time_line("天空下", 1.0, 3.0, &notes);
        assert_eq!(spans(&timing), [(0, 1, 1.0, 1.4), (1, 2, 1.5, 2.1), (2, 3, 2.2, 2.6)]);
    }

    #[test]
    fn fewer_notes_than_characters_puts_the_extra_ones_on_the_long_notes() {
        // Five characters on three notes; the last note is long (a repeated
        // pitch the tracker could not split), so it carries three.
        let notes = [note(1.0, 1.3, 60.0), note(1.4, 1.7, 62.0), note(1.8, 3.0, 64.0)];
        let timing = time_line("一闪一闪亮", 1.0, 3.5, &notes);
        assert!(timing.from_melody);
        assert_eq!(spans(&timing), [(0, 1, 1.0, 1.3), (1, 2, 1.4, 1.7), (2, 3, 1.8, 2.2), (3, 4, 2.2, 2.6), (4, 5, 2.6, 3.0)]);
        // Weights: the long-vowel mark makes ラー twice as long as メ.
        let timing = time_line("ラーメ", 0.0, 2.0, &[note(0.0, 0.9, 60.0)]);
        assert_eq!(spans(&timing), [(0, 2, 0.0, 0.6), (2, 3, 0.6, 0.9)]);
    }

    #[test]
    fn no_usable_melody_falls_back_to_even_spacing() {
        // No notes at all: even, at most 0.6 s a character.
        let timing = time_line("没有旋律", 10.0, 30.0, &[]);
        assert!(!timing.from_melody);
        assert_eq!(spans(&timing), [(0, 1, 10.0, 10.6), (1, 2, 10.6, 11.2), (2, 3, 11.2, 11.8), (3, 4, 11.8, 12.4)]);
        // A short line keeps within its own time.
        let timing = time_line("四个字儿", 0.0, 1.0, &[]);
        assert_eq!(timing.units.last().unwrap().stop, 1.0);
        // One 0.2 s note cannot carry eight characters: not believable.
        let timing = time_line("八个字的一句歌词", 0.0, 4.0, &[note(0.5, 0.7, 60.0)]);
        assert!(!timing.from_melody);
        // Notes of the neighbouring lines are not this line's.
        let notes = [note(0.0, 0.9, 60.0), note(3.0, 3.5, 62.0), note(6.0, 7.0, 64.0)];
        let timing = time_line("中间", 2.9, 5.0, &notes);
        assert_eq!(spans(&timing), [(0, 1, 3.0, 3.25), (1, 2, 3.25, 3.5)]);
        // Nothing to sing: nothing to time.
        assert!(time_line("……", 0.0, 2.0, &notes).units.is_empty());
    }

    fn lines(list: &[(f64, f64, &str)]) -> Vec<(f64, f64, String)> {
        list.iter().map(|(a, b, t)| (*a, *b, t.to_string())).collect()
    }

    #[test]
    fn lines_start_on_their_singing_when_their_times_are_a_little_off() {
        // Two lines of four characters, one note each, a breath between.
        let notes = [
            note(1.0, 1.4, 60.0),
            note(1.5, 1.9, 62.0),
            note(2.0, 2.4, 64.0),
            note(2.5, 3.0, 62.0),
            note(4.0, 4.4, 60.0),
            note(4.5, 4.9, 62.0),
            note(5.0, 5.4, 64.0),
            note(5.5, 6.0, 65.0),
        ];
        let first = [(0, 1, 1.0, 1.4), (1, 2, 1.5, 1.9), (2, 3, 2.0, 2.4), (3, 4, 2.5, 3.0)];
        let second = [(0, 1, 4.0, 4.4), (1, 2, 4.5, 4.9), (2, 3, 5.0, 5.4), (3, 4, 5.5, 6.0)];
        // Exact, tapped 0.1 to 0.4 s late, or 0.25 s early: the same.
        for stamp in [3.95, 4.1, 4.2, 4.3, 4.4, 3.75] {
            let timed = time_lines_over(&notes, &lines(&[(0.95, stamp, "我们回家"), (stamp, 8.0, "路上小心")]));
            assert_eq!(spans(&timed[0]), first, "second line at {stamp}");
            assert_eq!(spans(&timed[1]), second, "second line at {stamp}");
        }
        // Sung straight on without a breath, the second line's time 0.25 s
        // late: the syllables counted settle it.
        let notes = [note(1.0, 1.25, 60.0), note(1.3, 1.55, 62.0), note(1.6, 1.85, 64.0), note(1.9, 2.15, 65.0), note(2.2, 2.45, 64.0), note(2.5, 3.0, 62.0)];
        let timed = time_lines_over(&notes, &lines(&[(0.95, 2.15, "一二三"), (2.15, 4.0, "四五六")]));
        assert_eq!(timed[1].units[0].start, 1.9);
        assert_eq!(timed[0].units[2].stop, 1.85);
    }

    #[test]
    fn a_line_keeps_its_last_syllable_after_a_breath() {
        // The first line breathes before its last syllable and the second
        // follows without one, timed exactly: nothing moves.
        let notes = [note(1.0, 1.3, 60.0), note(1.35, 1.65, 62.0), note(1.7, 2.0, 64.0), note(2.35, 2.6, 62.0), note(2.65, 2.95, 60.0), note(3.0, 3.5, 59.0)];
        let timed = time_lines_over(&notes, &lines(&[(0.95, 2.6, "我爱你啊"), (2.6, 5.0, "天空")]));
        assert_eq!(spans(&timed[0])[3], (3, 4, 2.35, 2.6));
        assert_eq!(spans(&timed[1]), [(0, 1, 2.65, 2.95), (1, 2, 3.0, 3.5)]);
    }

    #[test]
    fn backing_vocals_in_the_gap_after_a_line_are_not_its_syllables() {
        // Sung from 1 to 3 s; backing vocals at 6 s, long before the next
        // line at 10 s.
        let notes = [note(1.0, 1.47, 60.0), note(1.5, 3.0, 62.0), note(6.0, 6.8, 67.0), note(6.9, 7.6, 65.0), note(10.0, 10.4, 60.0), note(10.5, 11.0, 62.0)];
        let timed = time_lines_over(&notes, &lines(&[(1.0, 10.0, "我们回家"), (10.0, 14.0, "再见")]));
        assert!(timed[0].from_melody);
        assert_eq!(spans(&timed[0]), [(0, 1, 1.0, 1.47), (1, 2, 1.5, 2.0), (2, 3, 2.0, 2.5), (3, 4, 2.5, 3.0)]);
        // An echo after a short rest, once every syllable has its note.
        let notes = [note(1.0, 1.4, 60.0), note(1.5, 2.2, 62.0), note(3.0, 3.4, 60.0), note(3.5, 4.2, 62.0)];
        assert_eq!(spans(&time_line("回家", 1.0, 6.0, &notes)), [(0, 1, 1.0, 1.4), (1, 2, 1.5, 2.2)]);
        // A rest inside a line, with most of it still to sing, is a breath:
        // the rest of the line comes after it.
        let mut notes = vec![note(1.0, 1.3, 60.0), note(1.35, 1.65, 62.0)];
        notes.extend((0..6).map(|k| note(3.15 + 0.35 * k as f64, 3.45 + 0.35 * k as f64, 64.0 + k as f32)));
        let timed = time_line("你说我是你的唯一", 0.95, 8.0, &notes);
        assert_eq!(spans(&timed)[2], (2, 3, 3.15, 3.45));
        assert_eq!(spans(&timed)[7], (7, 8, 4.9, 5.2));
    }

    #[test]
    fn lines_out_of_order_take_the_notes_between_their_own_times() {
        let notes = [note(1.0, 1.4, 60.0), note(5.0, 5.4, 62.0)];
        let timed = time_lines_over(&notes, &lines(&[(4.9, 6.0, "后"), (0.9, 2.0, "前")]));
        assert_eq!(spans(&timed[0]), [(0, 1, 5.0, 5.4)]);
        assert_eq!(spans(&timed[1]), [(0, 1, 1.0, 1.4)]);
    }

    #[test]
    fn english_syllables_go_onto_notes() {
        let notes = [note(0.0, 0.3, 60.0), note(0.35, 0.6, 60.0), note(0.7, 1.0, 67.0), note(1.05, 1.3, 67.0), note(1.4, 2.4, 69.0)];
        let timing = time_line("Twinkle twinkle star", 0.0, 3.0, &notes);
        assert_eq!(spans(&timing), [(0, 4, 0.0, 0.3), (4, 7, 0.35, 0.6), (8, 12, 0.7, 1.0), (12, 15, 1.05, 1.3), (16, 20, 1.4, 2.4)]);
    }

    #[test]
    fn the_wipe_follows_the_units() {
        let units = [TimedUnit { first: 0, end: 1, start: 1.0, stop: 1.4 }, TimedUnit { first: 2, end: 3, start: 1.6, stop: 2.0 }];
        assert_eq!(wipe_at(&units, 0.5), None);
        assert_eq!(wipe_at(&units, 1.2), Some((0, 1, 0.5)));
        // In the rest between the two, the first stays lit.
        assert_eq!(wipe_at(&units, 1.5), Some((0, 1, 1.0)));
        assert_eq!(wipe_at(&units, 1.9), Some((2, 3, 0.75)));
        assert_eq!(wipe_at(&units, 9.0), Some((2, 3, 1.0)));
    }

    #[test]
    fn timing_is_cached_and_made_again_when_the_lines_change() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("t.amsproj");
        let mut project = ProjectDir::create(&root, "t", 44100).unwrap();
        let wav = dir.path().join("v.wav");
        let mut writer = hound::WavWriter::create(&wav, hound::WavSpec { channels: 1, sample_rate: 8000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int }).unwrap();
        for i in 0..8000 {
            writer.write_sample(((i as f32 * 0.1).sin() * 3000.0) as i16).unwrap();
        }
        writer.finalize().unwrap();
        let vocal = project.import(&wav, ams_project::AssetKind::Imported).unwrap().asset;
        let melody = track(&[note(1.0, 1.4, 60.0), note(1.5, 1.9, 62.0)], 3.0);
        let lines = vec![(1.0, 3.0, "你好".to_string())];
        let first = word_timing(&project, &vocal, &melody, &lines);
        assert_eq!(first[0].units.len(), 2);
        let cached = project.cached_analysis::<WordTiming>(&vocal, WORDS_ANALYZER, WORDS_VERSION).unwrap();
        assert_eq!(cached.data.key, lines_key(&lines));
        assert_eq!(cached.provenance, Provenance::Estimated);
        // Edited text: a different key, made again.
        let edited = vec![(1.0, 3.0, "你好吗".to_string())];
        assert_ne!(lines_key(&edited), lines_key(&lines));
        assert_eq!(word_timing(&project, &vocal, &melody, &edited)[0].units.len(), 3);
        // Moved lines are a change too.
        assert_ne!(lines_key(&[(1.1, 3.0, "你好吗".to_string())]), lines_key(&edited));
    }
}
