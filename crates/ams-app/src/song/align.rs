//! When the notes of the take are heard: where each note is put by the
//! timing edits, and aligning the take to the original singer from what
//! the open song already holds (see `ams_sing::align`).

use super::{Song, GUIDE};
use crate::lang::tk;
use ams_sing::align::{align_take, timing, timing_as_sung, AlignOptions, Aligned, Guide, TakeAudio};
use ams_sing::session::NoteEdit;

impl Song {
    /// The take's first and last moment on the song's timeline.
    pub fn take_bounds(&self) -> Option<(f64, f64)> {
        let take = self.take.as_ref()?;
        let secs = match &self.raw_take {
            Some(raw) => raw.samples.len() as f64 / raw.rate.max(1) as f64,
            None => take.pitch.midi.len() as f64 * take.pitch.hop_secs,
        };
        Some((take.song_start_secs, take.song_start_secs + secs))
    }

    /// Where each of `sung_notes` is heard with `edits` (start and end,
    /// song seconds): what the correction will make of them.
    pub fn heard_with(&self, edits: &[NoteEdit]) -> Vec<(f64, f64)> {
        let base = self.take.as_ref().map_or(0.0, |t| t.song_start_secs);
        let bounds = self.take_bounds().unwrap_or((f64::MIN / 4.0, f64::MAX / 4.0));
        let notes = &self.sung_notes;
        timing::heard(notes, |i| ams_sing::session::edit_for(edits, notes[i].start_secs - base).map_or((0.0, 0.0), NoteEdit::shifts), bounds)
    }

    /// [`Song::heard_with`] the edits as they are.
    pub fn heard(&self) -> Vec<(f64, f64)> {
        self.heard_with(&self.edits)
    }

    /// Whether `sung_notes` are the notes the edits as they are make (a
    /// split or a join changes them; they are found again by the build).
    pub fn notes_current(&self) -> bool {
        let layout = |edits: &[NoteEdit]| edits.iter().filter(|e| e.split || e.joined).map(|e| (e.start_secs, e.split, e.joined)).collect::<Vec<_>>();
        self.notes_recipe().is_some_and(|r| layout(&r.edits) == layout(&self.edits))
    }

    /// How many notes have their timing changed.
    pub fn retimed(&self) -> usize {
        self.edits.iter().filter(|e| !e.joined && e.retimed()).count()
    }

    /// The edits with the notes (all, or those in `only`) moved toward the
    /// original singer's timing, or why that cannot be done.
    pub fn aligned(&self, only: Option<(usize, usize)>, opts: &AlignOptions) -> Result<Aligned, &'static str> {
        let (Some(take), Some(raw)) = (self.take.as_ref(), self.raw_take.as_ref()) else {
            return Err(tk("还没有录音，没有可以对齐的音。"));
        };
        if !self.notes_current() {
            return Err(tk("正在找出这段录音里的每个音…"));
        }
        if self.sung_notes.is_empty() {
            return Err(tk("这段录音里没有找到可以修的音。"));
        }
        if self.melody.voiced_frames() == 0 {
            return Err(tk("未在原唱中找到清晰的旋律，无法对齐。"));
        }
        // At a practice tempo the song in memory is the slowed one, while
        // the take and the melody are in the song's own time.
        if self.practice.tempo != 100 {
            return Err(tk("对齐要在原速下进行，请先把速度调回 100%。"));
        }
        let guide = Guide { samples: &self.stems[GUIDE], channels: 2, rate: self.rate, melody: &self.melody };
        let audio = TakeAudio { samples: &raw.samples, rate: raw.rate };
        let lines: Vec<(f64, f64)> = self.spans.iter().map(|(start, end, _)| (*start, *end)).collect();
        Ok(align_take(take, &audio, &guide, &lines, &self.sung_notes, &self.edits, only, opts))
    }

    /// The edits with the timing of the notes (all, or those in `only`)
    /// back as sung.
    pub fn timing_reset(&self, only: Option<(usize, usize)>) -> Vec<NoteEdit> {
        match &self.take {
            Some(take) => timing_as_sung(take, &self.sung_notes, &self.edits, only),
            None => self.edits.clone(),
        }
    }
}
