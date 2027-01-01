//! Following the original singer when the take is not where the original is:
//! sung early or late, off by the same amount through a whole line, in
//! another key, or not that line at all.
//!
//! The take is looked at one line at a time. For every delay and every
//! offset in pitch (an octave does not matter) the share of the line that
//! then lies on the guide is counted; the pair that explains most of it is
//! how the line was sung. Two things follow from that. The guide can be
//! read where the singer sings it, and a note is compared with the guide
//! relative to its line, so a line sung two semitones low is moved as one
//! instead of half of it being taken for other notes. And a line that fits
//! nowhere (spoken, another line of the song, a second voice) is not this
//! melody: the guide says nothing about it. What a line was meant to be is
//! decided note by note (see `meant`), with a view to the rest of the take:
//! whoever has sung the song so far is most likely still singing it.
//!
//! Only the reading moves, never the recorded sound.

use crate::aim::Grid;
use crate::key::Key;
use crate::meant::{self, Pair};
use ams_dsp::pitch::PitchTrack;

/// A pause this long ends a line.
const PAUSE_SECS: f64 = 0.3;
/// A longer line is parted at its best pause.
const LONGEST_SECS: f64 = 8.0;
/// The furthest a line may be early or late.
pub const MAX_LAG_SECS: f64 = 0.6;
/// The furthest a line may be from the guide's key and still be moved to it.
/// Between here and half an octave the singer chose a second voice.
pub const MAX_LEAN: f32 = 4.6;
/// Delays are tried this far apart.
const LAG_STEP_SECS: f64 = 0.02;
/// Offsets per semitone.
const FINE: usize = 10;
const TURNS: usize = 12 * FINE;
/// Half the width of what counts as lying on the guide, in steps: singing
/// off key within a line still counts in part.
const NEAR: usize = 8;
/// What a second of delay and a semitone of offset cost: of equally good
/// readings the plainest.
const LAG_COST: f32 = 0.12;
const LEAN_COST: f32 = 0.03;
/// What it costs a line to differ from the take as a whole.
const APART: f32 = 0.2;
/// How much likelier (natural logarithm) a line with a delay or an offset of
/// its own has to be the melody: somewhere, every tune fits one.
const ELSEWHERE: f32 = 4.0;
/// How much likelier it has to be with the take's to be taken for that, if
/// it could be the melody with its own as well.
const CERTAIN: f32 = 4.0;
/// Most lines are what the rest of the take is, at most by this much.
const LIKE_THE_REST: f32 = 1.3;
/// Under this many semitones a line is out of tune; over it, it could be a
/// second voice as well.
const OUT_OF_TUNE: f32 = 1.8;
/// How much likelier than that a line in another key has to be, and when
/// others are sung in the song's own key: nobody changes it in between.
/// Moving a second voice onto the melody does more harm than leaving a
/// voice in its own key.
const NOT_A_VOICE: f32 = 3.0;
const NOR_A_CHANGE: f32 = 12.0;
/// A line of the singer's own has to be sung rather than spoken.
const SUNG: f32 = 2.0;
/// Notes (long ones counting more) it takes to say how exact a singer is.
const ENOUGH: f32 = 3.0;
/// The share of a note that has to have a guide for it to be compared.
const COVERED: f32 = 0.35;

/// How one line of the take lies on the guide.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    /// On the timeline both share.
    pub start_secs: f64,
    pub end_secs: f64,
    /// How late (+) or early (−) it was sung.
    pub lag_secs: f64,
    /// Semitones the line as a whole is above the guide (with the key
    /// change), an octave either way left out; one on notes of the singer's
    /// own: above the notes of the song.
    pub lean: f32,
    /// How far single notes typically are from there, in semitones; as in
    /// the rest of the take when it has too few to tell.
    pub spread: f32,
    /// How much likelier it is the guide's melody than not (natural
    /// logarithm), by itself.
    pub fit: f32,
    /// The singer sings the guide's melody here.
    pub follows: bool,
    /// Sung, but on other notes than the melody's: a second voice, or a tune
    /// of the singer's own. Neither: spoken, or not to be told.
    pub own: bool,
}

/// A guide as this singer sings it.
#[derive(Clone, Debug, Default)]
pub struct Followed {
    /// The guide's melody, each line where it was sung; nothing where the
    /// singer sings something else.
    pub melody: PitchTrack,
    pub lines: Vec<Line>,
    /// The guide where it stands, for notes moved there by hand.
    pub raw: PitchTrack,
    /// The notes of the song, on the timeline both share: for what the
    /// guide says nothing about.
    pub grid: Option<Grid>,
}

/// Semitones apart, an octave either way left out.
pub(crate) fn fold(d: f32) -> f32 {
    d - 12.0 * (d / 12.0).round()
}

/// The lines of a take, as frame ranges.
fn lines(midi: &[f32], hop: f64) -> Vec<(usize, usize)> {
    let pause = (PAUSE_SECS / hop).round() as usize;
    let mut found: Vec<(usize, usize)> = Vec::new();
    for (i, _) in midi.iter().enumerate().filter(|(_, m)| **m > 0.0) {
        match found.last_mut() {
            Some(line) if i - line.1 < pause => line.1 = i + 1,
            _ => found.push((i, i + 1)),
        }
    }
    let longest = (LONGEST_SECS / hop).round() as usize;
    let mut out = Vec::with_capacity(found.len());
    let mut open: Vec<(usize, usize)> = found.into_iter().rev().collect();
    while let Some((a, b)) = open.pop() {
        if b - a <= longest {
            out.push((a, b));
            continue;
        }
        // The longest pause, rather in the middle than at the edge; in the
        // middle where there is none.
        let (mut best, mut cut) = (0.0f32, ((a + b) / 2, (a + b) / 2));
        let mut last = a;
        for i in (a..b).filter(|i| midi[*i] > 0.0) {
            let gap = i - last;
            let place = ((last + i) as f32 / 2.0 - a as f32) / (b - a) as f32;
            let worth = gap as f32 * (1.0 - 0.7 * (2.0 * place - 1.0).abs());
            if gap >= 4 && worth > best {
                (best, cut) = (worth, (last + 1, i));
            }
            last = i;
        }
        open.push((cut.1, b));
        open.push((a, cut.0));
    }
    out
}

/// For one line and one delay: the share of it on the guide at each offset.
fn shares(take: &[f32], guide: impl Fn(usize) -> f32, key_shift: f32) -> [f32; TURNS] {
    let mut at = [0.0f32; TURNS];
    let mut either = 0usize;
    for (i, sung) in take.iter().enumerate() {
        let g = guide(i);
        if *sung <= 0.0 && g <= 0.0 {
            continue;
        }
        either += 1;
        if *sung > 0.0 && g > 0.0 {
            let turn = (fold(sung - g - key_shift) * FINE as f32).round() as i32;
            at[turn.rem_euclid(TURNS as i32) as usize] += 1.0;
        }
    }
    let mut out = [0.0f32; TURNS];
    if either == 0 {
        return out;
    }
    for (o, count) in at.iter().enumerate().filter(|(_, c)| **c > 0.0) {
        for d in 0..2 * NEAR - 1 {
            let away = d as i32 - (NEAR as i32 - 1);
            let near = 1.0 - away.unsigned_abs() as f32 / NEAR as f32;
            out[(o as i32 + away).rem_euclid(TURNS as i32) as usize] += count * near / either as f32;
        }
    }
    out
}

/// The notes of one line (frames `from` to `to`) with what the guide sings
/// there, read by `guide`; notes it is silent at left out.
fn pairs(take: &PitchTrack, from: usize, to: usize, guide: impl Fn(usize) -> f32) -> Vec<Pair> {
    let middle = |mut q: Vec<f32>| {
        q.sort_by(f32::total_cmp);
        q[q.len() / 2]
    };
    crate::note_spans(&take.midi[from..to]).into_iter().filter_map(|(a, b)| {
        let there: Vec<f32> = (a..b).map(|i| guide(from + i)).filter(|g| *g > 0.0).collect();
        (b - a >= 4 && there.len() as f32 >= COVERED * (b - a) as f32).then(|| Pair {
            secs: take.time(from + (a + b) / 2),
            sung: middle(take.midi[from + a..from + b].to_vec()),
            guide: middle(there),
            weight: ((b - a) as f32 * take.hop_secs as f32 / 0.25).clamp(0.2, 1.4),
        })
    }).collect()
}

/// Find `guide` in `take` (both on one timeline; the singer was to be
/// `key_shift` semitones above it), at most `max_lag` seconds early or late
/// and, line by line, at most `max_lean` semitones from its key. `key` is
/// the song's, as sung; without it a second voice cannot be told from
/// another key.
pub fn follow(guide: &PitchTrack, take: &PitchTrack, key_shift: f32, max_lag: f64, max_lean: f32, key: Option<&Key>) -> Followed {
    let mut melody = PitchTrack { hop_secs: take.hop_secs, offset_secs: take.offset_secs, midi: vec![0.0; take.len()], confidence: vec![0.0; take.len()] };
    if take.hop_secs <= 0.0 || guide.is_empty() {
        return Followed { melody, ..Default::default() };
    }
    let parts = lines(&take.midi, take.hop_secs);
    let reach = (max_lag.clamp(0.0, MAX_LAG_SECS) / LAG_STEP_SECS).round() as i32;
    let lags: Vec<f64> = (-reach..=reach).map(|l| l as f64 * LAG_STEP_SECS).collect();
    let lean_of = |o: usize| fold(o as f32 / FINE as f32);
    let tables: Vec<Vec<[f32; TURNS]>> = parts
        .iter()
        .map(|&(a, b)| lags.iter().map(|lag| shares(&take.midi[a..b], |i| guide.at(take.time(a + i) - lag).unwrap_or(0.0), key_shift)).collect())
        .collect();
    let sung: Vec<f32> = parts.iter().map(|&(a, b)| take.midi[a..b].iter().filter(|m| **m > 0.0).count() as f32).collect();
    let plain = |l: usize, o: usize| LAG_COST * lags[l].abs() as f32 + LEAN_COST * lean_of(o).abs();
    let every = || (0..lags.len()).flat_map(|l| (0..TURNS).map(move |o| (l, o)));
    // What the lines have in common; a long one does not outvote the rest.
    let votes: f32 = sung.iter().map(|n| n.sqrt()).sum();
    let common = every()
        .map(|(l, o)| (tables.iter().zip(&sung).map(|(t, n)| n.sqrt() * t[l][o]).sum::<f32>() / votes.max(1.0) - plain(l, o), l, o))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map_or((0, 0), |(_, l, o)| (l, o));
    let mut found = Vec::with_capacity(parts.len());
    let mut heard = Vec::with_capacity(parts.len());
    // A singer out of tune as a whole is so in notes of their own too.
    let off = if lean_of(common.1).abs() < OUT_OF_TUNE { lean_of(common.1) } else { 0.0 };
    for ((&(a, b), table), n) in parts.iter().zip(&tables).zip(&sung) {
        let secs = n * take.hop_secs as f32;
        // A short line says little by itself.
        let apart = APART * (1.0 / secs.max(0.01)).min(1.0);
        let differs = |l: usize, o: usize| {
            let (lag, lean) = ((lags[l] - lags[common.0]).abs() as f32, fold(lean_of(o) - lean_of(common.1)).abs());
            (lag / 0.2).min(1.0) + lean.min(1.0)
        };
        let (_, l, o) = every().map(|(l, o)| (table[l][o] - plain(l, o) - apart * differs(l, o), l, o)).max_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((0.0, 0, 0));
        let steady = meant::steady(&take.midi[a..b], take.hop_secs);
        let read = |(l, o): (usize, usize)| {
            let notes = pairs(take, a, b, |i| guide.at(take.time(i) - lags[l]).map_or(0.0, |g| if g > 0.0 { g + key_shift } else { 0.0 }));
            let nothing = meant::nothing(&notes) - steady;
            let (own, _) = meant::own(&notes, key, off);
            let (melody, spread) = meant::melody(&notes, lean_of(o));
            let fit = melody - nothing.max(own) - ELSEWHERE * differs(l, o);
            (Line { start_secs: take.time(a), end_secs: take.time(b), lag_secs: lags[l], lean: lean_of(o), spread, fit, follows: false, own: own > nothing + SUNG }, notes)
        };
        // As found for this line; if that is not convincing, as the take is
        // sung otherwise: a line full of mistakes seems to fit anywhere.
        let found_here = read((l, o));
        let least = found_here.0.fit + if found_here.0.fit > 0.0 { CERTAIN } else { 0.0 };
        let otherwise = [(common.0, o), (l, common.1), common].map(read).into_iter().filter(|r| r.0.fit > least).max_by(|a, b| a.0.fit.total_cmp(&b.0.fit));
        let best = otherwise.unwrap_or(found_here);
        let (line, notes) = best;
        found.push((a, b, line));
        heard.push(notes);
    }
    let few = |notes: &[Pair]| notes.iter().map(|p| p.weight).sum::<f32>() < ENOUGH;
    let usual = {
        let mut spreads: Vec<f32> = found.iter().zip(&heard).filter(|(_, notes)| !few(notes)).map(|((_, _, l), _)| l.spread).collect();
        spreads.sort_by(f32::total_cmp);
        spreads.get(spreads.len() / 2).copied().unwrap_or(f32::INFINITY)
    };
    for ((_, _, line), _) in found.iter_mut().zip(&heard).filter(|(_, notes)| few(notes)) {
        line.spread = usual;
    }
    let share = |of: &dyn Fn(&Line) -> bool| {
        found.iter().zip(&sung).filter(|((_, _, l), _)| of(l)).map(|(_, n)| n).sum::<f32>() / sung.iter().sum::<f32>().max(1.0)
    };
    let the_song = share(&|l| l.fit > 0.0);
    let rest = (((the_song + 0.08) / (1.08 - the_song)).ln()).clamp(-LIKE_THE_REST, LIKE_THE_REST);
    // Is what is far from the melody a second voice?
    let far = |l: &Line| l.lean.abs() >= OUT_OF_TUNE;
    let away: Vec<usize> = (0..found.len()).filter(|i| far(&found[*i].2) && found[*i].2.fit + rest > 0.0).collect();
    let voice = key.filter(|_| !away.is_empty()).map(|key| {
        let lines: Vec<(&[Pair], f32)> = away.iter().map(|i| (heard[*i].as_slice(), found[*i].2.lean)).collect();
        meant::second_voice(&lines, key, off)
    });
    let in_key = share(&|l| l.fit > 0.0 && !far(l)) > 0.25;
    let ours = voice.as_ref().is_some_and(|v| v.gain > -if in_key { NOR_A_CHANGE } else { NOT_A_VOICE });
    for (i, (_, _, line)) in found.iter_mut().enumerate() {
        let melody = line.fit + rest > 0.0;
        line.follows = melody && line.lean.abs() <= max_lean && !(ours && far(line));
        line.own = !line.follows && (line.own || melody);
        if line.own {
            let second = away.iter().position(|k| *k == i).and_then(|k| voice.as_ref().map(|v| v.offsets[k]));
            line.lean = second.unwrap_or_else(|| meant::own(&heard[i], key, off).1);
        }
    }
    // The guide as sung. Each line reaches half way to the next, so that a
    // breath or a consonant at its edge still has something to go by.
    for (i, (a, b, line)) in found.iter().enumerate() {
        if !line.follows {
            continue;
        }
        let from = if i == 0 { 0 } else { (found[i - 1].1 + a).div_ceil(2) };
        let to = found.get(i + 1).map_or(take.len(), |next| (b + next.0) / 2);
        for k in from..to.max(from) {
            let t = take.time(k) - line.lag_secs;
            if let Some(m) = guide.at(t) {
                melody.midi[k] = m;
                melody.confidence[k] = guide.confidence.get(((t - guide.offset_secs) / guide.hop_secs).round() as usize).copied().unwrap_or(1.0);
            }
        }
    }
    let grid = key.map(|key| Grid::leaning(&key.sections, key.tuning));
    Followed { melody, lines: found.into_iter().map(|f| f.2).collect(), raw: guide.clone(), grid }
}

impl Followed {
    /// How far off the line at `secs` is as a whole; nothing between lines.
    pub fn lean_at(&self, secs: f64) -> f32 {
        lean_at(&self.lines, secs)
    }
}

pub(crate) fn line_at(lines: &[Line], secs: f64) -> Option<&Line> {
    lines.iter().find(|l| l.start_secs - 0.05 <= secs && secs <= l.end_secs + 0.05)
}

pub(crate) fn lean_at(lines: &[Line], secs: f64) -> f32 {
    line_at(lines, secs).filter(|l| l.follows).map_or(0.0, |l| l.lean)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOP: f64 = 0.01;

    /// Notes of (MIDI number, frames), 0 for a pause.
    fn track(notes: &[(f32, usize)]) -> PitchTrack {
        let midi: Vec<f32> = notes.iter().flat_map(|(m, n)| std::iter::repeat_n(*m, *n)).collect();
        PitchTrack { hop_secs: HOP, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }
    }

    const FIRST: [f32; 6] = [60.0, 64.0, 67.0, 65.0, 62.0, 60.0];
    const SECOND: [f32; 6] = [69.0, 67.0, 72.0, 71.0, 67.0, 64.0];

    fn song(first: &[f32], second: &[f32], by: f32, late: usize) -> PitchTrack {
        let mut notes = vec![(0.0, 80 + late)];
        notes.extend(first.iter().map(|m| (m + by, 30)));
        notes.push((0.0, 80));
        notes.extend(second.iter().map(|m| (m + by, 30)));
        notes.push((0.0, 80));
        track(&notes)
    }

    #[test]
    fn a_line_is_found_late_and_in_another_key() {
        let guide = song(&FIRST, &SECOND, 0.0, 0);
        for (by, late) in [(-0.4, 0), (1.2, 35), (3.0, 10), (-4.0, 50), (-12.4, 20)] {
            let take = song(&FIRST, &SECOND, by, late);
            let found = follow(&guide, &take, 0.0, MAX_LAG_SECS, MAX_LEAN, None);
            assert_eq!(found.lines.len(), 2);
            for line in &found.lines {
                assert!(line.follows && (line.lag_secs - late as f64 * HOP).abs() < 0.021 && (line.lean - fold(by)).abs() < 0.11, "{by} {late}: {line:?}");
            }
            // Read where it is sung.
            assert_eq!(found.melody.at(0.8 + late as f64 * HOP + 0.45), Some(64.0));
        }
    }

    #[test]
    fn a_line_with_other_notes_is_not_followed_and_does_not_disturb_the_rest() {
        let guide = song(&FIRST, &SECOND, 0.0, 0);
        // The first line again in place of the second.
        let take = song(&FIRST, &FIRST, -0.3, 0);
        let found = follow(&guide, &take, 0.0, MAX_LAG_SECS, MAX_LEAN, None);
        assert!(found.lines[0].follows && !found.lines[1].follows, "{:?}", found.lines);
        let second = found.lines[1].start_secs;
        assert_eq!(found.melody.at(second + 0.5), None);
        assert_eq!(found.lean_at(second + 0.5), 0.0);
        // Further off than allowed: left as it is, all of it.
        let far = follow(&guide, &song(&FIRST, &SECOND, 5.5, 0), 0.0, MAX_LAG_SECS, MAX_LEAN, None);
        assert!(far.lines.iter().all(|l| !l.follows), "{:?}", far.lines);
    }

    #[test]
    fn wrong_notes_in_a_line_leave_it_followed() {
        let guide = song(&FIRST, &SECOND, 0.0, 0);
        let mut off = FIRST;
        for (i, m) in off.iter_mut().enumerate() {
            *m += [0.0, 1.0, -0.6, 0.2, -2.0, 0.5][i];
        }
        let found = follow(&guide, &song(&off, &SECOND, 0.0, 0), 0.0, MAX_LAG_SECS, MAX_LEAN, None);
        assert!(found.lines.iter().all(|l| l.follows && l.lag_secs.abs() < 0.021), "{:?}", found.lines);
    }

    const THIRD: [f32; 6] = [64.0, 62.0, 60.0, 65.0, 69.0, 67.0];

    /// Three lines, each note `by` steps up the scale of C major and then
    /// `semitones` more, sung as inexactly as `off` says.
    fn three_lines(by: i32, semitones: f32, off: impl Fn(usize) -> f32) -> PitchTrack {
        const SCALE: [f32; 7] = [0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0];
        let up = |m: f32| {
            let at = SCALE.iter().position(|s| *s == (m - 60.0).rem_euclid(12.0)).unwrap() as i32 + 7 * ((m - 60.0) / 12.0).floor() as i32 + by;
            60.0 + SCALE[at.rem_euclid(7) as usize] + 12.0 * at.div_euclid(7) as f32
        };
        let mut notes = vec![(0.0, 80)];
        for (l, line) in [FIRST, SECOND, THIRD].iter().enumerate() {
            notes.extend(line.iter().enumerate().map(|(i, m)| (up(*m) + semitones + off(l * 6 + i), 30)));
            notes.push((0.0, 80));
        }
        track(&notes)
    }

    fn c_major() -> Key {
        let c = crate::Scale { root: 0, kind: crate::ScaleKind::Major };
        Key { scale: c, tuning: 0.0, sections: vec![(0.0, c)], own: None, heard: true }
    }

    /// Up to a quarter of a semitone either way.
    fn uneven(i: usize) -> f32 {
        [0.12, -0.21, 0.05, 0.25, -0.14, -0.02, 0.18][i % 7]
    }

    #[test]
    fn a_second_voice_is_left_and_another_key_is_moved() {
        let guide = three_lines(0, 0.0, |_| 0.0);
        let key = c_major();
        // Thirds, sixths and a fifth, either way; also a little flat.
        for by in [2, -2, 5, -5, 4] {
            for flat in [0.0, -0.3] {
                let found = follow(&guide, &three_lines(by, flat, uneven), 0.0, MAX_LAG_SECS, MAX_LEAN, Some(&key));
                assert!(found.lines.iter().all(|l| l.own && !l.follows && (l.lean - flat).abs() < 0.2), "{by} steps, {flat}: {:?}", found.lines);
            }
        }
        // The same intervals, but the same for every note: another key.
        for semitones in [4.0, 3.0, 2.0, -3.0, -4.0] {
            let found = follow(&guide, &three_lines(0, semitones, uneven), 0.0, MAX_LAG_SECS, MAX_LEAN, Some(&key));
            assert!(found.lines.iter().all(|l| l.follows && !l.own && (l.lean - semitones).abs() < 0.3), "{semitones} semitones: {:?}", found.lines);
        }
    }

    #[test]
    fn a_singer_all_over_the_place_is_still_followed() {
        // Every note up to a semitone and a half off, no two lines alike.
        let off = [0.9, -1.1, 0.3, 1.4, -0.6, -0.9, 1.2, -0.2, -1.4, 0.7, 1.0, -0.8, 0.1, 1.3, -1.2, -0.4, 0.8, -1.0];
        let guide = three_lines(0, 0.0, |_| 0.0);
        let found = follow(&guide, &three_lines(0, 0.0, |i| off[i]), 0.0, MAX_LAG_SECS, MAX_LEAN, Some(&c_major()));
        assert!(found.lines.iter().all(|l| l.follows && l.lag_secs.abs() < 0.1), "{:?}", found.lines);
    }
}
