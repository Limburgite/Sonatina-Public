//! When each note is heard: notes moved earlier or later and made longer
//! or shorter, by hand or to sing in time with the original singer
//! ([`crate::align`]).
//!
//! A change of timing is a map between where the sound is heard and where
//! it was sung ([`TimeMap`]), straight lines between anchors at the notes'
//! edges. Between anchors the voice is read faster or slower by the same
//! pitch-synchronous resynthesis that corrects its pitch: whole glottal
//! cycles are repeated or left out, so pitch and formants stay as they
//! were. Some sound is only ever moved, never stretched: the consonant or
//! breath sounding just before a note goes with that note, and so does the
//! sound dying away after it; so do the first moments of every note (its
//! attack) and the way from one note into the next where they are sung
//! without a break. What changes length is the held vowel in the middle of
//! a note and the quiet between notes.
//!
//! Who owns an edge: a note's start is its own (`start_shift_ms` of its
//! [`crate::NoteEdit`]); its end is its own (`end_shift_ms`) when a pause
//! follows it, and otherwise follows the start of the note sung straight
//! after it (see [`LEGATO_GAP_SECS`]). Two notes sung without a break
//! therefore never come apart or overlap: moving one stretches or squeezes
//! its neighbour.

use crate::Note;

/// Furthest an edge may be moved, either way.
pub const MAX_SHIFT_SECS: f64 = 1.0;
/// Shortest and longest a note may become, as a share of its sung length.
pub const MIN_STRETCH: f64 = 0.3;
pub const MAX_STRETCH: f64 = 4.0;
/// A pause between two notes never closes completely: at least this much
/// of it stays (all of it when it was shorter).
pub const MIN_GAP_SECS: f64 = 0.01;
/// Notes this close are sung without a break, as far as their timing goes:
/// what is between them (a consonant, a moment the pitch was not clear)
/// belongs to the second and moves with it, and the first stretches or
/// shrinks to meet it.
pub const LEGATO_GAP_SECS: f64 = 0.06;
/// The start of every note that is only moved, never stretched.
const ATTACK_SECS: f64 = 0.06;
/// Before a note runs straight into the next: the way between them, only
/// moved.
const TRANSITION_SECS: f64 = 0.03;
/// The most sound before a note (its consonant, a breath) and after it (its
/// decay, a final consonant) that goes with it unstretched.
const CARRIED_SECS: f64 = 0.15;
/// Where nothing between two notes is quiet, this much around the quietest
/// moment is what stretches.
const QUIET_SECS: f64 = 0.01;
const EPS: f64 = 1e-9;

/// Where the sound is heard against where it was sung: increasing straight
/// lines through anchors (heard, sung). Outside the anchors nothing moves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimeMap {
    /// Strictly increasing in both; empty when nothing moves.
    points: Vec<(f64, f64)>,
}

fn rigid(a: (f64, f64), b: (f64, f64)) -> bool {
    ((b.0 - a.0) - (b.1 - a.1)).abs() < EPS
}

impl TimeMap {
    /// Nothing moves.
    pub fn identity() -> Self {
        Self::default()
    }

    pub fn is_identity(&self) -> bool {
        self.points.is_empty()
    }

    /// From anchors in order; any that would not keep both sides strictly
    /// increasing is left out.
    fn from_points(points: impl IntoIterator<Item = (f64, f64)>) -> Self {
        let mut kept: Vec<(f64, f64)> = Vec::new();
        for p in points {
            if kept.last().is_none_or(|last| p.0 > last.0 + EPS && p.1 > last.1 + EPS) {
                kept.push(p);
            }
        }
        if kept.len() < 2 || kept.iter().all(|(h, s)| (h - s).abs() < EPS) {
            return Self::identity();
        }
        TimeMap { points: kept }
    }

    /// The anchors around `x`, looking it up on the heard side (`heard`) or
    /// the sung side; `None` outside them.
    fn around(&self, x: f64, heard: bool) -> Option<((f64, f64), (f64, f64))> {
        let key = |p: &(f64, f64)| if heard { p.0 } else { p.1 };
        let (first, last) = (self.points.first()?, self.points.last()?);
        if x < key(first) || x >= key(last) {
            return None;
        }
        let i = self.points.partition_point(|p| key(p) <= x).clamp(1, self.points.len() - 1);
        Some((self.points[i - 1], self.points[i]))
    }

    /// The offset (heard minus sung) outside the anchors, on the side of `x`.
    fn outside(&self, x: f64, heard: bool) -> f64 {
        let key = |p: &(f64, f64)| if heard { p.0 } else { p.1 };
        match (self.points.first(), self.points.last()) {
            (Some(first), _) if x <= key(first) => first.0 - first.1,
            (_, Some(last)) => last.0 - last.1,
            _ => 0.0,
        }
    }

    /// Where the sound heard at `heard` was sung.
    pub fn sung_at(&self, heard: f64) -> f64 {
        match self.around(heard, true) {
            None => heard - self.outside(heard, true),
            Some((a, b)) if rigid(a, b) => a.1 + (heard - a.0),
            Some((a, b)) => a.1 + (heard - a.0) * (b.1 - a.1) / (b.0 - a.0),
        }
    }

    /// Where the sound sung at `sung` is heard.
    pub fn heard_at(&self, sung: f64) -> f64 {
        match self.around(sung, false) {
            None => sung + self.outside(sung, false),
            Some((a, b)) if rigid(a, b) => a.0 + (sung - a.1),
            Some((a, b)) => a.0 + (sung - a.1) * (b.0 - a.0) / (b.1 - a.1),
        }
    }

    /// Sung seconds per heard second at `heard`: exactly 1 where the sound
    /// is only moved, below 1 where it is stretched.
    pub fn speed_at(&self, heard: f64) -> f64 {
        match self.around(heard, true) {
            Some((a, b)) if !rigid(a, b) => (b.1 - a.1) / (b.0 - a.0),
            _ => 1.0,
        }
    }

    /// How far everything sung from `from` to `to` is moved, when it is
    /// moved as a whole (nothing stretched there); `None` otherwise.
    pub fn rigid_offset(&self, from: f64, to: f64) -> Option<f64> {
        let offset = self.heard_at(from) - from;
        let mut at = from;
        while at < to {
            match self.around(at, false) {
                Some((a, b)) if !rigid(a, b) || ((a.0 - a.1) - offset).abs() > EPS => return None,
                Some((_, b)) => at = b.1,
                None if (self.outside(at, false) - offset).abs() > EPS => return None,
                None => match self.points.iter().find(|p| p.1 > at + EPS) {
                    Some(p) => at = p.1,
                    None => break,
                },
            }
        }
        Some(offset)
    }

    /// The map of what was sung from `from` to `to` alone, going on evenly
    /// outside it. Anchors on a straight stretch say nothing and are left
    /// out: two of these are equal when they do the same.
    pub(crate) fn between(&self, from: f64, to: f64) -> TimeMap {
        let ends = |sung: f64| (self.heard_at(sung), sung);
        let all: Vec<(f64, f64)> = std::iter::once(ends(from)).chain(self.points.iter().copied().filter(|p| p.1 > from + EPS && p.1 < to - EPS)).chain([ends(to)]).collect();
        let mut kept: Vec<(f64, f64)> = Vec::with_capacity(all.len());
        for (i, p) in all.iter().enumerate() {
            let straight = kept.last().zip(all.get(i + 1)).is_some_and(|(before, next)| rigid(*before, *p) && rigid(*p, *next));
            if !straight {
                kept.push(*p);
            }
        }
        TimeMap::from_points(kept)
    }

    /// The same map with every time multiplied by `scale` (seconds into
    /// samples) and each anchor on whole units, moved by whole units: what
    /// is only moved stays exactly a copy.
    pub fn in_units(&self, scale: f64) -> TimeMap {
        TimeMap::from_points(self.points.iter().map(|(heard, sung)| {
            let at = (sung * scale).round();
            (at + ((heard - sung) * scale).round(), at)
        }))
    }
}

/// Whether `b` follows `a` without a break (one note runs into the next).
pub fn connected(a: &Note, b: &Note) -> bool {
    runs_on((a.start_secs, a.end_secs), (b.start_secs, b.end_secs))
}

/// [`connected`], for notes sung from `a.0` to `a.1` and from `b.0` to `b.1`.
pub fn runs_on(a: (f64, f64), b: (f64, f64)) -> bool {
    let gap = b.0 - a.1;
    gap > -1e-6 && gap <= LEGATO_GAP_SECS + 1e-6
}

/// Where each note is heard, from where it was sung (`sung`, in order),
/// whether it runs straight into the next (`joined`) and how far its own
/// edges are moved (`shifts`: start and end, seconds). A note's end that
/// the next note's start owns follows that start.
pub fn heard_spans(sung: &[(f64, f64)], joined: &[bool], shifts: &[(f64, f64)]) -> Vec<(f64, f64)> {
    (0..sung.len())
        .map(|i| {
            let start = sung[i].0 + shifts.get(i).map_or(0.0, |s| s.0);
            let end = match (joined.get(i), sung.get(i + 1)) {
                (Some(true), Some(_)) => sung[i].1 + shifts.get(i + 1).map_or(0.0, |s| s.0),
                _ => sung[i].1 + shifts.get(i).map_or(0.0, |s| s.1),
            };
            (start, end)
        })
        .collect()
}

/// Make `heard` possible: in order, every note at least [`MIN_STRETCH`] of
/// its sung length, every pause at least [`MIN_GAP_SECS`] (or as sung, when
/// shorter), and all within `bounds` (the take's first and last moment,
/// which never move). What is already possible is left alone.
pub fn sanitize(sung: &[(f64, f64)], joined: &[bool], heard: &mut [(f64, f64)], bounds: (f64, f64)) {
    // The edges in order: (sung time, heard time, least distance after the
    // edge before), each note's start and end, a shared one once.
    let mut edges: Vec<(f64, f64, f64)> = vec![(bounds.0, bounds.0, 0.0)];
    for i in 0..sung.len() {
        let after_pause = i == 0 || !joined.get(i - 1).copied().unwrap_or(false);
        if after_pause {
            let before = edges.last().map_or(bounds.0, |e| e.0);
            edges.push((sung[i].0, heard[i].0, (sung[i].0 - before).clamp(0.0, MIN_GAP_SECS)));
        }
        // After a note sung straight into this one, the edge before is
        // that note's end, and what is between them stays as it was.
        let between = if after_pause { 0.0 } else { (sung[i].0 - sung[i - 1].1).max(0.0) };
        edges.push((sung[i].1, heard[i].1, between + (sung[i].1 - sung[i].0).max(0.0) * MIN_STRETCH));
    }
    let end = edges.last().map_or(bounds.0, |e| e.0);
    edges.push((bounds.1, bounds.1, (bounds.1 - end).clamp(0.0, MIN_GAP_SECS)));
    for k in 1..edges.len() - 1 {
        edges[k].1 = edges[k].1.max(edges[k - 1].1 + edges[k].2);
    }
    for k in (1..edges.len() - 1).rev() {
        edges[k].1 = edges[k].1.min(edges[k + 1].1 - edges[k + 1].2);
    }
    let mut k = 1;
    for i in 0..sung.len() {
        let after_pause = i == 0 || !joined.get(i - 1).copied().unwrap_or(false);
        if after_pause {
            heard[i].0 = edges[k].1;
            k += 1;
        } else {
            heard[i].0 = heard[i - 1].1 + (sung[i].0 - sung[i - 1].1).max(0.0);
        }
        heard[i].1 = edges[k].1;
        k += 1;
    }
}

/// [`heard_spans`] of notes found by the correction (with [`connected`]
/// telling which run into the next) made possible within `bounds`: where
/// the correction will put each.
pub fn heard(notes: &[Note], shifts: impl Fn(usize) -> (f64, f64), bounds: (f64, f64)) -> Vec<(f64, f64)> {
    let sung: Vec<(f64, f64)> = notes.iter().map(|n| (n.start_secs, n.end_secs)).collect();
    let joined: Vec<bool> = (0..notes.len()).map(|i| notes.get(i + 1).is_some_and(|b| connected(&notes[i], b))).collect();
    let shifts: Vec<(f64, f64)> = (0..notes.len()).map(shifts).collect();
    let mut spans = heard_spans(&sung, &joined, &shifts);
    sanitize(&sung, &joined, &mut spans, bounds);
    spans
}

/// Which part of a note (or a run of notes) moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// All of it: start and end together.
    Whole,
    Start,
    End,
}

/// How far (seconds, earliest and latest; the earliest is never after 0
/// and the latest never before) the notes `first..=last`, heard at
/// `heard`, may move together, or the start of `first` or the end of
/// `last` alone: every note keeps between [`MIN_STRETCH`] and
/// [`MAX_STRETCH`] of its sung length, a pause between notes never closes
/// (see [`MIN_GAP_SECS`]), no edge moves more than [`MAX_SHIFT_SECS`] from
/// where it was sung and everything stays within `bounds`.
pub fn reach(notes: &[Note], heard: &[(f64, f64)], first: usize, last: usize, edge: Edge, bounds: (f64, f64)) -> (f64, f64) {
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    let mut within = |from: f64, to: f64| {
        lo = lo.max(from);
        hi = hi.min(to);
    };
    let length = |i: usize| (notes[i].end_secs - notes[i].start_secs).max(0.0);
    let moves_start = edge != Edge::End;
    let moves_end = edge != Edge::Start;
    if moves_start {
        let start = heard[first].0;
        within(notes[first].start_secs - MAX_SHIFT_SECS - start, notes[first].start_secs + MAX_SHIFT_SECS - start);
        match first.checked_sub(1) {
            Some(p) if connected(&notes[p], &notes[first]) => {
                let between = (notes[first].start_secs - notes[p].end_secs).max(0.0);
                within(heard[p].0 + MIN_STRETCH * length(p) + between - start, heard[p].0 + MAX_STRETCH * length(p) + between - start)
            }
            Some(p) => within(heard[p].1 + (notes[first].start_secs - notes[p].end_secs).clamp(0.0, MIN_GAP_SECS) - start, f64::INFINITY),
            None => within(bounds.0 + (notes[first].start_secs - bounds.0).clamp(0.0, MIN_GAP_SECS) - start, f64::INFINITY),
        }
    }
    if moves_end {
        let end = heard[last].1;
        within(notes[last].end_secs - MAX_SHIFT_SECS - end, notes[last].end_secs + MAX_SHIFT_SECS - end);
        match notes.get(last + 1) {
            Some(q) if connected(&notes[last], q) => {
                let between = (q.start_secs - notes[last].end_secs).max(0.0);
                within(heard[last + 1].1 - MAX_STRETCH * length(last + 1) - between - end, heard[last + 1].1 - MIN_STRETCH * length(last + 1) - between - end)
            }
            Some(q) => within(f64::NEG_INFINITY, heard[last + 1].0 - (q.start_secs - notes[last].end_secs).clamp(0.0, MIN_GAP_SECS) - end),
            None => within(f64::NEG_INFINITY, bounds.1 - (bounds.1 - notes[last].end_secs).clamp(0.0, MIN_GAP_SECS) - end),
        }
    }
    match edge {
        Edge::Whole => {
            // Moved together, the edges inside the run keep their shifts
            // plus the move: each stays within its own limit.
            for i in first..=last {
                within(notes[i].start_secs - MAX_SHIFT_SECS - heard[i].0, notes[i].start_secs + MAX_SHIFT_SECS - heard[i].0);
                within(notes[i].end_secs - MAX_SHIFT_SECS - heard[i].1, notes[i].end_secs + MAX_SHIFT_SECS - heard[i].1);
            }
        }
        Edge::Start => {
            let (now, sung) = (heard[first].1 - heard[first].0, length(first));
            within(now - MAX_STRETCH * sung, now - MIN_STRETCH * sung);
        }
        Edge::End => {
            let (now, sung) = (heard[last].1 - heard[last].0, length(last));
            within(MIN_STRETCH * sung - now, MAX_STRETCH * sung - now);
        }
    }
    (lo.min(0.0), hi.max(0.0))
}

/// The map that puts notes sung at `sung` (seconds from the take's first
/// sample, in order, `joined` as in [`heard_spans`]) where `heard` says
/// (already made possible by [`sanitize`]). `level(t)` is how loud the
/// take is at `t` (linear); sound at `floor` and above that touches a note
/// is carried with it, looked at every `step` seconds. `bounds` are the
/// take's first and last moment.
pub(crate) fn map(sung: &[(f64, f64)], joined: &[bool], heard: &[(f64, f64)], level: &dyn Fn(f64) -> f32, floor: f32, step: f64, bounds: (f64, f64)) -> TimeMap {
    if sung.is_empty() || sung.iter().zip(heard).all(|(s, h)| (s.0 - h.0).abs() < EPS && (s.1 - h.1).abs() < EPS) {
        return TimeMap::identity();
    }
    let step = step.max(1e-3);
    let mut points = vec![(bounds.0, bounds.0)];
    let last = sung.len() - 1;
    for i in 0..=last {
        let (s, hs) = (sung[i].0, heard[i].0);
        let after_pause = i == 0 || !joined[i - 1];
        if after_pause {
            let (before, carried) = if i == 0 { ((bounds.0, bounds.0), false) } else { ((sung[i - 1].1, heard[i - 1].1), true) };
            pause(&mut points, before, (s, hs), (carried, true), level, floor, step);
        }
        points.extend(note_points(sung[i], heard[i], joined[i] && i < last));
    }
    pause(&mut points, (sung[last].1, heard[last].1), (bounds.1, bounds.1), (true, false), level, floor, step);
    points.push((bounds.1, bounds.1));
    TimeMap::from_points(points)
}

/// The anchors of a note sung from `sung.0` to `sung.1` and heard from
/// `heard.0` to `heard.1` (`runs_on`: sung straight into the next note):
/// its attack is only moved, the rest is read evenly faster or slower up
/// to its end or, when it runs on, up to the way into the next note, which
/// is only moved again.
fn note_points(sung: (f64, f64), heard: (f64, f64), runs_on: bool) -> [(f64, f64); 3] {
    let ((s, e), (hs, he)) = (sung, heard);
    let length = (e - s).min(he - hs).max(0.0);
    let attack = ATTACK_SECS.min(0.25 * length);
    let end = if runs_on {
        let way = TRANSITION_SECS.min(0.25 * length);
        (he - way, e - way)
    } else {
        (he, e)
    };
    [(hs, s), (hs + attack, s + attack), end]
}

/// How the correction reads one note (see [`map`]) sung from `sung.0` to
/// `sung.1` and heard from `heard.0` to `heard.1`: where a moment heard in
/// it was sung, and back. `runs_on`: sung straight into the next note. The
/// note editor uses it so that a note is cut where the cut is shown.
pub fn note_map(sung: (f64, f64), heard: (f64, f64), runs_on: bool) -> TimeMap {
    let mut points = note_points(sung, heard, runs_on).to_vec();
    if runs_on {
        // The way into the next note is moved as the note's end is.
        points.push((heard.1, sung.1));
    }
    TimeMap::from_points(points)
}

/// The anchors inside a pause from a note's end (`before`: sung, heard) to
/// the next note's start (`after`). `carried`: whether sound after the one
/// and before the other goes with them.
fn pause(points: &mut Vec<(f64, f64)>, before: (f64, f64), after: (f64, f64), carried: (bool, bool), level: &dyn Fn(f64) -> f32, floor: f32, step: f64) {
    let (sung, heard) = (after.0 - before.0, after.1 - before.1);
    if sung <= EPS || ((before.1 - before.0) - (after.1 - after.0)).abs() < EPS {
        // Nothing there, or moved as a whole with both notes.
        return;
    }
    // How long there is sound next to the note, going `way` from `from`.
    let sounding = |from: f64, way: f64| -> f64 {
        let mut secs = 0.0;
        while secs < CARRIED_SECS.min(sung) && level(from + way * (secs + step / 2.0)) >= floor {
            secs += step;
        }
        secs.min(CARRIED_SECS).min(sung)
    };
    let mut tail = if carried.0 { sounding(before.0, 1.0) } else { 0.0 };
    let mut lead = if carried.1 { sounding(after.0, -1.0) } else { 0.0 };
    let quiet = QUIET_SECS.min(sung / 2.0);
    if tail + lead > sung - quiet {
        // Sound all the way through: what stretches is the quietest moment.
        let mut at = before.0 + quiet / 2.0;
        let (mut quietest, mut least) = (before.0 + sung / 2.0, f32::INFINITY);
        while at <= after.0 - quiet / 2.0 {
            let l = level(at);
            if l < least {
                (quietest, least) = (at, l);
            }
            at += step;
        }
        tail = tail.min(quietest - quiet / 2.0 - before.0).max(0.0);
        lead = lead.min(after.0 - quietest - quiet / 2.0).max(0.0);
    }
    // In what is heard there has to be room for both, and a little between.
    let room = (heard - 1e-3).max(0.0);
    if tail + lead > room {
        let k = if tail + lead > 0.0 { room / (tail + lead) } else { 0.0 };
        (tail, lead) = (tail * k, lead * k);
    }
    if tail > 0.0 {
        points.push((before.1 + tail, before.0 + tail));
    }
    if lead > 0.0 {
        points.push((after.1 - lead, after.0 - lead));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(start: f64, end: f64) -> Note {
        Note { start_secs: start, end_secs: end, sung: 60.0, placed: 60.0, edited: false, glide_ms: None, drift: 0.0, heard_start_secs: start, heard_end_secs: end }
    }

    #[test]
    fn the_map_moves_stretches_and_goes_both_ways() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let map = TimeMap::from_points([(0.0, 0.0), (1.2, 1.0), (2.2, 2.0), (4.0, 4.0)]);
        // Moved as a whole between 1 and 2 s sung.
        assert!(close(map.heard_at(1.5), 1.7) && close(map.sung_at(1.7), 1.5));
        assert_eq!(map.speed_at(1.7), 1.0);
        assert!(close(map.rigid_offset(1.1, 1.9).unwrap(), 0.2));
        // Stretched before it, squeezed after it.
        assert!((map.speed_at(0.6) - 1.0 / 1.2).abs() < 1e-12);
        assert!((map.sung_at(0.6) - 0.5).abs() < 1e-12 && (map.heard_at(3.0) - 3.1).abs() < 1e-12);
        assert_eq!(map.rigid_offset(0.5, 1.5), None);
        // Outside the anchors nothing moves; no anchors at all, the same.
        assert_eq!((map.heard_at(5.0), map.sung_at(-1.0)), (5.0, -1.0));
        assert!(TimeMap::from_points([(0.0, 0.0), (2.0, 2.0)]).is_identity());
        assert_eq!(TimeMap::identity().rigid_offset(0.0, 9.0), Some(0.0));
        // In samples: whole-sample anchors, the moved part still only moved.
        let samples = map.in_units(1000.0);
        assert_eq!(samples.rigid_offset(1100.0, 1900.0), Some(200.0));
        assert_eq!(samples.sung_at(1700.0), 1500.0);
    }

    #[test]
    fn a_note_owns_its_start_and_its_end_only_before_a_pause() {
        let sung = [(0.5, 1.0), (1.0, 1.4), (1.8, 2.2)];
        let joined = [true, false, false];
        // The second note moved 0.1 s later: the first stretches into it.
        let spans = heard_spans(&sung, &joined, &[(0.0, 0.0), (0.1, 0.1), (0.0, 0.0)]);
        assert_eq!(spans, vec![(0.5, 1.1), (1.1, 1.5), (1.8, 2.2)]);
        // An end shift on the first is not its own to make.
        assert_eq!(heard_spans(&sung, &joined, &[(0.0, 0.3), (0.0, 0.0), (0.0, 0.0)])[0], (0.5, 1.0));
        // A consonant between two notes sung on (a short gap) moves with the
        // second; the first meets it.
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(runs_on((0.5, 1.0), (1.04, 1.4)) && !runs_on((0.5, 1.0), (1.1, 1.4)));
        let sung = [(0.5, 1.0), (1.04, 1.4)];
        let mut spans = heard_spans(&sung, &[true, false], &[(0.0, 0.0), (0.1, 0.0)]);
        assert!(close(spans[0].1, 1.1) && close(spans[1].0, 1.14) && close(spans[1].1, 1.4), "{spans:?}");
        // Squeezed too far, the first keeps its least length and the gap.
        let mut squeezed = heard_spans(&sung, &[true, false], &[(0.0, 0.0), (-0.45, 0.0)]);
        sanitize(&sung, &[true, false], &mut squeezed, (0.0, 2.0));
        assert!(close(squeezed[0].1, 0.65) && close(squeezed[1].0, 0.69), "{squeezed:?}");
        sanitize(&sung, &[true, false], &mut spans, (0.0, 2.0));
        assert!(close(spans[1].0, 1.14), "{spans:?}");
    }

    #[test]
    fn impossible_timing_is_made_possible_and_possible_timing_left_alone() {
        let sung = [(0.5, 1.0), (1.0, 1.4), (1.8, 2.2)];
        let joined = [true, false, false];
        let fine = heard_spans(&sung, &joined, &[(0.05, 0.0), (0.1, 0.1), (-0.2, 0.0)]);
        let mut same = fine.clone();
        sanitize(&sung, &joined, &mut same, (0.0, 3.0));
        assert_eq!(same, fine);
        // The third note dragged right over the second: the pause keeps its
        // least, and the second keeps 30 % of its length.
        let mut spans = heard_spans(&sung, &joined, &[(0.0, 0.0), (0.0, 0.0), (-0.9, -0.9)]);
        sanitize(&sung, &joined, &mut spans, (0.0, 3.0));
        for w in spans.windows(2) {
            assert!(w[1].0 >= w[0].1 - 1e-9, "{spans:?}");
        }
        assert!(spans.iter().zip(&sung).all(|(h, s)| h.1 - h.0 >= MIN_STRETCH * (s.1 - s.0) - 1e-9), "{spans:?}");
        assert!(spans[2].0 - spans[1].1 >= MIN_GAP_SECS - 1e-9, "{spans:?}");
        // Past the end of the take: back inside it.
        let mut late = heard_spans(&sung, &joined, &[(0.0, 0.0), (0.0, 0.0), (0.9, 0.9)]);
        sanitize(&sung, &joined, &mut late, (0.0, 2.5));
        assert!(late[2].1 <= 2.5 - MIN_GAP_SECS + 1e-9 && late[2].1 - late[2].0 >= 0.4 * MIN_STRETCH, "{late:?}");
    }

    #[test]
    fn the_sound_before_and_after_a_moved_note_goes_with_it() {
        // A note from 1.0 to 1.5 s with a consonant sounding 60 ms before
        // it and its decay 40 ms after; quiet elsewhere.
        let level = |t: f64| if (0.94..1.54).contains(&t) { 0.3 } else { 0.0 };
        let sung = [(1.0, 1.5)];
        let heard = [(1.2, 1.7)];
        let map = map(&sung, &[false], &heard, &level, 0.01, 0.01, (0.0, 3.0));
        let offset = map.rigid_offset(0.94, 1.54).expect("the consonant, the note and its decay only move");
        assert!((offset - 0.2).abs() < 1e-9, "{map:?}");
        // The quiet before and after stretches and squeezes to make room.
        assert!(map.speed_at(0.5) < 1.0 && map.speed_at(2.5) > 1.0, "{map:?}");
        assert_eq!((map.heard_at(0.0), map.heard_at(3.0)), (0.0, 3.0));
        // Nothing moved: nothing to map.
        assert!(super::map(&sung, &[false], &sung, &level, 0.01, 0.01, (0.0, 3.0)).is_identity());
    }

    #[test]
    fn a_longer_note_keeps_its_attack_and_stretches_its_vowel() {
        let level = |_: f64| 0.0;
        let map = map(&[(1.0, 1.5)], &[false], &[(1.0, 1.8)], &level, 0.01, 0.01, (0.0, 3.0));
        assert_eq!(map.rigid_offset(1.0, 1.06), Some(0.0));
        let speed = map.speed_at(1.4);
        assert!((speed - 0.44 / 0.74).abs() < 1e-9, "vowel read at {speed}");
        // After it the quiet is squeezed back to the take's end.
        assert!((map.heard_at(1.5) - 1.8).abs() < 1e-12 && (map.sung_at(2.4) - 2.25).abs() < 1e-12);
    }

    #[test]
    fn one_note_is_read_as_the_whole_take_reads_it() {
        // The first note stretched and moved, sung straight into the
        // second, which is squeezed; a pause, and a third left alone.
        let level = |_: f64| 0.0;
        let sung = [(1.0, 1.5), (1.5, 2.0), (2.4, 2.8)];
        let joined = [true, false, false];
        let heard = [(1.1, 1.9), (1.9, 2.3), (2.4, 2.8)];
        let whole = map(&sung, &joined, &heard, &level, 0.01, 0.01, (0.0, 4.0));
        for (i, runs_on) in [(0, true), (1, false), (2, false)] {
            let one = note_map(sung[i], heard[i], runs_on);
            let mut t = heard[i].0;
            while t < heard[i].1 {
                let at = one.sung_at(t);
                assert!((at - whole.sung_at(t)).abs() < 1e-9 && (one.heard_at(at) - t).abs() < 1e-9, "note {i} at {t}: {at} {}", whole.sung_at(t));
                t += 0.005;
            }
        }
        // The attack only moves; the vowel after it is read slower.
        let first = note_map(sung[0], heard[0], true);
        assert!((first.sung_at(1.13) - 1.03).abs() < 1e-9 && first.speed_at(1.5) < 1.0);
        // A note left alone is read as sung.
        assert!(note_map(sung[2], heard[2], false).is_identity());
    }

    #[test]
    fn the_reach_of_a_drag_stops_at_the_neighbours() {
        // Two notes sung without a break, then a pause, then a third.
        let notes = [note(1.0, 1.5), note(1.5, 2.0), note(2.4, 2.8)];
        let heard: Vec<(f64, f64)> = notes.iter().map(|n| (n.start_secs, n.end_secs)).collect();
        let bounds = (0.0, 4.0);
        // The middle note as a whole: the first may not shrink below 30 %,
        // and the pause after it keeps 10 ms.
        let (lo, hi) = reach(&notes, &heard, 1, 1, Edge::Whole, bounds);
        assert!((lo - (-0.35)).abs() < 1e-9 && (hi - 0.39).abs() < 1e-9, "{lo} {hi}");
        // Its end alone: as far as the pause, or down to 30 % of itself.
        let (lo, hi) = reach(&notes, &heard, 1, 1, Edge::End, bounds);
        assert!((lo - (-0.35)).abs() < 1e-9 && (hi - 0.39).abs() < 1e-9, "{lo} {hi}");
        // The last note: up to the take's end, never more than a second.
        let (lo, hi) = reach(&notes, &heard, 2, 2, Edge::Whole, bounds);
        assert!((lo - (-0.39)).abs() < 1e-9 && (hi - 1.0).abs() < 1e-9, "{lo} {hi}");
        // The first and second together: limited by the third.
        let (_, hi) = reach(&notes, &heard, 0, 1, Edge::Whole, bounds);
        assert!((hi - 0.39).abs() < 1e-9);
    }
}
