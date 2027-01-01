//! Where one note ends and the next begins, changed by hand: a note split
//! in two, notes joined into one. Only the changed boundaries are kept (as
//! [`NoteEdit`]s with `split` or `joined`); the notes found from the pitch
//! stay the reference, so an edit keeps meaning the same place in the take.
//!
//! The data is ready for notes that also start or end elsewhere: a
//! boundary is a time in the take, not an index.

use crate::{NoteEdit, EDIT_REACH_SECS};

/// Shortest note a split may leave, on either side.
pub const MIN_NOTE_SECS: f64 = 0.08;
/// Longest pause two notes may be joined across: a consonant or a quick
/// breath between two syllables on one note, not a rest.
pub const JOIN_GAP_SECS: f64 = 0.35;

/// The notes (frame ranges, in order) after the joins and splits in
/// `edits`. `found` are the notes found from the pitch; `midi` is the
/// pitch per frame (0 unvoiced), frame `k` at `offset_secs + k * hop_secs`.
pub(crate) fn apply(found: Vec<(usize, usize)>, midi: &[f32], offset_secs: f64, hop_secs: f64, edits: &[NoteEdit]) -> Vec<(usize, usize)> {
    if edits.iter().all(|e| !e.split && !e.joined) {
        return found;
    }
    let time = |frame: usize| offset_secs + frame as f64 * hop_secs;
    let near = |e: &NoteEdit, frame: usize| (e.start_secs - time(frame)).abs() <= EDIT_REACH_SECS;
    // Joined: the boundary at the start of a note goes, if the pause before
    // it is short enough.
    let gap = (JOIN_GAP_SECS / hop_secs).round() as usize;
    let mut notes: Vec<(usize, usize)> = Vec::with_capacity(found.len());
    for note in found {
        match notes.last_mut() {
            Some(last) if note.0 - last.1 <= gap && edits.iter().any(|e| e.joined && near(e, note.0)) => last.1 = note.1,
            _ => notes.push(note),
        }
    }
    // Split: a new boundary inside a note, leaving at least MIN_NOTE_SECS
    // on either side (so never on top of one that is there).
    let least = (MIN_NOTE_SECS / hop_secs).round() as usize;
    let mut splits: Vec<f64> = edits.iter().filter(|e| e.split && !e.joined).map(|e| e.start_secs).collect();
    splits.sort_by(f64::total_cmp);
    for secs in splits {
        let at = ((secs - offset_secs) / hop_secs).round();
        if at < 0.0 {
            continue;
        }
        let at = at as usize;
        if let Some(i) = notes.iter().position(|(from, to)| *from < at && at < *to) {
            let (from, to) = notes[i];
            if at - from >= least && to - at >= least {
                notes[i] = (from, at);
                notes.insert(i + 1, (at, to));
            }
        }
    }
    // Every note has something sung in it.
    notes.retain(|(from, to)| midi[*from..*to].iter().any(|m| *m > 0.0));
    notes
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOP: f64 = 0.01;

    /// Three notes: 0.0–0.5 s and 0.5–1.0 s sung without a break, then a
    /// 0.2 s pause and 1.2–1.8 s.
    fn found() -> (Vec<(usize, usize)>, Vec<f32>) {
        let mut midi = vec![60.0; 100];
        midi[50..100].fill(62.0);
        midi.extend(vec![0.0; 20]);
        midi.extend(vec![64.0; 60]);
        (vec![(0, 50), (50, 100), (120, 180)], midi)
    }

    fn at(secs: f64) -> NoteEdit {
        NoteEdit { start_secs: secs, ..Default::default() }
    }

    #[test]
    fn without_splits_or_joins_the_notes_are_as_found() {
        let (notes, midi) = found();
        let edits = [NoteEdit { pitch: Some(61.0), ..at(0.5) }];
        assert_eq!(apply(notes.clone(), &midi, 0.0, HOP, &edits), notes);
    }

    #[test]
    fn a_note_is_split_where_asked_and_not_too_near_its_ends() {
        let (notes, midi) = found();
        let split = |secs: f64| NoteEdit { split: true, ..at(secs) };
        assert_eq!(apply(notes.clone(), &midi, 0.0, HOP, &[split(0.25)]), vec![(0, 25), (25, 50), (50, 100), (120, 180)]);
        // Twice in one note, given in any order.
        assert_eq!(apply(notes.clone(), &midi, 0.0, HOP, &[split(1.6), split(1.4)]), vec![(0, 50), (50, 100), (120, 140), (140, 160), (160, 180)]);
        // Under MIN_NOTE_SECS from an end, or outside any note: nothing.
        assert_eq!(apply(notes.clone(), &midi, 0.0, HOP, &[split(0.05), split(0.47), split(1.1)]), notes);
        // On the take's own time: a take that starts later moves the frames.
        assert_eq!(apply(notes.clone(), &midi, 2.0, HOP, &[split(2.25)])[..2], [(0, 25), (25, 50)]);
    }

    #[test]
    fn notes_are_joined_across_short_pauses_only() {
        let (notes, midi) = found();
        let join = |secs: f64| NoteEdit { joined: true, ..at(secs) };
        assert_eq!(apply(notes.clone(), &midi, 0.0, HOP, &[join(0.5)]), vec![(0, 100), (120, 180)]);
        // Across the 0.2 s pause, and all three into one.
        assert_eq!(apply(notes.clone(), &midi, 0.0, HOP, &[join(0.52), join(1.2)]), vec![(0, 180)]);
        // A join at the first note, or nowhere near a boundary, does nothing.
        assert_eq!(apply(notes.clone(), &midi, 0.0, HOP, &[join(0.0), join(0.8)]), notes);
        // Not across a rest.
        let mut far = midi.clone();
        far.splice(100..120, vec![0.0; 50]);
        let spread = vec![(0, 50), (50, 100), (150, 210)];
        assert_eq!(apply(spread.clone(), &far, 0.0, HOP, &[join(1.5)]), spread);
        // A joined note can be split again elsewhere.
        assert_eq!(apply(notes, &midi, 0.0, HOP, &[join(0.5), NoteEdit { split: true, ..at(0.7) }]), vec![(0, 70), (70, 100), (120, 180)]);
    }
}
