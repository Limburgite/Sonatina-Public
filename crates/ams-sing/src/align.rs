//! Moving the notes of a take toward the original singer's timing (对齐原唱):
//! the take and the separated original vocal are compared line by line
//! (see [`ams_tune::align`]) and what comes out is written into the notes'
//! hand edits, where the correction carries it out and where it can be
//! changed further or taken back like any other edit.
//!
//! Everything is on the song's timeline, where the take sits after the
//! latency of its recording was compensated: only the singer's own timing
//! is changed. Edits stay in the take's own time, as always.

use crate::session::{edit_for, Note, NoteEdit, StoredTake, EDIT_REACH_SECS};
use ams_dsp::pitch::PitchTrack;
use ams_tune::align::{align, Voice};

pub use ams_tune::align::{AlignOptions, Alignment, Level};
/// How timing changes behave (who owns which edge, how far a drag may go).
pub use ams_tune::timing;

/// The original singer: the separated vocal (interleaved, `channels` per
/// frame, its first sample at the song's start) and its melody.
pub struct Guide<'a> {
    pub samples: &'a [f32],
    pub channels: usize,
    pub rate: u32,
    pub melody: &'a PitchTrack,
}

/// The take's recording as sung (mono, `rate`), its first sample at
/// `take.song_start_secs`.
pub struct TakeAudio<'a> {
    pub samples: &'a [f32],
    pub rate: u32,
}

/// What aligning did: the edits to use from now on and what was found,
/// counted over the notes it was asked for.
#[derive(Clone, Debug, Default)]
pub struct Aligned {
    pub edits: Vec<NoteEdit>,
    pub alignment: Alignment,
}

/// Move `notes` (the take's notes as sung, on the song's timeline; all of
/// them, or those in `only`) toward the timing of `guide`, comparing one of
/// `lines` (start and end of each line of the song) at a time. `edits` are
/// the hand edits now; what else they change about each note stays.
#[allow(clippy::too_many_arguments)]
pub fn align_take(take: &StoredTake, audio: &TakeAudio, guide: &Guide, lines: &[(f64, f64)], notes: &[Note], edits: &[NoteEdit], only: Option<(usize, usize)>, opts: &AlignOptions) -> Aligned {
    let start = take.song_start_secs;
    let bounds = (start, start + audio.samples.len() as f64 / audio.rate.max(1) as f64);
    let reach = opts.max_shift_secs.max(0.0) + 1.0;
    let (from, to) = (bounds.0 - reach, bounds.1 + reach);
    let take_level = Level::of(audio.samples, 1, audio.rate, from - start, to - start).moved_by(start);
    let guide_level = Level::of(guide.samples, guide.channels, guide.rate, from, to);
    let edit_of = |note: &Note| {
        let at = note.start_secs - start;
        edit_for(edits, at).copied().unwrap_or(NoteEdit { start_secs: at, ..Default::default() })
    };
    let current: Vec<(f64, f64)> = notes.iter().map(|n| edit_of(n).shifts()).collect();
    let found = align(&Voice { pitch: &take.pitch, level: &take_level }, &Voice { pitch: guide.melody, level: &guide_level }, lines, notes, &current, opts, bounds);

    let (first, last) = only.map_or((0, notes.len().saturating_sub(1)), |(a, b)| (a.min(b), a.max(b)));
    let mut result = Aligned { edits: edits.to_vec(), ..Default::default() };
    let mut counted = Alignment { moves: found.moves.clone(), ..Default::default() };
    for (i, note) in notes.iter().enumerate() {
        let Some((moved_start, moved_end)) = found.moves[i].filter(|_| (first..=last).contains(&i)) else { continue };
        counted.compared += 1;
        if moved_start != 0.0 || moved_end != 0.0 {
            counted.moved += 1;
            counted.mean_shift_secs += moved_start.abs().max(moved_end.abs());
        }
        // A note sung straight into the next does not own its end: that
        // follows the next note's start.
        let owns_end = !notes.get(i + 1).is_some_and(|next| timing::connected(note, next));
        let ms = |secs: f64| (secs * 1000.0).round() as f32;
        let edit = NoteEdit { start_shift_ms: ms(moved_start), end_shift_ms: if owns_end { ms(moved_end) } else { 0.0 }, ..edit_of(note) };
        result.edits.retain(|e| e.joined || (e.start_secs - edit.start_secs).abs() > EDIT_REACH_SECS);
        if !edit.is_empty() {
            result.edits.push(edit);
        }
    }
    result.edits.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    if counted.moved > 0 {
        counted.mean_shift_secs /= counted.moved as f64;
    }
    result.alignment = counted;
    result
}

/// The edits with the timing of `notes` (or those in `only`) back as sung:
/// where each starts and where it ends, so also the start of a note sung
/// straight after the last of them.
pub fn timing_as_sung(take: &StoredTake, notes: &[Note], edits: &[NoteEdit], only: Option<(usize, usize)>) -> Vec<NoteEdit> {
    let (first, last) = only.map_or((0, notes.len().saturating_sub(1)), |(a, b)| (a.min(b), a.max(b)));
    let mut out = edits.to_vec();
    let mut reset = |note: &Note, end_too: bool| {
        let at = note.start_secs - take.song_start_secs;
        for e in out.iter_mut().filter(|e| !e.joined && (e.start_secs - at).abs() <= EDIT_REACH_SECS) {
            e.start_shift_ms = 0.0;
            if end_too {
                e.end_shift_ms = 0.0;
            }
        }
    };
    for note in notes.get(first..=last).unwrap_or(&[]) {
        reset(note, true);
    }
    if let (Some(end), Some(next)) = (notes.get(last), notes.get(last + 1)) {
        if timing::connected(end, next) {
            reset(next, false);
        }
    }
    out.retain(|e| !e.is_empty());
    out
}
