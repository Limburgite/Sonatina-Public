//! Vocal pitch correction (classical DSP, no model).
//!
//! The method is pitch-synchronous overlap-add (TD-PSOLA): the voice is cut
//! into grains two pitch periods long, centred on each glottal cycle, and
//! the grains are laid back down closer together or further apart. Because
//! each grain keeps its own spectral envelope, the formants (and so the
//! timbre of the voice) stay where they were while the pitch moves. Length
//! and timing are unchanged.
//!
//! What it does not do: it cannot create notes that were not sung, it does
//! not change timing by itself (only as asked, see [`timing`]), and large shifts (more than a few semitones) sound
//! processed. Unvoiced sound (breaths, consonants, silence) is passed
//! through unchanged (to within float rounding), and so, with
//! [`TuneOptions::protect_unvoiced`], are the noisy parts the pitch tracker
//! still hears a pitch in (see [`unvoiced`]).
//!
//! Note by note: the correction finds the notes that were sung
//! ([`Note`]), and each can be changed by hand ([`NoteEdit`]): put on
//! another pitch, left exactly as sung, given more or less vibrato, made
//! louder or quieter, or given a brighter or darker timbre (the formants
//! are moved by reading each grain faster or slower, which leaves the
//! pitch where the grain spacing puts it). It can have the slow drift
//! taken out of it and its own glide in from the note before ([`shape`]),
//! and notes can be split and joined ([`layout`]). A note can also be
//! moved earlier or later and made longer or shorter ([`timing`]): the
//! same grains are then laid down where the note is to be heard, repeated
//! or left out where it is stretched or squeezed, so pitch and formants
//! stay; [`align`] works out such moves from the original singer.

use ams_core::Result;
use ams_dsp::pitch::{PitchTrack, HOP_SECS};
use std::sync::Arc;

mod aim;
pub mod align;
mod grains;
pub mod guide;
pub mod harmony;
pub mod key;
pub mod layout;
mod meant;
mod recording;
mod render;
pub mod shape;
pub mod timing;
pub mod unvoiced;

pub use aim::Grid;
pub use layout::{JOIN_GAP_SECS, MIN_NOTE_SECS};
pub use recording::Recording;
pub(crate) use recording::Heard;

/// What each sung note is pulled towards.
pub enum Target<'a> {
    /// The nearest semitone.
    Chromatic,
    /// A reference melody (the original singer's), compared octave-free.
    /// `offset_secs` is the song time of the first sample; `key_shift` is
    /// added to the melody (the karaoke key change).
    Reference { melody: &'a PitchTrack, offset_secs: f64, key_shift: f32 },
    /// The same, with the melody laid where this singer sings it and each
    /// line's own offset known (see [`guide::follow`]).
    Followed { guide: &'a guide::Followed, offset_secs: f64, key_shift: f32 },
    /// The nearest note of a scale.
    Scale(Scale),
    /// The notes of a grid with its own tuning and preferences. Like the
    /// nearest semitone and the nearest note of a scale, it is decided for
    /// all notes together (see [`Grid`]).
    Grid(Grid),
    /// A fixed transposition in semitones, applied to everything voiced.
    Shift(f32),
}

/// Which notes a scale has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScaleKind {
    Major,
    /// Natural minor.
    Minor,
    /// Major pentatonic (do re mi so la).
    Pentatonic,
}

impl ScaleKind {
    pub const ALL: [ScaleKind; 3] = [ScaleKind::Major, ScaleKind::Minor, ScaleKind::Pentatonic];

    /// Semitones above the root.
    pub fn steps(self) -> &'static [u8] {
        match self {
            ScaleKind::Major => &[0, 2, 4, 5, 7, 9, 11],
            ScaleKind::Minor => &[0, 2, 3, 5, 7, 8, 10],
            ScaleKind::Pentatonic => &[0, 2, 4, 7, 9],
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            ScaleKind::Major => "major",
            ScaleKind::Minor => "minor",
            ScaleKind::Pentatonic => "pentatonic",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == key)
    }
}

/// A key: root pitch class (0 = C, 1 = C sharp ... 11 = B) and kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Scale {
    pub root: u8,
    pub kind: ScaleKind,
}

impl Scale {
    /// The same scale moved by `semitones`.
    pub fn shifted(self, semitones: i32) -> Self {
        Scale { root: (self.root as i32 + semitones).rem_euclid(12) as u8, kind: self.kind }
    }

    pub fn contains(&self, midi: i32) -> bool {
        let step = (midi - self.root as i32).rem_euclid(12) as u8;
        self.kind.steps().contains(&step)
    }

    /// The scale note nearest to `midi` (fractional MIDI note number).
    pub fn nearest(&self, midi: f32) -> f32 {
        let centre = midi.round() as i32;
        (centre - 3..=centre + 3)
            .filter(|n| self.contains(*n))
            .min_by(|a, b| (*a as f32 - midi).abs().total_cmp(&(*b as f32 - midi).abs()))
            .unwrap_or(centre) as f32
    }
}

/// Krumhansl–Kessler key profiles (how well each scale step fits a key).
const MAJOR_PROFILE: [f32; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const MINOR_PROFILE: [f32; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];

/// How well a key explains the pitch classes heard (0 = C): the correlation
/// with its profile, up to 1.
pub(crate) fn key_fit(weight: &[f32; 12], scale: Scale) -> f32 {
    let profile = if scale.kind == ScaleKind::Minor { &MINOR_PROFILE } else { &MAJOR_PROFILE };
    let p: Vec<f32> = (0..12).map(|i| profile[(i + 12 - scale.root as usize) % 12]).collect();
    let (mw, mp) = (weight.iter().sum::<f32>() / 12.0, p.iter().sum::<f32>() / 12.0);
    let (mut num, mut dw, mut dp) = (0.0, 0.0, 0.0);
    for i in 0..12 {
        num += (weight[i] - mw) * (p[i] - mp);
        dw += (weight[i] - mw).powi(2);
        dp += (p[i] - mp).powi(2);
    }
    if dw <= 0.0 { 0.0 } else { num / (dw * dp).sqrt() }
}

/// How long each pitch class sounds in a melody in a song `tuning`
/// semitones above A = 440 Hz. `None` with under three seconds of it.
pub(crate) fn pitch_classes(track: &PitchTrack, tuning: f32) -> Option<[f32; 12]> {
    let mut weight = [0.0f32; 12];
    let mut voiced = 0usize;
    for m in track.midi.iter().filter(|m| **m > 0.0) {
        weight[((m - tuning).round() as i32).rem_euclid(12) as usize] += 1.0;
        voiced += 1;
    }
    ((voiced as f64) * track.hop_secs >= 3.0).then_some(weight)
}

/// The key a melody is most likely in, by correlating how long each pitch
/// class sounds with the major and minor key profiles. Returns the key and
/// the correlation (up to 1). `None` with under three seconds of melody.
/// A major key and its relative minor share their notes, so mistaking one
/// for the other does not change what correction does. With an
/// accompaniment, or for a take that may be out of tune, see
/// [`key::estimate_key`].
pub fn estimate_scale(track: &PitchTrack) -> Option<(Scale, f32)> {
    let weight = pitch_classes(track, 0.0)?;
    (0..12)
        .flat_map(|root| [ScaleKind::Major, ScaleKind::Minor].map(|kind| Scale { root, kind }))
        .map(|scale| (scale, key_fit(&weight, scale)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TuneOptions {
    /// 0 = leave the voice alone, 1 = move fully onto the target.
    pub strength: f32,
    /// How quickly the correction follows the voice, in milliseconds. Long
    /// values glide between notes; 0 jumps straight to each note.
    pub retune_ms: f32,
    /// Notes further than this from their target (semitones) are left
    /// alone: that far off is a different note, not a tuning error.
    pub max_correction: f32,
    /// How much of the singer's vibrato and pitch movement within a note
    /// is kept: 1 = all of it, 0 = flattened to a steady pitch (with zero
    /// retune time, the hard "electronic" effect), above 1 = deepened.
    pub vibrato: f32,
    /// How much of the slow wander within each corrected note that the
    /// correction leaves is taken out: 0 = none, 1 = the note's middle line
    /// made level relative to the chosen target. The guide's bends, vibrato
    /// and the attack stay ([`shape::drift_shift`]).
    pub drift: f32,
    /// Leave unvoiced sound inside the voice (s, sh, t, f, breaths) out of
    /// pitch and formant correction, with short crossfades.
    pub protect_unvoiced: bool,
}

impl TuneOptions {
    /// Fixes clear tuning errors, keeps vibrato and character.
    pub fn natural() -> Self {
        TuneOptions { strength: 0.75, retune_ms: 150.0, max_correction: 1.5, vibrato: 1.0, drift: 0.0, protect_unvoiced: true }
    }

    /// Tighter: full correction, faster.
    pub fn studio() -> Self {
        TuneOptions { strength: 1.0, retune_ms: 70.0, max_correction: 2.0, vibrato: 1.0, drift: 0.0, protect_unvoiced: true }
    }

    /// The audible hard-tune effect.
    pub fn electronic() -> Self {
        TuneOptions { strength: 1.0, retune_ms: 0.0, max_correction: 2.5, vibrato: 0.0, drift: 0.0, protect_unvoiced: true }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TuneReport {
    /// Seconds of the input in which a pitch was found.
    pub voiced_secs: f64,
    /// Seconds that were actually moved (by more than 2 cents).
    pub corrected_secs: f64,
    /// Seconds left alone for being too far from their target.
    pub skipped_secs: f64,
    /// Average size of the corrections applied, in cents.
    pub mean_correction_cents: f32,
    /// Largest correction applied, in cents.
    pub max_correction_cents: f32,
    /// Seconds of unvoiced sound left out of the correction.
    pub unvoiced_secs: f64,
}

/// One sung note, as the correction found it. Times are seconds from the
/// first sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Note {
    pub start_secs: f64,
    pub end_secs: f64,
    /// The pitch that was sung (the middle of the note), as a MIDI number.
    pub sung: f32,
    /// Where the correction puts it; equal to `sung` when it is left alone.
    pub placed: f32,
    /// A [`NoteEdit`] applies to it.
    pub edited: bool,
    /// The automatic glide into it from the note before, in milliseconds:
    /// the singer's own, as far as the vibrato setting keeps it, else the
    /// retune time. `None` when it begins after a pause, with nothing to
    /// glide from.
    pub glide_ms: Option<f32>,
    /// How far its middle line strays as sung (slow drift, attack and
    /// release left out), in semitones.
    pub drift: f32,
    /// Where it is heard once its timing is changed (see [`timing`]); the
    /// same as `start_secs` and `end_secs` when it is not.
    pub heard_start_secs: f64,
    pub heard_end_secs: f64,
}

impl Note {
    /// The same note with every time moved by `secs` (onto another
    /// timeline).
    pub fn moved_by(self, secs: f64) -> Note {
        Note {
            start_secs: self.start_secs + secs,
            end_secs: self.end_secs + secs,
            heard_start_secs: self.heard_start_secs + secs,
            heard_end_secs: self.heard_end_secs + secs,
            ..self
        }
    }
}

/// What was changed by hand about one note.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct NoteEdit {
    /// Start of the note it belongs to (seconds from the first sample); the
    /// note starting nearest, within [`EDIT_REACH_SECS`], gets it.
    pub start_secs: f64,
    /// Put the note on this pitch (a MIDI number, fractions allowed), however
    /// far that is. `None` leaves the pitch to the automatic correction.
    pub pitch: Option<f32>,
    /// Leave the pitch of this note exactly as sung.
    pub bypass: bool,
    /// Vibrato kept in this note (as [`TuneOptions::vibrato`]); `None` is
    /// the general setting.
    pub vibrato: Option<f32>,
    /// Level change in decibels.
    pub gain_db: f32,
    /// Formants moved by this many semitones: brighter (+) or darker (−)
    /// timbre at the same pitch.
    pub formant: f32,
    /// Slow drift taken out of this note (as [`TuneOptions::drift`]);
    /// `None` is the general setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drift: Option<f32>,
    /// Milliseconds the pitch takes to glide into this note from the one
    /// before; `None` is automatic (see [`Note::glide_ms`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glide_ms: Option<f32>,
    /// A note begins here although none was found: the note this falls in
    /// is split in two at `start_secs`. The other fields are the second
    /// part's.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub split: bool,
    /// The note beginning here is joined onto the one before it (see
    /// [`JOIN_GAP_SECS`]); the joined note keeps the first one's edit, so
    /// the other fields here mean nothing.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub joined: bool,
    /// Milliseconds the note's start is moved: later (+) or earlier (−).
    #[serde(skip_serializing_if = "is_zero")]
    pub start_shift_ms: f32,
    /// Milliseconds its end is moved, when a pause follows it: a note sung
    /// straight into the next ends where that one starts (see [`timing`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub end_shift_ms: f32,
}

fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

impl Default for NoteEdit {
    fn default() -> Self {
        NoteEdit { start_secs: 0.0, pitch: None, bypass: false, vibrato: None, gain_db: 0.0, formant: 0.0, drift: None, glide_ms: None, split: false, joined: false, start_shift_ms: 0.0, end_shift_ms: 0.0 }
    }
}

impl NoteEdit {
    /// Changes nothing: not worth keeping.
    pub fn is_empty(&self) -> bool {
        self.pitch.is_none() && !self.bypass && self.vibrato.is_none() && self.gain_db == 0.0 && self.formant == 0.0 && self.drift.is_none() && self.glide_ms.is_none() && !self.split && !self.joined && !self.retimed()
    }

    /// Its start or end is moved.
    pub fn retimed(&self) -> bool {
        self.start_shift_ms != 0.0 || self.end_shift_ms != 0.0
    }

    /// How far its start and its end are moved, in seconds.
    pub fn shifts(&self) -> (f64, f64) {
        (self.start_shift_ms as f64 / 1000.0, self.end_shift_ms as f64 / 1000.0)
    }

    /// The same note put back to the automatic correction; a split made by
    /// hand stays.
    pub fn cleared(&self) -> NoteEdit {
        NoteEdit { start_secs: self.start_secs, split: self.split, ..Default::default() }
    }
}

/// How far from a note's start an edit may be and still belong to it.
pub const EDIT_REACH_SECS: f64 = 0.045;

/// The edit that belongs to a note starting at `start_secs`, if any. A
/// join belongs to no note (the note it was at is gone).
pub fn edit_for(edits: &[NoteEdit], start_secs: f64) -> Option<&NoteEdit> {
    edits
        .iter()
        .filter(|e| !e.joined && (e.start_secs - start_secs).abs() <= EDIT_REACH_SECS)
        .min_by(|a, b| (a.start_secs - start_secs).abs().total_cmp(&(b.start_secs - start_secs).abs()))
}

/// Per-frame analysis: cleaned pitch and the shift to apply.
#[derive(Clone, Debug)]
struct Plan {
    hop_secs: f64,
    offset_secs: f64,
    midi: Vec<f32>,
    /// Semitones to shift each frame by.
    shift: Vec<f32>,
    /// Semitones to move the formants by, per frame.
    formant: Vec<f32>,
    /// Level change per frame, linear.
    gain: Vec<f32>,
    notes: Vec<Note>,
    /// Unvoiced spans to leave as they were (seconds from the first sample).
    unvoiced: Vec<(f64, f64)>,
    /// Whether they are left ([`TuneOptions::protect_unvoiced`]).
    protects: bool,
    /// Where the sound is heard against where it was sung (seconds).
    timing: timing::TimeMap,
}

impl Plan {
    fn time(&self, frame: usize) -> f64 {
        self.offset_secs + frame as f64 * self.hop_secs
    }

    fn frame_at(&self, secs: f64) -> usize {
        (((secs - self.offset_secs) / self.hop_secs).round().max(0.0) as usize).min(self.midi.len().saturating_sub(1))
    }

    /// `values` at `secs`, linearly interpolated between frames.
    fn at(&self, values: &[f32], secs: f64, rest: f32) -> f32 {
        if values.is_empty() {
            return rest;
        }
        let x = ((secs - self.offset_secs) / self.hop_secs).clamp(0.0, (values.len() - 1) as f64);
        let i = x.floor() as usize;
        let j = (i + 1).min(values.len() - 1);
        let f = (x - i as f64) as f32;
        values[i] * (1.0 - f) + values[j] * f
    }

    /// Shift at `secs`.
    fn shift_at(&self, secs: f64) -> f32 {
        self.at(&self.shift, secs, 0.0)
    }

    /// The unvoiced spans where they are heard.
    fn heard_unvoiced(&self) -> Vec<(f64, f64)> {
        self.unvoiced.iter().map(|(a, b)| (self.timing.heard_at(*a), self.timing.heard_at(*b))).collect()
    }
}

// Reject isolated tracking errors without smearing a sustained pitch change.
// In a gap require both sides to agree and be close together in time.
/// How far a frame's goal may be from the rest of the note's and still be
/// the same guide note.
const SAME_NOTE: f32 = 0.75;
/// The longest stretch (frames) carried from its neighbours.
const CARRIED: usize = 15;
/// Half of about one cycle of vibrato, in frames.
const VIBRATO: usize = 10;
/// How far the voice wanders from a line's own offset, in semitones.
const LINE_WANDERS: f32 = 0.4;
/// From this strength on a line off by whole semitones is moved all the way;
/// under it only a hint of correction was asked for.
const WHOLE_FROM: f32 = 0.5;

/// One sung note is given one steady guide.
///
/// The guide is another singer, followed frame by frame, and two things in
/// it are theirs and not this singer's mistakes:
/// - short holes (a consonant, an unsure frame): leaving those frames
///   uncorrected drops the pitch back in the middle of a held note, several
///   times a second on a guide with many holes, which is heard as a
///   wavering tape;
/// - the next or the previous note, reached a little early or left a
///   little late: following it bends a held note by a whole interval.
///
/// So stretches of up to [`CARRIED`] frames with no goal, one out of reach
/// or one on another note take the goal of their neighbours. Bends and real
/// note changes pass unchanged; a longer hole or a longer stay on another
/// note is left as it was.
fn steady_goals(goals: &mut [Option<f32>], midi: &[f32], in_reach: impl Fn(f32) -> bool) {
    let mut near: Vec<f32> = goals.iter().flatten().copied().filter(|g| in_reach(*g)).collect();
    if near.is_empty() {
        return;
    }
    near.sort_by(f32::total_cmp);
    let note = near[near.len() / 2];
    let stray = |g: Option<f32>| !g.is_some_and(|g| in_reach(g) && (g - note).abs() <= SAME_NOTE);
    let n = goals.len();
    let mut a = 0;
    while a < n {
        if midi[a] <= 0.0 || !stray(goals[a]) {
            a += 1;
            continue;
        }
        let mut b = a;
        while b < n && midi[b] > 0.0 && stray(goals[b]) {
            b += 1;
        }
        if b - a <= CARRIED {
            let left = a.checked_sub(1).and_then(|i| goals[i]).filter(|g| midi[a - 1] > 0.0 && !stray(Some(*g)));
            let right = goals.get(b).copied().flatten().filter(|g| midi[b] > 0.0 && !stray(Some(*g)));
            for i in a..b {
                goals[i] = match (left, right) {
                    (Some(l), Some(r)) => Some(l + (r - l) * (i + 1 - a) as f32 / (b + 1 - a) as f32),
                    (Some(g), None) | (None, Some(g)) => Some(g),
                    (None, None) => goals[i],
                };
            }
        }
        a = b;
    }
}

/// The whole semitones in an offset. Between half a semitone and a whole one
/// more and more of it, so that two lines hardly apart stay so.
fn whole_semitones(lean: f32) -> f32 {
    let (whole, rest) = (lean.abs().floor(), lean.abs().fract());
    (whole + ((rest - 0.5) * 2.0).max(0.0)).copysign(lean)
}

/// Single notes of a line may be this far from its own offset and it still
/// says where the notes are that the guide does not have, and a note this
/// far from one of the song's is meant to be that.
const STEADY: f32 = 0.3;
const NEARLY: f32 = 0.35;
/// The share of a note that has to have a goal for the rest to follow it.
const KNOWN: f32 = 0.35;

/// A note of a line that follows the guide has a goal throughout: where the
/// guide is silent or unsure, the one it has nearest by in the same note.
/// With too little of that, all of the note goes by `line`, if there is
/// something to say.
fn fill_goals(goals: &mut [Option<f32>], midi: &[f32], line: Option<f32>) {
    let voiced = midi.iter().filter(|m| **m > 0.0).count();
    let known: Vec<usize> = (0..goals.len()).filter(|i| goals[*i].is_some()).collect();
    let told = known.len() as f32 >= KNOWN * voiced as f32;
    if !told && line.is_none() {
        return;
    }
    for i in (0..goals.len()).filter(|i| midi[*i] > 0.0) {
        if !told {
            goals[i] = line;
        } else if goals[i].is_none() {
            let next = known.partition_point(|k| *k < i);
            let near = known[next.saturating_sub(1)..(next + 1).min(known.len())].iter().min_by_key(|k| k.abs_diff(i));
            goals[i] = near.and_then(|k| goals[*k]);
        }
    }
}

/// The guide's goals with its vibrato averaged out, over the same window as
/// the singer's own (see `slow` in [`plan`]). The singer keeps their own
/// vibrato; the other singer's on top of it would beat against it.
fn level_goals(goals: &[Option<f32>]) -> Vec<Option<f32>> {
    goals.iter().enumerate().map(|(k, goal)| {
        let here = (*goal)?;
        // Not across a step to another note.
        let (sum, count) = goals[k.saturating_sub(VIBRATO)..(k + VIBRATO + 1).min(goals.len())].iter().flatten()
            .filter(|g| (**g - here).abs() <= SAME_NOTE).fold((0.0f32, 0usize), |(sum, count), g| (sum + g, count + 1));
        Some(sum / count as f32)
    }).collect()
}

fn reference_at(melody: &PitchTrack, t: f64) -> Option<f32> {
    let here = melody.at(t);
    let mut notes = [0.0; 9];
    let mut count = 0;
    let mut left = None;
    let mut right = None;
    for step in -4..=4 {
        if let Some(m) = melody.at(t + step as f64 * HOP_SECS) {
            if step < 0 { left = Some(m); }
            if step > 0 && right.is_none() { right = Some(m); }
            notes[count] = m;
            count += 1;
        }
    }
    if count < 3 { return here; }
    // A guide can alternate between a fundamental and its octave. Compare
    // neighbours in one register BEFORE selecting the median. Otherwise a
    // single bad estimate between those octaves can become the target.
    // Anchor to the guide itself, so a distant note remains distant.
    let anchor = here.or(left)?;
    let near = |m:f32| m - 12.0 * ((m - anchor) / 12.0 + 0.5).floor();
    if here.is_none() && (count < 4 || (left? - near(right?)).abs() > 0.6) { return None; }
    for m in &mut notes[..count] { *m = near(*m); }
    notes[..count].sort_unstable_by(f32::total_cmp);
    Some(notes[count / 2])
}

/// The least step to another note, in semitones. Two notes a semitone apart,
/// each sung a little towards the other, are still two.
const NEXT_NOTE: f32 = 0.65;
/// Where the way there is this far on the next note begins, if it goes on
/// as far.
const CLEARLY: f32 = 0.75;

/// The notes in a pitch line, as frame ranges.
pub(crate) fn note_spans(midi: &[f32]) -> Vec<(usize, usize)> {
    let n = midi.len();
    // Work one sung stretch (run of voiced frames) at a time.
    let mut segments: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < n {
        if midi[i] <= 0.0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && midi[i] > 0.0 {
            i += 1;
        }
        let run = &midi[start..i];
        // Follow the pitch without its fastest wiggles (median over ~150 ms)
        // to find where one note ends and the next begins: a move of nearly
        // a semitone that lasts.
        let followed: Vec<f32> = (0..run.len())
            .map(|k| {
                let mut near: Vec<f32> = run[k.saturating_sub(7)..(k + 8).min(run.len())].to_vec();
                near.sort_by(f32::total_cmp);
                near[near.len() / 2]
            })
            .collect();
        let mut note_starts = vec![0usize];
        let (mut level, mut count, mut away) = (followed[0], 1.0f32, 0usize);
        for k in 1..run.len() {
            if (followed[k] - level).abs() > NEXT_NOTE {
                away += 1;
                if away >= 4 {
                    let left = k + 1 - away;
                    let boundary = (left..=k).find(|b| (followed[*b] - level).abs() > CLEARLY).unwrap_or(left);
                    note_starts.push(boundary);
                    level = followed[k];
                    count = 1.0;
                    away = 0;
                }
            } else {
                away = 0;
                level += (followed[k] - level) / (count + 1.0);
                count += 1.0;
            }
        }
        note_starts.push(run.len());
        segments.extend(note_starts.windows(2).map(|note| (start + note[0], start + note[1])));
    }
    segments
}

fn plan(heard: &Heard, target: &Target, opts: &TuneOptions, edits: &[NoteEdit], report: &mut TuneReport) -> Plan {
    let Heard { track, levels, loudest, secs, .. } = heard;
    let n = track.len();
    let unvoiced = if opts.protect_unvoiced { heard.unvoiced.clone() } else { Vec::new() };
    let midi = track.midi.clone();
    let strength = opts.strength.clamp(0.0, 1.0);
    let mut shift = vec![0.0f32; n];
    let mut formant = vec![0.0f32; n];
    let mut gain = vec![1.0f32; n];
    let mut notes = Vec::new();

    let segments = note_spans(&midi);
    // Then as changed by hand: notes joined and split.
    let segments = layout::apply(segments, &midi, track.offset_secs, HOP_SECS, edits);
    // When each is heard: where it was sung, or moved as asked, carrying
    // the sound around it (see `timing`).
    let time = |frame: usize| track.offset_secs + frame as f64 * HOP_SECS;
    let sung: Vec<(f64, f64)> = segments.iter().map(|&(from, to)| (time(from), time(to))).collect();
    let joined: Vec<bool> = (0..sung.len()).map(|i| sung.get(i + 1).is_some_and(|next| timing::runs_on(sung[i], *next))).collect();
    let shifts: Vec<(f64, f64)> = sung.iter().map(|(start, _)| edit_for(edits, *start).map_or((0.0, 0.0), NoteEdit::shifts)).collect();
    let bounds = (0.0, *secs);
    let mut heard = timing::heard_spans(&sung, &joined, &shifts);
    timing::sanitize(&sung, &joined, &mut heard, bounds);
    let level = |t: f64| levels.get(((t - track.offset_secs) / HOP_SECS).round().max(0.0) as usize).copied().unwrap_or(0.0);
    let audible = (loudest * 10f32.powf(-45.0 / 20.0)).max(1e-5);
    let timing = timing::map(&sung, &joined, &heard, &level, audible, HOP_SECS, bounds);

    // Two parts: moving the note onto its target (smoothed by the retune
    // time) and flattening the movement within it (not smoothed: it
    // follows the vibrato).
    let mut wanted = vec![0.0f32; n];
    let mut flatten = vec![0.0f32; n];
    // The original singer to follow, if there is one: melody, song time of
    // the first sample, key change, and how each line lies on it.
    let guide: Option<(&PitchTrack, f64, f32, Option<&guide::Followed>)> = match target {
        Target::Reference { melody, offset_secs, key_shift } => Some((melody, *offset_secs, *key_shift, None)),
        Target::Followed { guide, offset_secs, key_shift } => Some((&guide.melody, *offset_secs, *key_shift, Some(guide))),
        _ => None,
    };
    // The note the singer is on: the middle of what they sang, so vibrato
    // around a note does not flip the decision. (A joined note can have a
    // pause inside: only what was sung counts.)
    let centres: Vec<f32> = segments.iter().map(|&(from, to)| {
        let mut sorted: Vec<f32> = midi[from..to].iter().copied().filter(|m| *m > 0.0).collect();
        sorted.sort_by(f32::total_cmp);
        sorted[sorted.len() / 2]
    }).collect();
    // Without one, where all the notes go, decided together.
    let grid = match target {
        Target::Chromatic => Some(Grid::chromatic(0.0)),
        Target::Scale(scale) => Some(Grid::only(&[(0.0, *scale)], 0.0)),
        Target::Grid(grid) => Some(grid.clone()),
        _ => None,
    };
    // The line of the original's each note is in.
    let lines: Vec<Option<&guide::Line>> = sung.iter().map(|(start, end)| {
        let (_, offset_secs, _, followed) = guide?;
        guide::line_at(&followed?.lines, offset_secs + (start + end) / 2.0)
    }).collect();
    // The notes of the song, on this timeline: for the lines sung on notes
    // of the singer's own, and for what the original is silent at.
    let song = guide.and_then(|(_, offset_secs, _, followed)| Some(followed?.grid.clone()?.moved_by(-offset_secs)));
    let aims: Vec<Option<aim::Aim>> = {
        let decided = |i: &usize| guide.is_none() || lines[*i].is_some_and(|l| l.own);
        let ours: Vec<usize> = (0..sung.len()).filter(decided).collect();
        // Beside the original it is known how far off they are.
        let known = |i: usize| lines[i].map_or(0.0, |l| l.lean);
        let reach = if guide.is_some() { LINE_WANDERS } else { aim::REACH };
        let notes: Vec<aim::Sung> = ours.iter().map(|i| aim::Sung { start: sung[*i].0, end: sung[*i].1, midi: centres[*i] - known(*i) }).collect();
        let mut aims = vec![None; sung.len()];
        if let Some(grid) = grid.as_ref().or(song.as_ref()) {
            for (i, aim) in ours.into_iter().zip(aim::aim(&notes, grid, reach.min(opts.max_correction), guide.is_some())) {
                aims[i] = Some(aim::Aim { offset: aim.offset + known(i), ..aim });
            }
        }
        aims
    };
    // Accepted guide motion must survive the second, slow drift pass.
    // None marks an absent or rejected goal, distinct from a steady one.
    let mut guide_motion = (guide.is_some()
        && (opts.drift > 0.0 || edits.iter().any(|e| e.drift.unwrap_or(0.0) > 0.0)))
        .then(|| vec![Some(0.0f32); n]);
    let vibrato = opts.vibrato.clamp(0.0, 2.0);
    let mut shapes: Vec<Shaping> = Vec::with_capacity(segments.len());
    for (index, &(from, to)) in segments.iter().enumerate() {
        let voiced = midi[from..to].iter().filter(|m| **m > 0.0).count();
        let centre = centres[index];
        // Where the note would be were its line, or the take, in tune as a
        // whole: a note is judged from there.
        let line = lines[index].filter(|l| l.follows);
        let lean = line.map_or(aims[index].map_or(0.0, |a| a.offset), |l| l.lean);
        let home = centre - lean;
        // The whole semitones of that are moved in full, as far as this note
        // goes along: part of the way from another key to the song's is in
        // neither.
        let whole = |pull: f32| match strength >= WHOLE_FROM {
            true => (-whole_semitones(lean)).clamp(pull.min(0.0), pull.max(0.0)) * (1.0 - strength),
            false => 0.0,
        };
        // Too far to have been meant: from there, and from the note as it
        // is (a line of a few notes can only be judged roughly).
        let in_reach = |goal: f32| (goal - home).abs().min((goal - centre).abs()) <= opts.max_correction;
        let begins = track.offset_secs + from as f64 * HOP_SECS;
        let edit = edit_for(edits, begins).filter(|e| !e.is_empty());
        if let Some(edit) = edit {
            formant[from..to].fill(edit.formant.clamp(-12.0, 12.0));
            gain[from..to].fill(10f32.powf(edit.gain_db.clamp(-24.0, 24.0) / 20.0));
        }
        let bypass = edit.is_some_and(|e| e.bypass);
        // A note's own vibrato setting is followed in full, whatever the
        // general strength.
        let own_vibrato = edit.and_then(|e| e.vibrato);
        let (vibrato, vibrato_strength) = match own_vibrato {
            Some(own) => (own.clamp(0.0, 2.0), 1.0),
            None => (vibrato, strength),
        };
        // What the guide asks of each frame of this note, steadied as one
        // note (see `steady_goals`).
        let guided: Vec<Option<f32>> = match guide {
            // The melody where the note is heard, which is where it was
            // sung unless it was moved.
            Some(_) if aims[index].is_some() => Vec::new(),
            Some((melody, offset_secs, key_shift, followed)) if !bypass => {
                // Of a line sung late every note still is the note it was
                // sung as, also one moved a little; one moved by about as
                // much as the line was late, or in a line that was not, is
                // now where the original has it.
                let moved = heard[index].0 - sung[index].0;
                let stays = !edit.is_some_and(NoteEdit::retimed) || line.is_some_and(|l| moved.abs() < l.lag_secs.abs() / 2.0);
                let read = |t: f64| match followed {
                    Some(_) if stays => reference_at(melody, offset_secs + t),
                    Some(followed) => reference_at(&followed.raw, offset_secs + timing.heard_at(t)),
                    None => reference_at(melody, offset_secs + timing.heard_at(t)),
                };
                let at = |t: f64| read(t).map(|r| {
                    let r = r + key_shift;
                    r - 12.0 * ((r - home) / 12.0).round()
                });
                let mut goals: Vec<Option<f32>> = (from..to).map(|k| {
                    if midi[k] <= 0.0 {
                        return None;
                    }
                    let mut goal = at(track.offset_secs + k as f64 * HOP_SECS);
                    // The guide may move to the next syllable slightly before
                    // the singer. Protect both edges of sustained notes only
                    // when two voiced interior anchors agree with the singer.
                    if to - from >= 32 && (k - from < 9 || to - k <= 9) {
                        let edge = if k - from < 9 { from } else { to - 1 };
                        let inward = |i| if edge == from { edge + i } else { edge - i };
                        let anchor = |i| {
                            let j = inward(i);
                            if midi[j] <= 0.0 { return None; }
                            at(track.offset_secs + j as f64 * HOP_SECS)
                        };
                        if let (Some(g), Some(a), Some(b)) = (goal, anchor(10), anchor(14)) {
                            let mid = (a + b) * 0.5;
                            if (a - b).abs() <= 0.30 && (g - mid).abs() >= 0.75
                                && (mid - home).abs() <= 0.5
                                && (g - home).abs() > (mid - home).abs() + 0.20
                                && (midi[k] - mid).abs() < (midi[k] - g).abs() {
                                goal = Some(mid);
                            }
                        }
                    }
                    goal
                }).collect();
                if let Some(line) = line {
                    // By what is known of the line, if its notes agree on it.
                    let middle = (sung[index].0 + sung[index].1) / 2.0;
                    let known = song.as_ref().filter(|_| line.spread <= STEADY).map(|song| song.note_at(middle, home)).map(|note| if (note - home).abs() <= NEARLY { note } else { home });
                    fill_goals(&mut goals, &midi[from..to], known);
                }
                steady_goals(&mut goals, &midi[from..to], in_reach);
                level_goals(&goals)
            }
            _ => Vec::new(),
        };
        let mut lift = 0.0f32;
        let mut corrected = false;
        for k in from..to {
            if bypass {
                break;
            }
            if midi[k] <= 0.0 {
                continue;
            }
            // Where the pitch sits once vibrato is averaged out: the
            // mean over about one vibrato cycle, within this note.
            // A frame the tracker put an octave away counts at the note's
            // own octave: a few of them would otherwise drag the mean, and
            // with it the whole note, by several semitones.
            let (sum, count) = midi[k.saturating_sub(VIBRATO).max(from)..(k + VIBRATO + 1).min(to)].iter().filter(|m| **m > 0.0).fold((0.0f32, 0usize), |(sum, count), m| (sum + m - 12.0 * ((m - centre) / 12.0).round(), count + 1));
            let slow = sum / count as f32;
            flatten[k] = (slow - midi[k]) * (1.0 - vibrato) * vibrato_strength;
            if let Some(pitch) = edit.and_then(|e| e.pitch) {
                // Placed by hand: the whole note moves there, however
                // far; drift within it is evened out as usual.
                wanted[k] = (pitch - centre) + (centre - slow) * strength;
                lift += pitch - centre;
                corrected = true;
                continue;
            }
            let goal = match target {
                Target::Shift(semitones) => {
                    wanted[k] = *semitones;
                    flatten[k] = 0.0;
                    lift += *semitones;
                    corrected = true;
                    continue;
                }
                _ if aims[index].is_some() => aims[index].map(|a| a.midi),
                _ => guided.get(k - from).copied().flatten(),
            };
            // Left where it is: no target here, or too far from it. Its
            // vibrato is only touched when the note has its own setting.
            let Some(goal) = goal.filter(|g| in_reach(*g)) else {
                if goal.is_some() {
                    report.skipped_secs += HOP_SECS;
                }
                if let Some(motion) = &mut guide_motion {
                    // A manual drift setting can still level an unguided note.
                    if edit.and_then(|e| e.drift).is_none() {
                        motion[k] = None;
                    }
                }
                if vibrato_strength < 1.0 || own_vibrato.is_none() {
                    flatten[k] = 0.0;
                }
                continue;
            };
            let whole = whole(goal - centre);
            if let Some(motion) = &mut guide_motion {
                motion[k] = Some((goal - centre) * strength + whole);
            }
            wanted[k] = (goal - slow) * strength + whole;
            lift += (goal - centre) * strength + whole;
            corrected = true;
        }
        let flattened = !bypass && !matches!(target, Target::Shift(_)) && (corrected || own_vibrato.is_some());
        shapes.push(Shaping {
            bypass,
            // At strength 0 a note has a target but is not moved to it.
            touched: edit.is_some() || (corrected && (strength > 0.0 || matches!(target, Target::Shift(_)))),
            keep: if flattened { (1.0 - (1.0 - vibrato) * vibrato_strength).clamp(0.0, 1.0) } else { 1.0 },
            drift: if bypass { 0.0 } else { edit.and_then(|e| e.drift).unwrap_or(if corrected { opts.drift } else { 0.0 }).clamp(0.0, 1.0) },
            glide_ms: edit.and_then(|e| e.glide_ms),
        });
        notes.push(Note {
            start_secs: begins,
            end_secs: track.offset_secs + to as f64 * HOP_SECS,
            sung: centre,
            // Where the middle of the note ends up.
            placed: centre + lift / voiced as f32,
            edited: edit.is_some(),
            glide_ms: None,
            drift: shape::wander(&midi[from..to], HOP_SECS),
            heard_start_secs: heard[notes.len()].0,
            heard_end_secs: heard[notes.len()].1,
        });
    }
    // Retune time: average the correction over a sliding window so it
    // glides instead of stepping; within a note and what is sung of it
    // without a break (from one note into the next is the glide's, below).
    let half = ((opts.retune_ms as f64 / 1000.0 / HOP_SECS) / 2.0).round() as usize;
    for (shaping, &(from, to)) in shapes.iter().zip(&segments) {
        let mut drift_input = if shaping.drift > 0.0 { vec![0.0; to - from] } else { Vec::new() };
        let mut a = from;
        while a < to {
            if midi[a] <= 0.0 {
                a += 1;
                continue;
            }
            let mut b = a;
            while b < to && midi[b] > 0.0 {
                b += 1;
            }
            for k in a..b {
                let span = k.saturating_sub(half).max(a)..(k + half + 1).min(b);
                let window = &wanted[span.clone()];
                shift[k] = flatten[k]
                    + if matches!(target, Target::Shift(_)) || half == 0 {
                        wanted[k]
                    } else {
                        window.iter().sum::<f32>() / window.len() as f32
                    };
                if !drift_input.is_empty() {
                    // Subtract only the guide component with exactly the same
                    // strength and retune window as the correction. Otherwise
                    // drift flattens intentional slides and bends gaps to pitch.
                    let mut residual = midi[k] + shift[k];
                    if let Some(motion) = &guide_motion {
                        if motion[k].is_none() {
                            continue;
                        }
                        residual -= motion[span].iter().flatten().sum::<f32>() / window.len() as f32;
                    }
                    drift_input[k - from] = residual;
                }
            }
            a = b;
        }
        if drift_input.is_empty() {
            continue;
        }
        for (k, s) in shape::drift_shift(&drift_input, HOP_SECS, shaping.drift).into_iter().enumerate() {
            shift[from + k] += s;
        }
    }
    // From one note into the next where they are sung without a break: the
    // singer's own way, fitted between where the two are put now, or a
    // glide set by hand.
    let mut heard: Vec<f32> = midi.iter().zip(&shift).map(|(m, s)| if *m > 0.0 { m + s } else { 0.0 }).collect();
    let retune_secs = (opts.retune_ms.max(0.0) as f64 / 1000.0).min(shape::MAX_GLIDE_SECS);
    for j in 1..segments.len() {
        let ((a0, a1), (b0, b1)) = (segments[j - 1], segments[j]);
        if a1 != b0 || midi[a1 - 1] <= 0.0 || midi[b0] <= 0.0 {
            continue;
        }
        // The glide may take the second half of the one note and the first
        // half of the other, as far as they are sung without a break.
        let lo = (a0..a1).rev().take_while(|k| *k >= a0 + (a1 - a0) / 2 && midi[*k] > 0.0).last().unwrap_or(a1 - 1);
        let hi = (b0..b1).take_while(|k| *k <= b0 + (b1 - b0) / 2 && midi[*k] > 0.0).last().map_or(b0 + 1, |k| k + 1);
        let moved = shape::sung_glide(&midi, b0, notes[j - 1].sung, notes[j].sung, (lo, hi), HOP_SECS);
        let (before, this) = (&shapes[j - 1], &shapes[j]);
        let automatic = match moved {
            Some((_, secs)) => this.keep as f64 * secs + (1.0 - this.keep as f64) * retune_secs,
            None => retune_secs,
        };
        notes[j].glide_ms = Some((automatic * 1000.0) as f32);
        // Two notes left exactly as sung keep the way between them, and so
        // do two that nothing is done to.
        if (this.bypass && before.bypass) || (this.glide_ms.is_none() && !before.touched && !this.touched) {
            continue;
        }
        // A note left exactly as sung is not touched by the glide either:
        // it happens all within the other note, so nothing steps.
        let (lo, hi) = if before.bypass {
            (a1 - 1, hi)
        } else if this.bypass {
            (lo, b0 + 1)
        } else {
            (lo, hi)
        };
        let glide = match this.glide_ms.filter(|_| !this.bypass) {
            Some(ms) => shape::Glide::Timed(ms.max(0.0) as f64 / 1000.0),
            None => shape::Glide::AsSung { keep: this.keep, secs: retune_secs },
        };
        shape::glide_between(&mut heard, &midi, b0, moved, glide, (lo, hi), HOP_SECS);
    }
    for k in 0..n {
        if midi[k] > 0.0 && heard[k] != midi[k] + shift[k] {
            shift[k] = heard[k] - midi[k];
        }
    }

    let voiced = midi.iter().filter(|m| **m > 0.0).count();
    let moved: Vec<f32> = shift.iter().zip(&midi).filter(|(s, m)| **m > 0.0 && s.abs() > 0.02).map(|(s, _)| s.abs() * 100.0).collect();
    report.voiced_secs = voiced as f64 * HOP_SECS;
    report.corrected_secs = moved.len() as f64 * HOP_SECS;
    report.mean_correction_cents = if moved.is_empty() { 0.0 } else { moved.iter().sum::<f32>() / moved.len() as f32 };
    report.max_correction_cents = moved.iter().copied().fold(0.0, f32::max);
    report.unvoiced_secs = unvoiced.iter().fold(0.0, |sum, (a, b)| sum + b - a);
    // Level changes ease in and out over about 30 ms instead of stepping.
    if gain.iter().any(|g| *g != 1.0) {
        let stepped = gain.clone();
        for (i, g) in gain.iter_mut().enumerate() {
            let near = &stepped[i.saturating_sub(1)..(i + 2).min(n)];
            *g = near.iter().sum::<f32>() / near.len() as f32;
        }
    }
    Plan { hop_secs: HOP_SECS, offset_secs: track.offset_secs, midi, shift, formant, gain, notes, unvoiced, protects: opts.protect_unvoiced, timing }
}

/// What one note asks of the pitch line besides its own correction.
struct Shaping {
    /// Left exactly as sung.
    bypass: bool,
    /// The correction or an edit does something to it.
    touched: bool,
    /// How much of the singer's own movement it keeps (see
    /// [`shape::Glide::AsSung`]).
    keep: f32,
    /// Slow drift to take out, 0 to 1.
    drift: f32,
    /// Its glide in, set by hand.
    glide_ms: Option<f32>,
}

/// Correct the pitch of a mono vocal recording. The result has exactly the
/// input's length.
pub fn tune(samples: &[f32], rate: u32, target: Target, opts: &TuneOptions) -> Result<(Vec<f32>, TuneReport)> {
    tune_notes(samples, rate, target, opts, &[]).map(|(tuned, report, _)| (tuned, report))
}

/// The notes of a recording and where the correction would put each,
/// without making any sound.
pub fn find_notes(samples: &[f32], rate: u32, target: Target, opts: &TuneOptions, edits: &[NoteEdit]) -> Result<Vec<Note>> {
    analyse(samples, rate, target, opts, edits).map(|(notes, _)| notes)
}

/// [`find_notes`], and the unvoiced spans the correction leaves as they
/// are (seconds from the first sample; none when that protection is off).
pub fn analyse(samples: &[f32], rate: u32, target: Target, opts: &TuneOptions, edits: &[NoteEdit]) -> Result<(Vec<Note>, unvoiced::Spans)> {
    let Some(heard) = Heard::of(samples, rate)? else { return Ok((Vec::new(), Vec::new())) };
    Ok(analyse_heard(&heard, target, opts, edits))
}

fn analyse_heard(heard: &Heard, target: Target, opts: &TuneOptions, edits: &[NoteEdit]) -> (Vec<Note>, unvoiced::Spans) {
    let plan = plan(heard, &target, opts, edits, &mut TuneReport::default());
    let unvoiced = plan.heard_unvoiced();
    (plan.notes, unvoiced)
}

/// [`tune`] with changes made by hand to single notes; also returns the
/// notes that were found.
pub fn tune_notes(samples: &[f32], rate: u32, target: Target, opts: &TuneOptions, edits: &[NoteEdit]) -> Result<(Vec<f32>, TuneReport, Vec<Note>)> {
    correct(samples, rate, target, opts, edits).map(|c| (Arc::unwrap_or_clone(c.audio), c.report, c.notes))
}

/// Everything one pass of the correction gives.
#[derive(Clone, Debug)]
pub struct Corrected {
    /// Exactly as long as the input.
    pub audio: Arc<Vec<f32>>,
    pub report: TuneReport,
    pub notes: Vec<Note>,
    /// Unvoiced spans left as they were (seconds from the first sample).
    pub unvoiced: Vec<(f64, f64)>,
    /// What it was made from, so that the next correction can use the parts
    /// that stay the same again (see [`Recording`]).
    made: Option<render::Made>,
}

impl Corrected {
    /// Too short to find a note in: as it is.
    fn unchanged(samples: &[f32]) -> Self {
        Corrected { audio: Arc::new(samples.to_vec()), report: TuneReport::default(), notes: Vec::new(), unvoiced: Vec::new(), made: None }
    }
}

/// [`tune_notes`], with the unvoiced spans that were left alone (where they
/// are heard).
pub fn correct(samples: &[f32], rate: u32, target: Target, opts: &TuneOptions, edits: &[NoteEdit]) -> Result<Corrected> {
    Ok(match Heard::of(samples, rate)? {
        Some(heard) => correct_heard(samples, rate, &heard, target, opts, edits, None),
        None => Corrected::unchanged(samples),
    })
}

/// [`correct`] of a take already listened to. `before`, an earlier
/// correction of the same take, only saves work: the result is the same
/// without it.
fn correct_heard(samples: &[f32], rate: u32, heard: &Heard, target: Target, opts: &TuneOptions, edits: &[NoteEdit], before: Option<&Corrected>) -> Corrected {
    let mut report = TuneReport::default();
    let mut plan = plan(heard, &target, opts, edits, &mut report);
    let notes = std::mem::take(&mut plan.notes);
    let unvoiced = plan.heard_unvoiced();
    // The voice goes on past the end of a note: so does its correction.
    for &(frame, midi, note) in heard.held(samples, rate, plan.protects) {
        if plan.shift[note] != 0.0 || plan.formant[note] != 0.0 {
            (plan.midi[frame], plan.shift[frame], plan.formant[frame]) = (midi, plan.shift[note], plan.formant[note]);
        }
    }
    let edited: Vec<(f64, f64)> = notes.iter().filter(|n| n.edited).map(|n| (n.start_secs, n.end_secs)).collect();
    let (audio, made) = render::render(samples, rate, heard, plan, &edited, matches!(target, Target::Shift(_)), before);
    Corrected { audio: Arc::new(audio), report, notes, unvoiced, made: Some(made) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::pitch_marks;
    use ams_dsp::pitch::{hz_to_midi, midi_to_hz, track_pitch};
    use std::f32::consts::TAU;

    const RATE: u32 = 44_100;

    /// A voice-like tone: harmonics shaped by a fixed formant, so that pitch
    /// and timbre can be told apart. `midi_at` gives the pitch over time.
    fn voice(secs: f32, midi_at: impl Fn(f32) -> f32, formant_hz: f32) -> Vec<f32> {
        let n = (RATE as f32 * secs) as usize;
        let mut phase = 0.0f32;
        (0..n)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let f0 = midi_to_hz(midi_at(t));
                phase = (phase + TAU * f0 / RATE as f32) % TAU;
                let mut s = 0.0;
                for h in 1..=14 {
                    let gain = 1.0 / (1.0 + ((h as f32 * f0 - formant_hz) / 220.0).powi(2)) + 0.03;
                    s += gain * (h as f32 * phase).sin();
                }
                let edge = (i.min(n - i) as f32 / (RATE as f32 * 0.03)).min(1.0);
                0.2 * edge * s
            })
            .collect()
    }

    fn median_midi(x: &[f32]) -> f32 {
        let track = track_pitch(x, RATE, HOP_SECS).unwrap();
        let mut v: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
        assert!(v.len() > 20, "expected a pitched signal");
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Frequency of the strongest harmonic: where the formant sits.
    fn strongest_partial_hz(x: &[f32], f0: f32) -> f32 {
        let mid = &x[x.len() / 4..x.len() * 3 / 4];
        (1..=14)
            .map(|h| {
                let f = h as f32 * f0;
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for (i, s) in mid.iter().enumerate() {
                    let a = (TAU * f * i as f32 / RATE as f32) as f64;
                    re += *s as f64 * a.cos();
                    im += *s as f64 * a.sin();
                }
                (f, re * re + im * im)
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0
    }

    #[test]
    fn zero_strength_and_in_tune_singing_are_left_untouched() {
        let x = voice(1.0, |_| 57.0, 800.0);
        let (out, report) = tune(&x, RATE, Target::Chromatic, &TuneOptions { strength: 0.0, ..TuneOptions::natural() }).unwrap();
        assert_eq!(out, x);
        assert_eq!(report.corrected_secs, 0.0);
        // Already on the note: the correction is a fraction of a cent, so
        // the audio must be (nearly) the input.
        let (out, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions::studio()).unwrap();
        let err = out.iter().zip(&x).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 0.02, "in-tune input changed by up to {err}");
    }

    #[test]
    fn a_flat_note_is_moved_onto_the_note_without_changing_length_or_level() {
        for (sung, expect) in [(56.6f32, 57.0f32), (60.35, 60.0), (64.55, 65.0), (71.6, 72.0)] {
            let x = voice(1.2, |_| sung, 900.0);
            let (out, report) = tune(&x, RATE, Target::Chromatic, &TuneOptions::studio()).unwrap();
            assert_eq!(out.len(), x.len());
            let got = median_midi(&out);
            assert!((got - expect).abs() < 0.08, "sung {sung}: corrected to {got:.3}, wanted {expect}");
            let level = 20.0 * (rms(&out) / rms(&x)).log10();
            assert!(level.abs() < 1.5, "level changed by {level:.2} dB");
            assert!((report.mean_correction_cents - (expect - sung).abs() * 100.0).abs() < 8.0, "{report:?}");
            assert!(report.voiced_secs > 1.0 && report.corrected_secs > 0.9);
        }
    }

    #[test]
    fn natural_mode_keeps_vibrato_and_electronic_mode_flattens_it() {
        // 40 cents flat of C4 with +/-35 cents of vibrato.
        let x = voice(2.0, |t| 59.6 + 0.35 * (TAU * 5.5 * t).sin(), 800.0);
        let extent = |x: &[f32]| {
            let track = track_pitch(x, RATE, HOP_SECS).unwrap();
            let v: Vec<f32> = track.midi[20..track.len() - 20].iter().copied().filter(|m| *m > 0.0).collect();
            let (lo, hi) = v.iter().fold((f32::MAX, f32::MIN), |(l, h), m| (l.min(*m), h.max(*m)));
            hi - lo
        };
        let before = extent(&x);
        assert!((before - 0.7).abs() < 0.1, "test signal vibrato {before}");

        let (natural, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions { strength: 1.0, ..TuneOptions::natural() }).unwrap();
        assert!((median_midi(&natural) - 60.0).abs() < 0.08, "centre {}", median_midi(&natural));
        assert!(extent(&natural) > 0.75 * before, "vibrato {} of {before}", extent(&natural));

        let (hard, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions::electronic()).unwrap();
        assert!((median_midi(&hard) - 60.0).abs() < 0.08);
        assert!(extent(&hard) < 0.35 * before, "hard tune left vibrato {} of {before}", extent(&hard));
    }

    #[test]
    fn vibrato_is_its_own_control() {
        let x = voice(2.0, |t| 59.6 + 0.35 * (TAU * 5.5 * t).sin(), 800.0);
        let extent = |x: &[f32]| {
            let track = track_pitch(x, RATE, HOP_SECS).unwrap();
            let v: Vec<f32> = track.midi[20..track.len() - 20].iter().copied().filter(|m| *m > 0.0).collect();
            let (lo, hi) = v.iter().fold((f32::MAX, f32::MIN), |(l, h), m| (l.min(*m), h.max(*m)));
            hi - lo
        };
        let before = extent(&x);
        // Slow retune but no vibrato: steady and on the note, no hard jumps.
        let steady = TuneOptions { vibrato: 0.0, ..TuneOptions::studio() };
        let (out, _) = tune(&x, RATE, Target::Chromatic, &steady).unwrap();
        assert!((median_midi(&out) - 60.0).abs() < 0.08);
        assert!(extent(&out) < 0.4 * before, "vibrato {} of {before}", extent(&out));
        // Deepened by half.
        let deep = TuneOptions { vibrato: 1.5, ..TuneOptions::studio() };
        let (out, _) = tune(&x, RATE, Target::Chromatic, &deep).unwrap();
        assert!(extent(&out) > 1.3 * before, "vibrato {} of {before}", extent(&out));
    }

    #[test]
    fn scale_target_uses_only_the_notes_of_the_key() {
        let c_major = Scale { root: 0, kind: ScaleKind::Major };
        // 40 cents above C sharp: C sharp is not in C major, D is nearer
        // than C.
        let x = voice(1.2, |_| 61.4, 900.0);
        let (out, _) = tune(&x, RATE, Target::Scale(c_major), &TuneOptions::studio()).unwrap();
        assert!((median_midi(&out) - 62.0).abs() < 0.08, "{}", median_midi(&out));
        // In D major C sharp is a scale note.
        let (out, _) = tune(&x, RATE, Target::Scale(c_major.shifted(2)), &TuneOptions::studio()).unwrap();
        assert!((median_midi(&out) - 61.0).abs() < 0.08, "{}", median_midi(&out));
        assert_eq!(c_major.nearest(65.6), 65.0);
        assert_eq!(Scale { root: 9, kind: ScaleKind::Minor }.nearest(56.4), 57.0, "G sharp is not in A natural minor");
        assert_eq!(Scale { root: 0, kind: ScaleKind::Pentatonic }.nearest(65.2), 64.0, "no F in the pentatonic scale");
    }

    #[test]
    fn the_key_of_a_melody_is_found() {
        // A tune in D major, a few seconds of each note, tonic-heavy.
        let notes = [62, 64, 66, 67, 69, 71, 73, 74, 69, 66, 62, 62, 69, 74, 66, 64, 62];
        let mut midi = Vec::new();
        for n in notes {
            midi.extend(std::iter::repeat(n as f32).take(40));
            midi.extend(std::iter::repeat(0.0).take(5));
        }
        let len = midi.len();
        let track = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, midi, confidence: vec![1.0; len] };
        let (scale, fit) = estimate_scale(&track).unwrap();
        assert_eq!(scale, Scale { root: 2, kind: ScaleKind::Major }, "fit {fit}");
        assert!(fit > 0.6);
        let short = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, midi: vec![62.0; 100], confidence: vec![1.0; 100] };
        assert!(estimate_scale(&short).is_none());
    }

    #[test]
    fn psola_preserves_steady_harmonics_without_grain_clock_jitter() {
        let mut worst = 0.0f32;
        // A3 has exactly 11 cycles per 2205 samples at 44.1 kHz.
        for pitch in [56.58, 56.75, 57.19, 57.41] {
            let x = voice(1.5, |_| pitch, 1380.);
            let (y, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions::studio()).unwrap();
            let y = &y[RATE as usize / 4..RATE as usize * 5 / 4];
            let diff: Vec<_> = y.iter().zip(&y[2205..]).map(|(a, b)| a - b).collect();
            let jitter = rms(&diff) / rms(y);
            println!("PSOLA {pitch} cycle {:.5} peak {:.5} rms {:.5}", jitter,
                diff.iter().copied().map(f32::abs).fold(0., f32::max), rms(y));
            worst = worst.max(jitter);
        }
        assert!(worst < 0.03, "{worst}");
    }

    #[test]
    fn strength_zero_leaves_a_slide_that_overshoots_alone() {
        // Up a semitone without a break, shooting past the second note by
        // more than the step itself.
        let slide = |t: f32| 60.0 + 2.5 * ((t - 0.6) / 0.04).clamp(0.0, 1.0) - 1.5 * ((t - 0.64) / 0.04).clamp(0.0, 1.0);
        let x = voice(1.2, slide, 900.0);
        let off = TuneOptions { strength: 0.0, ..TuneOptions::natural() };
        let notes = find_notes(&x, RATE, Target::Chromatic, &off, &[]).unwrap();
        assert!(notes.len() >= 2 && notes[1].start_secs - notes[0].end_secs < 1e-6, "{notes:?}");
        assert!(tune(&x, RATE, Target::Chromatic, &off).unwrap().0 == x, "changed although nothing was asked");
    }

    #[test]
    fn the_air_of_a_breathy_voice_keeps_its_level() {
        let mut x = voice(1.5, |_| 57.0, 900.0);
        let (mut seed, mut last) = (21u32, 0.0f32);
        for s in &mut x {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let white = seed as f32 / u32::MAX as f32 - 0.5;
            // Two samples together: less and less up to the highest
            // frequencies, as breath is.
            *s += 0.02 * (white + last);
            last = white;
        }
        let middle = RATE as usize / 4..RATE as usize * 5 / 4;
        let level = |x: &[f32]| 20.0 * rms(&grains::air(x, 0..x.len(), RATE)[middle.clone()]).log10();
        for shift in [0.3, 2.0, -2.0] {
            let (y, report) = tune(&x, RATE, Target::Shift(shift), &TuneOptions::studio()).unwrap();
            assert!(report.unvoiced_secs < 0.05, "all of it is voice: {report:?}");
            let change = level(&y) - level(&x);
            assert!(change.abs() < 0.6, "{shift:+} semitones changed the air by {change:.2} dB");
        }
    }

    #[test]
    fn a_clean_voice_moved_up_does_not_get_brighter() {
        // Nothing but harmonics up to the highest frequencies: no air to
        // put back. Against the same voice sung higher.
        let clean = |midi: f32| -> Vec<f32> {
            let f0 = midi_to_hz(midi);
            (0..RATE as usize)
                .map(|i| {
                    let cycle = (i as f64 * f0 as f64 / RATE as f64).fract() as f32;
                    (1..).map(|h| h as f32).take_while(|h| h * f0 < 15_000.0).map(|h| 0.2 / (1.0 + (h * f0 / 1_500.0).powi(2)) * (h * cycle * TAU).sin()).sum::<f32>()
                })
                .collect()
        };
        let middle = RATE as usize / 4..RATE as usize * 3 / 4;
        let level = |x: &[f32]| 20.0 * rms(&grains::air(x, 0..x.len(), RATE)[middle.clone()]).log10();
        for sung in [45.0, 52.0, 60.0] {
            let x = clean(sung);
            for shift in [4.0, 7.0] {
                let (y, _) = tune(&x, RATE, Target::Shift(shift), &TuneOptions::studio()).unwrap();
                let off = level(&y) - level(&clean(sung + shift));
                assert!(off.abs() < 0.8, "{sung} moved up {shift}: {off:+.2} dB above 5 kHz against the same voice sung there");
            }
        }
    }

    #[test]
    fn a_voice_riding_on_an_offset_is_corrected_the_same() {
        // The offset is as strong as the voice's upper half: every sample
        // is positive, and all of the wave looks alike.
        let x = voice(1.2, |t| 50.0 + 0.3 * (TAU * 5.0 * t).sin(), 900.0);
        let peak = x.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let plan_of = |x: &[f32]| plan(&Heard::of(x, RATE).unwrap().unwrap(), &Target::Shift(7.0), &TuneOptions::studio(), &[], &mut TuneReport::default());
        let (marks, _) = pitch_marks(&x, RATE, &plan_of(&x), 0, x.len());
        for offset in [peak, -peak] {
            let riding: Vec<f32> = x.iter().map(|s| s + offset).collect();
            let heard = Heard::of(&riding, RATE).unwrap().unwrap();
            let (found, _) = pitch_marks(heard.centred.as_deref().expect("an offset this large counts"), RATE, &plan_of(&riding), 0, x.len());
            let moved = marks.iter().zip(&found).filter(|(a, b)| a.abs_diff(**b) > 2).count();
            assert!(marks.len() == found.len() && moved == 0, "{offset:+.2}: {moved} of {} cycles marked elsewhere", marks.len());
            let (y, _) = tune(&riding, RATE, Target::Shift(7.0), &TuneOptions::studio()).unwrap();
            assert!((median_midi(&y.iter().map(|s| s - offset).collect::<Vec<_>>()) - 57.0).abs() < 0.05);
        }
    }

    #[test]
    fn the_quiet_end_of_a_note_is_moved_with_it() {
        // A held note that drops to a murmur, too quiet for the pitch
        // tracker next to it, but the same voice at the same pitch.
        let mut x = voice(1.2, |_| 57.0, 900.0);
        let quiet = RATE as usize..RATE as usize * 11 / 10;
        for (i, s) in x.iter_mut().enumerate().skip(quiet.start) {
            *s *= 1.0 - 0.988 * ((i - quiet.start) as f32 / 400.0).min(1.0);
        }
        let end = find_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap()[0].end_secs;
        assert!(end < 1.04, "the note as found ends before the murmur: {end}");
        let (y, _) = tune(&x, RATE, Target::Shift(2.0), &TuneOptions::studio()).unwrap();
        let murmur: Vec<f32> = y[quiet.start + 1000..quiet.end].iter().map(|s| s * 80.0).collect();
        let mut heard: Vec<f32> = track_pitch(&murmur, RATE, HOP_SECS).unwrap().midi.into_iter().filter(|m| *m > 0.0).collect();
        heard.sort_by(f32::total_cmp);
        assert!(!heard.is_empty() && (heard[heard.len() / 2] - 59.0).abs() < 0.15, "{heard:?}");
    }

    #[test]
    fn marks_follow_the_loud_part_of_the_cycle_when_it_moves() {
        // One bump in each cycle dies away while another, a fifth of a
        // cycle later, takes over: the marks go over to it.
        let period = RATE as f32 / midi_to_hz(57.0);
        let x: Vec<f32> = (0..RATE as usize)
            .map(|i| {
                let (along, at) = (i as f32 / RATE as f32, (i as f32 / period).fract());
                let bump = |centre: f32| (-((at - centre) / 0.05).powi(2)).exp();
                0.3 * ((1.0 - 0.8 * along) * bump(0.4) + (0.2 + 0.8 * along) * bump(0.6)) - 0.05
            })
            .collect();
        let plan = plan(&Heard::of(&x, RATE).unwrap().unwrap(), &Target::Shift(1.0), &TuneOptions::studio(), &[], &mut TuneReport::default());
        let (marks, pitched) = pitch_marks(&x, RATE, &plan, 0, x.len());
        let half = (period / 2.0) as usize;
        let lowest = (0..marks.len()).filter(|k| pitched[*k] && marks[*k] > half && marks[*k] + half < x.len())
            .map(|k| (x[marks[k]] + 0.05) / (x[marks[k] - half..marks[k] + half].iter().copied().fold(0.0f32, f32::max) + 0.05))
            .fold(1.0f32, f32::min);
        assert!(lowest > 0.75, "a mark on a peak only {lowest:.2} as high as the highest");
    }

    #[test]
    fn two_peaks_taking_turns_in_a_cycle_do_not_move_the_marks() {
        // Two bumps a fifth of a cycle apart, now the one a little higher,
        // now the other.
        let period = RATE as f32 / midi_to_hz(57.0);
        let x: Vec<f32> = (0..RATE as usize)
            .map(|i| {
                let cycle = (i as f32 / period).floor();
                let at = i as f32 / period - cycle;
                let turn = 0.08 * (TAU * cycle / 7.0).sin();
                let bump = |centre: f32| (-((at - centre) / 0.05).powi(2)).exp();
                0.3 * ((1.0 + turn) * bump(0.4) + (1.0 - turn) * bump(0.6)) - 0.05
            })
            .collect();
        let plan = plan(&Heard::of(&x, RATE).unwrap().unwrap(), &Target::Shift(1.0), &TuneOptions::studio(), &[], &mut TuneReport::default());
        let (marks, pitched) = pitch_marks(&x, RATE, &plan, 0, x.len());
        let steps: Vec<f32> = (1..marks.len()).filter(|k| pitched[k - 1] && pitched[*k]).map(|k| (marks[k] - marks[k - 1]) as f32).collect();
        let steps = &steps[4..steps.len() - 4];
        let worst = steps.iter().map(|s| (s - period).abs()).fold(0.0f32, f32::max);
        assert!(steps.len() > 150 && worst < 3.0, "{} cycles of {period:.1} samples, one off by {worst:.1}", steps.len());
    }

    #[test]
    fn timbre_stays_put_when_pitch_moves() {
        // Formant at 1000 Hz; raise the pitch three semitones.
        let f0 = midi_to_hz(55.0);
        let x = voice(1.0, |_| 55.0, 1000.0);
        let (out, _) = tune(&x, RATE, Target::Shift(3.0), &TuneOptions::studio()).unwrap();
        assert!((median_midi(&out) - 58.0).abs() < 0.08, "{}", median_midi(&out));
        let before = strongest_partial_hz(&x, f0);
        let after = strongest_partial_hz(&out, midi_to_hz(58.0));
        // Plain resampling would move the formant up by 19 % (to ~1190 Hz).
        assert!((before - 1000.0).abs() < f0, "test signal formant at {before}");
        assert!((after - 1000.0).abs() < midi_to_hz(58.0), "formant moved to {after} Hz");
    }

    #[test]
    fn breaths_and_silence_pass_through_exactly() {
        let mut seed = 9u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            0.05 * (seed as f32 / u32::MAX as f32 - 0.5)
        };
        let mut x: Vec<f32> = (0..RATE as usize / 2).map(|_| noise()).collect();
        x.extend(voice(1.0, |_| 61.6, 800.0));
        x.extend(std::iter::repeat(0.0).take(RATE as usize / 2));
        x.extend((0..RATE as usize / 2).map(|_| noise()));
        let (out, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions::studio()).unwrap();
        assert_eq!(out.len(), x.len());
        // Well inside the noise and the silence nothing may change.
        let quarter = RATE as usize / 4;
        let worst = |range: std::ops::Range<usize>| out[range.clone()].iter().zip(&x[range]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst(1000..quarter) < 1e-6, "leading breath changed by {}", worst(1000..quarter));
        let silence = RATE as usize / 2 + RATE as usize + quarter / 2;
        assert!(worst(silence..silence + quarter) < 1e-6, "silence changed by {}", worst(silence..silence + quarter));
        let tail = x.len() - quarter;
        assert!(worst(tail..x.len() - 1000) < 1e-6, "trailing breath changed by {}", worst(tail..x.len() - 1000));
        // And the note between them was corrected.
        let note = &out[RATE as usize / 2 + 4000..RATE as usize / 2 + RATE as usize - 4000];
        assert!((median_midi(note) - 62.0).abs() < 0.08);
    }

    #[test]
    fn short_neighbour_notes_do_not_bend_a_held_vowel() {
        let x = voice(1.5, |_| 61.75, 800.0);
        // Original changes 70 ms earlier at the tail and later at the attack.
        let midi = (0..200).map(|i| if i < 7 || i >= 143 { 61. } else { 62. }).collect();
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi, confidence: vec![1.;200] };
        let target = Target::Reference { melody: &melody, offset_secs: 0., key_shift: 0. };
        let (_, report) = tune(&x, RATE, target, &TuneOptions::studio()).unwrap();
        println!("edge correction {:.2} ct", report.max_correction_cents);
        assert!(report.corrected_secs > 1.2 && report.max_correction_cents < 45.);
    }

    /// How far the pitch of `x` swings around its own slow movement, as the
    /// mean distance in cents (vibrato depth, more or less).
    fn swing_cents(x: &[f32]) -> f32 {
        let track = track_pitch(x, RATE, HOP_SECS).unwrap();
        let m: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
        let m = &m[15..m.len() - 15];
        let mut total = 0.0;
        for i in 10..m.len() - 10 {
            let slow = m[i - 10..=i + 10].iter().sum::<f32>() / 21.0;
            total += (m[i] - slow).abs();
        }
        total / (m.len() - 20) as f32 * 100.0
    }

    #[test]
    fn the_guide_singers_vibrato_is_not_added_to_the_singers_own() {
        // A held note 40 cents flat with the singer's own vibrato.
        let x = voice(2.0, |t| 61.6 + 0.35 * (TAU * 5.2 * t).sin(), 800.0);
        let render = |depth: f32| {
            // The guide holds D4, with its own vibrato at another rate.
            let midi = (0..260).map(|k| 62.0 + depth * (TAU * 6.1 * k as f32 * 0.01).sin()).collect();
            let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi, confidence: vec![1.; 260] };
            let target = Target::Reference { melody: &melody, offset_secs: 0., key_shift: 0. };
            tune(&x, RATE, target, &TuneOptions::studio()).unwrap().0
        };
        let (still, moving) = (render(0.0), render(0.4));
        println!("swing: sung {:.1} ct, steady guide {:.1} ct, guide with vibrato {:.1} ct", swing_cents(&x), swing_cents(&still), swing_cents(&moving));
        // The note lands on the guide either way,
        assert!((median_midi(&moving) - 62.0).abs() < 0.08, "{}", median_midi(&moving));
        // and it swings no more than it does with a guide that holds still
        // (the guide's own smoothing already keeps its vibrato out).
        assert!(swing_cents(&moving) < swing_cents(&still) + 4.0);
    }

    #[test]
    fn short_holes_and_an_early_next_note_in_the_guide_leave_a_held_note_whole() {
        let x = voice(2.0, |_| 61.6, 800.0);
        let render = |guide: &dyn Fn(usize) -> f32| {
            let midi = (0..260).map(guide).collect();
            let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi, confidence: vec![1.; 260] };
            let target = Target::Reference { melody: &melody, offset_secs: 0., key_shift: 0. };
            tune(&x, RATE, target, &TuneOptions { max_correction: 3.0, ..TuneOptions::studio() }).unwrap().0
        };
        let whole = render(&|_| 62.0);
        // 120 ms holes every 400 ms: the pitch used to fall back in each.
        let holes = render(&|k| if k % 40 >= 28 { 0.0 } else { 62.0 });
        // The guide goes to E4 130 ms before the singer leaves the note.
        let early = render(&|k| if k >= 187 { 64.0 } else { 62.0 });
        for (name, y) in [("holes", &holes), ("early", &early)] {
            let worst = (4..32).map(|k| (sung_in(y, k as f32 * 0.05, k as f32 * 0.05 + 0.3) - 62.0).abs()).fold(0.0f32, f32::max);
            println!("{name}: furthest from the note {:.1} ct", worst * 100.0);
            assert!(worst < 0.10, "{name}: {worst}");
        }
        assert!((sung_in(&early, 1.65, 1.95) - sung_in(&whole, 1.65, 1.95)).abs() < 0.10);
    }

    #[test]
    fn octave_flips_cannot_promote_a_lone_wrong_note_to_the_median() {
        let x = voice(1.5, |_| 61.55, 800.);
        let render = |midi:Vec<f32>| {
            let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi, confidence: vec![1.;200] };
            let target = Target::Reference { melody: &melody, offset_secs: 0., key_shift: -2. };
            tune(&x, RATE, target, &TuneOptions::studio()).unwrap()
        };
        // Same E in either octave, transposed to D. Only one of every nine
        // estimates contradicts it. Sorting raw MIDI would pick that lone F.
        let (clean, _) = render(vec![64.;200]);
        let mut unstable = vec![64.;200];
        for (i,m) in unstable[35..115].iter_mut().enumerate() {
            *m = [64.,64.,64.,64.,65.,76.,76.,76.,76.][i%9];
        }
        // The same note on both sides of a short gap is still a match.
        unstable[123..125].fill(0.);
        unstable[125..135].fill(76.);
        let (heard, report) = render(unstable);
        let middle = RATE as usize/2..RATE as usize;
        let error = (median_midi(&heard[middle]) - 62.).abs() * 100.;
        println!("octave flip: rendered error {error:.2} ct, peak correction {:.2} ct", report.max_correction_cents);
        assert!(error < 8. && report.max_correction_cents < 60.);
        assert!(heard == clean, "octave ambiguity changed the rendered vowel");
    }

    #[test]
    fn studio_handles_gaps_and_octave_spikes_in_the_reference() {
        let x = voice(1.5, |_| 61.45, 800.0);
        let midi = (0..200).map(|i| match i % 8 { 0 | 1 => 0., 4 => 70., _ => 62. }).collect();
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi, confidence: vec![1.;200] };
        let target = Target::Reference { melody: &melody, offset_secs: 0., key_shift: 0. };
        let (out, report) = tune(&x, RATE, target, &TuneOptions::studio()).unwrap();
        let cents = |signal: &[f32]| (median_midi(signal) - 62.).abs() * 100.;
        println!("rendered pitch error: {:.2} -> {:.2} cents", cents(&x), cents(&out));
        assert!(cents(&x) > 45. && cents(&out) < 8. && report.corrected_secs > 1.2);
    }

    #[test]
    fn reference_target_is_octave_free_and_ignores_wrong_notes() {
        let melody = |midi: f32| PitchTrack { hop_secs: 0.01, offset_secs: 0.0, midi: vec![midi; 400], confidence: vec![1.0; 400] };
        let x = voice(1.5, |_| 61.45, 800.0);
        // Original singer an octave up: the correction goes to D4, not D5.
        let high = melody(74.0);
        let target = Target::Reference { melody: &high, offset_secs: 0.0, key_shift: 0.0 };
        let (out, report) = tune(&x, RATE, target, &TuneOptions::studio()).unwrap();
        assert!((median_midi(&out) - 62.0).abs() < 0.08, "{}", median_midi(&out));
        assert!(report.max_correction_cents < 70.0);
        // With the song transposed down two semitones the goal is C4.
        let target = Target::Reference { melody: &high, offset_secs: 0.0, key_shift: -2.0 };
        let wide = TuneOptions { max_correction: 2.0, ..TuneOptions::studio() };
        let (out, _) = tune(&x, RATE, target, &wide).unwrap();
        assert!((median_midi(&out) - 60.0).abs() < 0.1, "{}", median_midi(&out));
        // The melody is somewhere else entirely: that is not a tuning error.
        let far = melody(66.0);
        let target = Target::Reference { melody: &far, offset_secs: 0.0, key_shift: 0.0 };
        let (out, report) = tune(&x, RATE, target, &TuneOptions::studio()).unwrap();
        assert_eq!(out, x);
        assert!(report.skipped_secs > 1.0 && report.corrected_secs == 0.0);
        // No melody at this point in the song: left alone.
        let target = Target::Reference { melody: &far, offset_secs: 100.0, key_shift: 0.0 };
        assert_eq!(tune(&x, RATE, target, &TuneOptions::studio()).unwrap().0, x);
        let _ = hz_to_midi(440.0);
    }
    /// Three notes with a gap: A3 a little flat, C4 in tune, E4 sharp.
    fn three_notes() -> Vec<f32> {
        let mut x = voice(0.6, |_| 56.7, 900.0);
        x.extend(vec![0.0; RATE as usize / 5]);
        x.extend(voice(0.6, |_| 60.0, 900.0));
        x.extend(vec![0.0; RATE as usize / 5]);
        x.extend(voice(0.6, |_| 64.3, 900.0));
        x
    }

    fn sung_in(x: &[f32], from: f32, to: f32) -> f32 {
        median_midi(&x[(from * RATE as f32) as usize..(to * RATE as f32) as usize])
    }

    #[test]
    fn the_notes_of_a_take_are_found_with_where_each_will_be_put() {
        let x = three_notes();
        let notes = find_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap();
        assert_eq!(notes.len(), 3, "{notes:?}");
        for (note, (start, sung, placed)) in notes.iter().zip([(0.0, 56.7, 57.0), (0.8, 60.0, 60.0), (1.6, 64.3, 64.0)]) {
            assert!((note.start_secs - start).abs() < 0.06 && (note.end_secs - start - 0.6).abs() < 0.06, "{note:?}");
            assert!((note.sung - sung).abs() < 0.08 && (note.placed - placed).abs() < 0.08, "{note:?}");
            assert!(!note.edited);
        }
        // Finding them does not depend on asking for sound.
        let (_, _, same) = tune_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap();
        assert_eq!(notes, same);
    }

    #[test]
    fn a_note_placed_by_hand_goes_there_and_its_neighbours_follow_the_automatic_correction() {
        let x = three_notes();
        let notes = find_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap();
        // The middle note up a fourth: further than the automatic range.
        let edits = [NoteEdit { start_secs: notes[1].start_secs + 0.02, pitch: Some(65.0), ..Default::default() }];
        let (y, _, placed) = tune_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &edits).unwrap();
        assert_eq!(y.len(), x.len());
        assert!((sung_in(&y, 0.95, 1.3) - 65.0).abs() < 0.1, "moved to {}", sung_in(&y, 0.95, 1.3));
        assert!((sung_in(&y, 0.15, 0.5) - 57.0).abs() < 0.1 && (sung_in(&y, 1.75, 2.1) - 64.0).abs() < 0.1);
        assert!(placed[1].edited && (placed[1].placed - 65.0).abs() < 0.05 && !placed[0].edited);
        // With the automatic correction off, only the placed note moves.
        let off = TuneOptions { strength: 0.0, ..TuneOptions::studio() };
        let (z, _, _) = tune_notes(&x, RATE, Target::Chromatic, &off, &edits).unwrap();
        assert!((sung_in(&z, 0.95, 1.3) - 65.0).abs() < 0.1);
        assert!((sung_in(&z, 0.15, 0.5) - 56.7).abs() < 0.1 && (sung_in(&z, 1.75, 2.1) - 64.3).abs() < 0.1);
    }

    #[test]
    fn a_bypassed_note_is_left_exactly_as_sung() {
        let x = three_notes();
        let notes = find_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap();
        let edits = [NoteEdit { start_secs: notes[0].start_secs, bypass: true, ..Default::default() }];
        let (y, _, placed) = tune_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &edits).unwrap();
        assert!((sung_in(&y, 0.15, 0.5) - 56.7).abs() < 0.05, "left at {}", sung_in(&y, 0.15, 0.5));
        assert!((placed[0].placed - placed[0].sung).abs() < 1e-3);
        assert!((sung_in(&y, 1.75, 2.1) - 64.0).abs() < 0.1, "the others are still corrected");
        // An edit that changes nothing is no edit; one too far from any
        // note's start belongs to none.
        let nothing = [NoteEdit { start_secs: notes[0].start_secs, ..Default::default() }, NoteEdit { start_secs: notes[1].start_secs + 0.2, bypass: true, ..Default::default() }];
        let plain = tune(&x, RATE, Target::Chromatic, &TuneOptions::studio()).unwrap().0;
        assert_eq!(tune_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &nothing).unwrap().0, plain);
    }

    #[test]
    fn one_note_can_have_its_own_vibrato_and_level() {
        // Two notes with the same vibrato; only the second is flattened.
        let wobble = |t: f32| 0.6 * (TAU * 5.5 * t).sin();
        let mut x = voice(1.0, |t| 60.0 + wobble(t), 900.0);
        x.extend(vec![0.0; RATE as usize / 5]);
        x.extend(voice(1.0, |t| 62.0 + wobble(t), 900.0));
        let spread = |x: &[f32], from: f32, to: f32| {
            let track = track_pitch(&x[(from * RATE as f32) as usize..(to * RATE as f32) as usize], RATE, HOP_SECS).unwrap();
            let v: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
            v.iter().copied().fold(f32::MIN, f32::max) - v.iter().copied().fold(f32::MAX, f32::min)
        };
        let notes = find_notes(&x, RATE, Target::Chromatic, &TuneOptions::natural(), &[]).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        let edits = [NoteEdit { start_secs: notes[1].start_secs, vibrato: Some(0.0), gain_db: -6.0, ..Default::default() }];
        let (y, _, _) = tune_notes(&x, RATE, Target::Chromatic, &TuneOptions::natural(), &edits).unwrap();
        assert!(spread(&y, 0.2, 0.8) > 0.9, "the first keeps its vibrato: {}", spread(&y, 0.2, 0.8));
        // Peak to peak, from 1.2 semitones: what is left is the part the
        // 0.2 s average over one vibrato cycle does not catch.
        assert!(spread(&y, 1.4, 2.0) < 0.45, "the second is steady: {}", spread(&y, 1.4, 2.0));
        let at = |x: &[f32], from: f32, to: f32| rms(&x[(from * RATE as f32) as usize..(to * RATE as f32) as usize]);
        let change = 20.0 * (at(&y, 1.4, 2.0) / at(&x, 1.4, 2.0)).log10();
        assert!((change + 6.0).abs() < 0.5, "second note {change} dB");
        assert!((20.0 * (at(&y, 0.2, 0.8) / at(&x, 0.2, 0.8)).log10()).abs() < 0.5, "first note untouched in level");
    }

    #[test]
    fn formants_move_without_the_pitch() {
        let x = voice(1.0, |_| 57.0, 900.0);
        let notes = find_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap();
        let brighter = [NoteEdit { start_secs: notes[0].start_secs, formant: 4.0, ..Default::default() }];
        let (y, _, _) = tune_notes(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &brighter).unwrap();
        let mid = |x: &[f32]| x[RATE as usize / 4..RATE as usize * 3 / 4].to_vec();
        assert!((median_midi(&mid(&y)) - 57.0).abs() < 0.1, "pitch stays: {}", median_midi(&mid(&y)));
        let f0 = midi_to_hz(57.0);
        let (before, after) = (strongest_partial_hz(&mid(&x), f0), strongest_partial_hz(&mid(&y), f0));
        // Four semitones up is a factor of 1.26: the 900 Hz formant lands
        // near 1130 Hz, on the nearest harmonic.
        assert!((before - 900.0).abs() < 120.0, "formant before at {before} Hz");
        assert!(after > before + 100.0 && (after - 1134.0).abs() < 160.0, "formant after at {after} Hz");
    }

    #[test]
    fn a_note_split_in_two_gets_two_targets_and_joined_notes_one() {
        // One held note, a little sharp of C4.
        let x = voice(1.2, |_| 60.3, 900.0);
        let opts = TuneOptions::studio();
        let notes = find_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        // Split in the middle, then the second part put on D4 by hand.
        let cut = NoteEdit { start_secs: 0.6, split: true, ..Default::default() };
        let parts = find_notes(&x, RATE, Target::Chromatic, &opts, &[cut]).unwrap();
        assert_eq!(parts.len(), 2, "{parts:?}");
        assert!((parts[1].start_secs - 0.6).abs() < 0.006 && parts[0].start_secs == notes[0].start_secs, "{parts:?}");
        assert!(parts.iter().all(|p| (p.placed - 60.0).abs() < 0.05), "each part has its own target: {parts:?}");
        let up = NoteEdit { pitch: Some(62.0), ..cut };
        let (y, _, placed) = tune_notes(&x, RATE, Target::Chromatic, &opts, &[up]).unwrap();
        assert!((placed[0].placed - 60.0).abs() < 0.05 && (placed[1].placed - 62.0).abs() < 0.05, "{placed:?}");
        assert!((sung_in(&y, 0.15, 0.45) - 60.0).abs() < 0.08 && (sung_in(&y, 0.8, 1.05) - 62.0).abs() < 0.08);
        // Too near the start of the note: not split.
        let near = NoteEdit { start_secs: notes[0].start_secs + 0.05, split: true, ..Default::default() };
        assert_eq!(find_notes(&x, RATE, Target::Chromatic, &opts, &[near]).unwrap().len(), 1);

        // Two notes sung without a break; joined, they have one target.
        let x = voice(1.2, |t| if t < 0.7 { 60.3 } else { 61.2 }, 900.0);
        let two = find_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap();
        assert_eq!(two.len(), 2, "{two:?}");
        let (y, _, _) = tune_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap();
        assert!((sung_in(&y, 0.85, 1.1) - 61.0).abs() < 0.08, "apart: {}", sung_in(&y, 0.85, 1.1));
        let join = NoteEdit { start_secs: two[1].start_secs, joined: true, ..Default::default() };
        let (y, _, one) = tune_notes(&x, RATE, Target::Chromatic, &opts, &[join]).unwrap();
        assert_eq!(one.len(), 1, "{one:?}");
        assert!((one[0].end_secs - two[1].end_secs).abs() < 1e-9);
        // Its middle is the first part's (sung longer): all of it goes to C4.
        assert!((sung_in(&y, 0.2, 0.6) - 60.0).abs() < 0.08 && (sung_in(&y, 0.85, 1.1) - 60.0).abs() < 0.1, "joined: {} {}", sung_in(&y, 0.2, 0.6), sung_in(&y, 0.85, 1.1));
    }

    #[test]
    fn drift_preserves_reference_bends_and_ignores_missing_or_rejected_pitches() {
        let x = voice(2.4, |_| 61.5, 800.);
        let render = |guide: &dyn Fn(f32) -> f32, opts: TuneOptions, edits: &[NoteEdit]| {
            let midi = (0..250).map(|k| guide(k as f32 * 0.01)).collect();
            let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi, confidence: vec![1.; 250] };
            let target = Target::Reference { melody: &melody, offset_secs: 0., key_shift: 0. };
            tune_notes(&x, RATE, target, &opts, edits).unwrap().0
        };
        let rise = |y: &[f32]| sung_in(y, 1.7, 2.1) - sung_in(y, 0.3, 0.7);
        let guide = |t: f32| 61.2 + t * 0.5;
        let opts = TuneOptions { drift: 1., ..TuneOptions::studio() };
        let full = rise(&render(&guide, opts, &[]));
        let half = rise(&render(&guide, TuneOptions { strength: 0.5, ..opts }, &[]));
        let hole = |t: f32| if (0.8..1.2).contains(&t) { 0. } else if (1.2..1.6).contains(&t) { 66. } else { 62.5 };
        let gap = sung_in(&render(&hole, opts, &[]), 0.96, 1.44);
        println!("guide rise: full {full:.3}, half {half:.3}, gap {gap:.3}");
        assert!((full - 0.70).abs() < 0.08 && (half - 0.35).abs() < 0.08);
        assert!((gap - 61.5).abs() < 0.06);
        // A pitch placed explicitly takes priority over that same moving guide.
        let note = find_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap()[0].start_secs;
        let edit = NoteEdit { start_secs: note, pitch: Some(62.0), ..Default::default() };
        let fixed = render(&guide, opts, &[edit]);
        assert!(rise(&fixed).abs() < 0.06 && (median_midi(&fixed) - 62.).abs() < 0.06);
    }

    #[test]
    fn drift_is_taken_out_and_vibrato_kept() {
        // A long note that sags by half a semitone, with vibrato.
        let x = voice(2.0, |t| 60.25 - 0.25 * t + 0.3 * (TAU * 5.5 * t).sin(), 900.0);
        let sag = |x: &[f32]| sung_in(x, 0.3, 0.7) - sung_in(x, 1.3, 1.7);
        let depth = |x: &[f32]| {
            let track = track_pitch(&x[(0.8 * RATE as f32) as usize..(1.2 * RATE as f32) as usize], RATE, HOP_SECS).unwrap();
            let v: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
            v.iter().copied().fold(f32::MIN, f32::max) - v.iter().copied().fold(f32::MAX, f32::min)
        };
        assert!(sag(&x) > 0.2, "sung sag {}", sag(&x));
        // Strength 0 pulls nothing anywhere; drift alone.
        let off = TuneOptions { strength: 0.0, ..TuneOptions::natural() };
        assert_eq!(tune(&x, RATE, Target::Chromatic, &off).unwrap().0, x);
        let (level, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions { drift: 1.0, ..off }).unwrap();
        assert!(sag(&level).abs() < 0.06, "sag left {}", sag(&level));
        assert!(depth(&level) > 0.85 * depth(&x), "vibrato {} of {}", depth(&level), depth(&x));
        // Half of it, and per note over the general setting.
        let (half, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions { drift: 0.5, ..off }).unwrap();
        assert!((sag(&half) - sag(&x) / 2.0).abs() < 0.05, "half: {} of {}", sag(&half), sag(&x));
        let notes = find_notes(&x, RATE, Target::Chromatic, &off, &[]).unwrap();
        assert!(notes[0].drift > 0.15, "{:?}", notes[0]);
        let own = [NoteEdit { start_secs: notes[0].start_secs, drift: Some(1.0), ..Default::default() }];
        let (y, _, _) = tune_notes(&x, RATE, Target::Chromatic, &off, &own).unwrap();
        assert!(sag(&y).abs() < 0.06, "own setting: sag left {}", sag(&y));
    }

    /// Two notes sung without a break: C4, then a 100 ms slide up to `to`.
    fn legato(to: f32) -> Vec<f32> {
        voice(1.2, |t| 60.0 + (to - 60.0) * ((t - 0.55) / 0.1).clamp(0.0, 1.0), 900.0)
    }

    /// Seconds the pitch of `x` takes from 20 % to 80 % of the way from
    /// `from` to `to`.
    fn rise_secs(x: &[f32], from: f32, to: f32) -> f64 {
        let track = track_pitch(x, RATE, HOP_SECS).unwrap();
        let first = |part: f32| (0..track.len()).find(|k| track.midi[*k] > 0.0 && (track.midi[*k] - from) / (to - from) >= part).unwrap();
        (first(0.8) - first(0.2)) as f64 * HOP_SECS
    }

    #[test]
    fn the_glide_into_a_moved_note_follows_the_singer_or_the_time_set() {
        let x = legato(62.0);
        let opts = TuneOptions::studio();
        let notes = find_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].glide_ms.is_none(), "nothing before the first");
        let automatic = notes[1].glide_ms.unwrap();
        assert!((automatic - 100.0).abs() < 30.0, "the singer's glide: {automatic} ms");
        // Moved up a minor third: the singer's slide, now up to F4.
        let up = NoteEdit { start_secs: notes[1].start_secs, pitch: Some(65.0), ..Default::default() };
        let (y, _, _) = tune_notes(&x, RATE, Target::Chromatic, &opts, &[up]).unwrap();
        let (sung, moved) = (rise_secs(&x, 60.0, 62.0), rise_secs(&y, 60.0, 65.0));
        assert!((moved - sung).abs() < 0.03, "slide {moved} s, sung {sung} s");
        assert!((sung_in(&y, 0.8, 1.1) - 65.0).abs() < 0.08);
        // Set by hand: 250 ms, or none at all.
        let (long, _, _) = tune_notes(&x, RATE, Target::Chromatic, &opts, &[NoteEdit { glide_ms: Some(250.0), ..up }]).unwrap();
        let (jump, _, _) = tune_notes(&x, RATE, Target::Chromatic, &opts, &[NoteEdit { glide_ms: Some(0.0), ..up }]).unwrap();
        let (long, jump) = (rise_secs(&long, 60.0, 65.0), rise_secs(&jump, 60.0, 65.0));
        assert!(long > 0.08 && long < 0.14, "a 250 ms glide rises in {long} s");
        assert!(jump < 0.04 && jump + 0.02 < sung && long > sung + 0.02, "jump {jump} s, sung {sung} s, long {long} s");
        // The hard-tune preset keeps its jumps.
        let hard = TuneOptions::electronic();
        assert_eq!(find_notes(&x, RATE, Target::Chromatic, &hard, &[]).unwrap()[1].glide_ms, Some(0.0));
    }

    #[test]
    fn a_note_left_as_sung_is_not_touched_by_the_glide_next_to_it() {
        let x = legato(62.0);
        let opts = TuneOptions::studio();
        let notes = find_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        let at = |i: usize, edit: NoteEdit| NoteEdit { start_secs: notes[i].start_secs, ..edit };
        let as_sung = NoteEdit { bypass: true, ..Default::default() };
        for (edits, kept) in [
            // The first moved down, the second left as sung; and the other way round.
            ([at(0, NoteEdit { pitch: Some(57.0), ..Default::default() }), at(1, as_sung)], 1),
            ([at(0, as_sung), at(1, NoteEdit { pitch: Some(65.0), ..Default::default() })], 0),
            ([at(0, as_sung), at(1, NoteEdit { pitch: Some(65.0), glide_ms: Some(200.0), ..Default::default() })], 0),
            ([at(0, as_sung), at(1, NoteEdit { pitch: Some(65.0), glide_ms: Some(0.0), ..Default::default() })], 0),
        ] {
            let p = plan(&Heard::of(&x, RATE).unwrap().unwrap(), &Target::Chromatic, &opts, &edits, &mut TuneReport::default());
            let frames = |i: usize| p.frame_at(notes[i].start_secs)..p.frame_at(notes[i].end_secs);
            assert!(p.shift[frames(kept)].iter().all(|s| *s == 0.0), "{edits:?}: {:?}", &p.shift[frames(kept)]);
            let heard: Vec<f32> = (frames(0).start..frames(1).end).map(|k| p.midi[k] + p.shift[k]).collect();
            let (most, step) = heard.windows(2).map(|w| (w[1] - w[0]).abs()).enumerate().fold((0, 0.0f32), |a, (k, s)| if s > a.1 { (k, s) } else { a });
            if edits[1].glide_ms == Some(0.0) {
                // A jump is a jump, but within the note it goes to.
                assert!(frames(0).start + most + 1 >= frames(1).start, "{edits:?}: {heard:?}");
            } else {
                assert!(step < 1.2, "{edits:?}: steps by {step}: {heard:?}");
            }
            let moved = 1 - kept;
            let middle = (p.frame_at(notes[moved].start_secs) + p.frame_at(notes[moved].end_secs)) / 2;
            assert!((heard[middle - frames(0).start] - edits[moved].pitch.unwrap()).abs() < 0.3, "{edits:?}: {heard:?}");
        }
    }

    #[test]
    fn unvoiced_sound_inside_a_note_is_left_as_it_was() {
        // A stretch of loud hiss over a note (a voiced "z", a breathy patch):
        // below 2.5 kHz it is still the note, so the tracker hears its pitch.
        let mut x = voice(1.4, |_| 60.4, 900.0);
        let (from, to) = (RATE as usize / 2, RATE as usize * 8 / 10);
        let (mut seed, mut last) = (5u32, 0.0f32);
        for s in &mut x[from..to] {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let white = seed as f32 / u32::MAX as f32 - 0.5;
            *s += 0.9 * (white - last);
            last = white;
        }
        let protected = correct(&x, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap();
        let (plain, _) = tune(&x, RATE, Target::Chromatic, &TuneOptions { protect_unvoiced: false, ..TuneOptions::studio() }).unwrap();
        assert_eq!(protected.unvoiced.len(), 1, "{:?}", protected.unvoiced);
        assert!((protected.report.unvoiced_secs - 0.3).abs() < 0.05, "{:?}", protected.unvoiced);
        let core = from + RATE as usize * 35 / 1000..to - RATE as usize * 35 / 1000;
        let worst = |y: &[f32]| y[core.clone()].iter().zip(&x[core.clone()]).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst(&protected.audio) < 1e-6, "protected part changed by {}", worst(&protected.audio));
        assert!(worst(&plain) > 0.05, "without protection it is processed ({})", worst(&plain));
        // The note around it is corrected either way.
        assert!((sung_in(&protected.audio, 0.1, 0.4) - 60.0).abs() < 0.08 && (sung_in(&protected.audio, 0.95, 1.3) - 60.0).abs() < 0.08);
    }

    /// First and last moment with a pitch in `x`.
    fn voiced_span(x: &[f32]) -> (f64, f64) {
        let track = track_pitch(x, RATE, HOP_SECS).unwrap().cleaned(0.06);
        let first = (0..track.len()).find(|k| track.midi[*k] > 0.0).unwrap();
        let last = (0..track.len()).rev().find(|k| track.midi[*k] > 0.0).unwrap();
        (track.time(first), track.time(last))
    }

    /// Half a second of silence, a 0.6 s note at A3 and a second of silence.
    fn lone_note(midi: f32) -> Vec<f32> {
        let mut x = vec![0.0; RATE as usize / 2];
        x.extend(voice(0.6, |_| midi, 900.0));
        x.extend(vec![0.0; RATE as usize]);
        x
    }

    #[test]
    fn a_note_moved_later_is_the_same_sound_later() {
        let x = lone_note(57.0);
        let off = TuneOptions { strength: 0.0, ..TuneOptions::natural() };
        let notes = find_notes(&x, RATE, Target::Chromatic, &off, &[]).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let later = [NoteEdit { start_secs: notes[0].start_secs, start_shift_ms: 150.0, end_shift_ms: 150.0, ..Default::default() }];
        let (y, _, moved) = tune_notes(&x, RATE, Target::Chromatic, &off, &later).unwrap();
        assert_eq!(y.len(), x.len());
        assert!((moved[0].heard_start_secs - notes[0].start_secs - 0.15).abs() < 1e-9 && (moved[0].heard_end_secs - notes[0].end_secs - 0.15).abs() < 1e-9, "{moved:?}");
        let ((a, b), (c, d)) = (voiced_span(&x), voiced_span(&y));
        assert!((c - a - 0.15).abs() < 0.015 && (d - b - 0.15).abs() < 0.015, "sung {a}-{b}, heard {c}-{d}");
        // Inside the note it is a copy, moved by exactly 150 ms.
        let shift = (0.15 * RATE as f64).round() as usize;
        let inner = RATE as usize / 2 + 4000..RATE as usize / 2 + RATE as usize * 6 / 10 - 4000;
        let worst = inner.clone().map(|i| (y[i + shift] - x[i]).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-4, "the moved note differs by {worst}");
        // Where it was is silent now.
        assert!(y[RATE as usize / 2 + 1000..RATE as usize / 2 + 5000].iter().all(|s| s.abs() < 1e-3));
    }

    #[test]
    fn a_stretched_or_squeezed_note_keeps_its_pitch_and_timbre_and_gets_the_length_asked() {
        let x = lone_note(57.0);
        let off = TuneOptions { strength: 0.0, ..TuneOptions::natural() };
        let notes = find_notes(&x, RATE, Target::Chromatic, &off, &[]).unwrap();
        let (a, b) = voiced_span(&x);
        for (end_ms, length) in [(300.0f32, 0.9f64), (-200.0, 0.4)] {
            let edit = [NoteEdit { start_secs: notes[0].start_secs, end_shift_ms: end_ms, ..Default::default() }];
            let (y, _, _) = tune_notes(&x, RATE, Target::Chromatic, &off, &edit).unwrap();
            let (c, d) = voiced_span(&y);
            assert!((c - a).abs() < 0.015, "the start stays: {a} -> {c}");
            assert!((d - c - (b - a) * length / 0.6).abs() < 0.03, "{end_ms} ms: {c}-{d} from {a}-{b}");
            let body = &y[((c + 0.1) * RATE as f64) as usize..((d - 0.05) * RATE as f64) as usize];
            assert!((median_midi(body) - 57.0).abs() < 0.05, "{end_ms} ms: pitch {}", median_midi(body));
            let formant = strongest_partial_hz(body, midi_to_hz(57.0));
            assert!((formant - 900.0).abs() < midi_to_hz(57.0), "{end_ms} ms: formant at {formant} Hz");
        }
        // Moved and stretched while its pitch is corrected.
        let flat = lone_note(56.7);
        let notes = find_notes(&flat, RATE, Target::Chromatic, &TuneOptions::studio(), &[]).unwrap();
        let edit = [NoteEdit { start_secs: notes[0].start_secs, start_shift_ms: -80.0, end_shift_ms: 250.0, ..Default::default() }];
        let (y, _, placed) = tune_notes(&flat, RATE, Target::Chromatic, &TuneOptions::studio(), &edit).unwrap();
        let (c, d) = voiced_span(&y);
        assert!((c - (a - 0.08)).abs() < 0.015 && (d - (b + 0.25)).abs() < 0.03, "{c}-{d}");
        assert!((median_midi(&y[((c + 0.1) * RATE as f64) as usize..((d - 0.05) * RATE as f64) as usize]) - 57.0).abs() < 0.06);
        assert!((placed[0].placed - 57.0).abs() < 0.05);
    }

    #[test]
    fn the_consonant_before_a_moved_note_moves_with_it_unchanged() {
        // Silence, 80 ms of hiss (an "s"), the note, silence.
        let mut x = vec![0.0f32; RATE as usize * 3 / 10];
        let (mut seed, mut last) = (11u32, 0.0f32);
        for _ in 0..RATE as usize * 8 / 100 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let white = seed as f32 / u32::MAX as f32 - 0.5;
            x.push(0.6 * (white - last));
            last = white;
        }
        x.extend(voice(0.6, |_| 60.0, 900.0));
        x.extend(vec![0.0; RATE as usize]);
        let opts = TuneOptions { strength: 0.0, ..TuneOptions::natural() };
        let notes = find_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let later = [NoteEdit { start_secs: notes[0].start_secs, start_shift_ms: 120.0, end_shift_ms: 120.0, ..Default::default() }];
        let moved = correct(&x, RATE, Target::Chromatic, &opts, &later).unwrap();
        let shift = (0.12 * RATE as f64).round() as usize;
        let hiss = RATE as usize * 3 / 10 + 200..RATE as usize * 38 / 100 - 200;
        let worst = hiss.clone().map(|i| (moved.audio[i + shift] - x[i]).abs()).fold(0.0f32, f32::max);
        assert!(worst < 1e-6, "the consonant changed by {worst}");
        // Its protected span is reported where it is heard.
        assert!(moved.unvoiced.iter().any(|(a, b)| (a - 0.42).abs() < 0.02 && (b - 0.5).abs() < 0.02), "{:?}", moved.unvoiced);
    }

    #[test]
    fn moving_a_note_sung_straight_after_another_stretches_that_one_smoothly() {
        // C4 sliding into D4 without a break; D4 moved 100 ms later.
        let mut x = vec![0.0; RATE as usize / 4];
        x.extend(legato(62.0));
        x.extend(vec![0.0; RATE as usize / 2]);
        let opts = TuneOptions::studio();
        let notes = find_notes(&x, RATE, Target::Chromatic, &opts, &[]).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(timing::connected(&notes[0], &notes[1]), "{notes:?}");
        let later = [NoteEdit { start_secs: notes[1].start_secs, start_shift_ms: 100.0, end_shift_ms: 100.0, ..Default::default() }];
        let (y, _, heard) = tune_notes(&x, RATE, Target::Chromatic, &opts, &later).unwrap();
        let between = notes[1].start_secs - notes[0].end_secs;
        assert!((heard[1].heard_start_secs - heard[0].heard_end_secs - between).abs() < 1e-9, "{heard:?}");
        assert!((heard[1].heard_start_secs - notes[1].start_secs - 0.1).abs() < 1e-9 && (heard[0].heard_end_secs - notes[0].end_secs - 0.1).abs() < 1e-9, "{heard:?}");
        // C4 now lasts until where D4 begins, steady all the way, then D4 to
        // its new end.
        let track = track_pitch(&y, RATE, HOP_SECS).unwrap();
        let held = |from: f64, to: f64| (0..track.len()).filter(|k| (from..to).contains(&track.time(*k))).map(|k| track.midi[k]).collect::<Vec<f32>>();
        let first = held(heard[0].heard_start_secs + 0.05, heard[0].heard_end_secs - 0.05);
        assert!(first.len() > 50 && first.iter().all(|m| (m - 60.0).abs() < 0.3), "{first:?}");
        let second = held(heard[1].heard_start_secs + 0.12, heard[1].heard_end_secs - 0.05);
        assert!(second.len() > 30 && second.iter().all(|m| (m - 62.0).abs() < 0.3), "{second:?}");
        assert!(y[..RATE as usize / 5].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_line_between_two_semitones_is_moved_smoothly() {
        assert_eq!([0.0, 0.3, 0.5, 1.0, 2.0, -0.5, -1.0, -3.0].map(whole_semitones), [0.0, 0.0, 0.0, 1.0, 2.0, 0.0, -1.0, -3.0]);
        for i in 0..400 {
            let (a, b) = (i as f32 * 0.01 - 2.0, i as f32 * 0.01 - 1.99);
            assert!((whole_semitones(b) - whole_semitones(a)).abs() < 0.03, "{a}");
        }
    }

    /// The original as this singer sings it, `late`
    /// seconds late, with nothing heard of it in `silent` (song time).
    fn beside_the_original(tune: &[f32], late: f64, silent: std::ops::Range<f64>) -> guide::Followed {
        let mut original = PitchTrack { hop_secs: HOP_SECS, offset_secs: 0.0, ..Default::default() };
        for i in 0..((tune.len() as f64 * 0.4 + 1.0) / HOP_SECS) as usize {
            let (t, note) = (i as f64 * HOP_SECS, (i as f64 * HOP_SECS - 0.4) / 0.4);
            let sung = note >= 0.0 && (note as usize) < tune.len() && note.fract() < 0.9 && !silent.contains(&t);
            original.midi.push(if sung { tune[note as usize] } else { 0.0 });
            original.confidence.push(1.0);
        }
        let mut melody = original.clone();
        melody.offset_secs = late;
        let c = Scale { root: 0, kind: ScaleKind::Major };
        guide::Followed {
            melody,
            lines: vec![guide::Line { start_secs: 0.4 + late, end_secs: tune.len() as f64 * 0.4 + 0.4 + late, lag_secs: late, lean: 0.0, spread: 0.2, fit: 20.0, follows: true, own: false }],
            raw: original,
            grid: Some(Grid::leaning(&[(0.0, c)], 0.0)),
        }
    }

    fn sing(tune: &[f32], late: f64, off: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut x = vec![0.0; ((0.4 + late) * RATE as f64) as usize];
        for (i, m) in tune.iter().enumerate() {
            x.extend(voice(0.36, |_| m + off(i), 900.0));
            x.resize(((0.4 + late + 0.4 * (i + 1) as f64) * RATE as f64) as usize, 0.0);
        }
        x.resize(x.len() + RATE as usize / 2, 0.0);
        x
    }

    #[test]
    fn a_note_the_original_is_not_heard_at_is_put_right_as_well() {
        let tune = [60.0, 62.0, 64.0, 65.0, 67.0, 64.0];
        let x = sing(&tune, 0.0, |i| if i == 3 { -0.3 } else { 0.2 });
        // Nothing of the fourth note, and only the first half of the fifth.
        let guide = beside_the_original(&tune, 0.0, 1.6..2.0);
        let mut half = guide.clone();
        for t in [&mut half.melody, &mut half.raw] {
            let from = (2.18 / HOP_SECS) as usize;
            t.midi[from..from + (0.2 / HOP_SECS) as usize].fill(0.0);
        }
        let opts = TuneOptions { strength: 1.0, ..TuneOptions::studio() };
        for guide in [&guide, &half] {
            let y = correct(&x, RATE, Target::Followed { guide, offset_secs: 0.0, key_shift: 0.0 }, &opts, &[]).unwrap().audio;
            let track = track_pitch(&y, RATE, HOP_SECS).unwrap();
            for (i, m) in tune.iter().enumerate() {
                let from = 0.4 + 0.4 * i as f64;
                let held: Vec<f32> = (0..track.len()).filter(|k| (from + 0.12..from + 0.3).contains(&track.time(*k)) && track.midi[*k] > 0.0).map(|k| track.midi[k]).collect();
                assert!(held.len() > 10 && held.iter().all(|h| (h - m).abs() < 0.12), "note {i}: {held:?}");
            }
        }
    }

    #[test]
    fn a_note_moved_in_time_does_not_unsettle_the_rest_of_a_late_take() {
        let tune = [60.0, 64.0, 62.0, 67.0, 65.0, 69.0];
        let x = sing(&tune, 0.4, |_| -0.2);
        let guide = beside_the_original(&tune, 0.4, 0.0..0.0);
        let target = || Target::Followed { guide: &guide, offset_secs: 0.0, key_shift: 0.0 };
        let opts = TuneOptions::studio();
        let before = find_notes(&x, RATE, target(), &opts, &[]).unwrap();
        assert!(before.len() == 6 && before.iter().zip(tune).all(|(n, m)| (n.placed - m).abs() < 0.1), "{before:?}");
        // The last note a little later, still the note it was sung as; then
        // to where the original has it.
        for ms in [40.0, -400.0] {
            let last = if ms > 0.0 { 5 } else { 0 };
            let edit = NoteEdit { start_secs: before[last].start_secs, start_shift_ms: ms, end_shift_ms: ms, ..Default::default() };
            let after = find_notes(&x, RATE, target(), &opts, &[edit]).unwrap();
            assert!(after.len() == 6 && after.iter().zip(tune).all(|(n, m)| (n.placed - m).abs() < 0.1), "{ms} ms: {after:?}");
        }
    }
}
