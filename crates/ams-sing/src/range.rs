//! Vocal range: the notes a singer reaches comfortably, how low and high a
//! song's melody goes, and the key change that brings one inside the other.
//!
//! Everything is built from *held* notes. A pitch tracker lands an octave
//! off now and then, and a voice scoops, cracks or slides on its way to a
//! note; those events last a few frames. What a singer can hold steadily
//! for a moment is what a range is made of, so a short event never decides
//! an extreme. A short held note an octave away from everything around it
//! is taken for a tracking error and folded back.
//!
//! The live range test ([`RangeTest`]) reads the same pitch estimates the
//! singing screen shows; the song side ([`song_range`]) reads the reference
//! melody of the separated vocal and caches its result beside it.

use crate::melody::reference_melody;
use ams_core::{Analysis, Provenance, Result};
use ams_dsp::pitch::{hz_to_midi, silence_floor, PitchFrame, PitchStream, PitchTrack, HOP_SECS, VOICED_CONFIDENCE};
use ams_project::{Asset, ProjectDir};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub const RANGE_ANALYZER: &str = "ams-sing.melody-range";
/// 3: backing spill kept out of the held notes. 4: from the reference melody
/// followed over the whole song (`MELODY_VERSION` 6). 5: without the
/// reverb after a note (`MELODY_VERSION` 7).
pub const RANGE_VERSION: u32 = 5;
pub const HELD_NOTES_ANALYZER: &str = "ams-sing.held-notes";
/// 3: a quiet take is heard as it is for its score.
pub const HELD_NOTES_VERSION: u32 = 3;

/// A stretch sung on one pitch.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeldNote {
    /// Start, in the seconds of the track it came from.
    pub start: f64,
    pub secs: f32,
    /// Median pitch, as a (fractional) MIDI note number.
    pub midi: f32,
}

/// How low and high a set of held notes goes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteRange {
    /// Lowest and highest notes reached, each held for a meaningful time
    /// (MIDI). A note touched once for a blink does not count.
    pub low: f32,
    pub high: f32,
    /// Where most of the singing lies: the middle 70 % of the held time.
    pub core_low: f32,
    pub core_high: f32,
    /// Seconds of held notes this was measured from.
    pub held_secs: f32,
}

impl NoteRange {
    pub fn span(&self) -> f32 {
        self.high - self.low
    }
}

/// A voiced stretch may drop out for this long and still be one note.
const BRIDGE_SECS: f64 = 0.04;
/// A note ends where the pitch moves this far from where it sits.
const NOTE_TOLERANCE: f32 = 0.8;
/// Widest spread (10th to 90th percentile) a held note may have, in
/// semitones: room for a vibrato of about ±half a semitone, not for a glide.
const MAX_SPREAD: f32 = 1.1;

fn median(values: &mut [f32]) -> f32 {
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

/// The notes held for at least `min_secs` in a pitch track. The track is
/// median-smoothed first, which removes single-frame octave spikes; a note
/// may drop out for 40 ms (a consonant, a missed frame) and go on.
pub fn held_notes(track: &PitchTrack, min_secs: f64) -> Vec<HeldNote> {
    let hop = track.hop_secs.max(1e-4);
    let smooth = track.cleaned(0.0);
    let bridge = (BRIDGE_SECS / hop).round() as usize;
    let mut notes = Vec::new();
    let mut run: Vec<f32> = Vec::new();
    let (mut first, mut last, mut sum) = (0usize, 0usize, 0.0f32);
    let mut close = |run: &mut Vec<f32>, first: usize, last: usize| {
        let secs = (last + 1 - first) as f64 * hop;
        if !run.is_empty() && secs >= min_secs {
            let mut sorted = run.clone();
            sorted.sort_by(f32::total_cmp);
            let spread = sorted[sorted.len() * 9 / 10] - sorted[sorted.len() / 10];
            if spread <= MAX_SPREAD {
                notes.push(HeldNote { start: track.time(first), secs: secs as f32, midi: sorted[sorted.len() / 2] });
            }
        }
        run.clear();
    };
    for (i, &m) in smooth.midi.iter().enumerate() {
        if m <= 0.0 {
            if !run.is_empty() && i - last > bridge {
                close(&mut run, first, last);
            }
            continue;
        }
        if !run.is_empty() && (m - sum / run.len() as f32).abs() > NOTE_TOLERANCE {
            close(&mut run, first, last);
        }
        if run.is_empty() {
            first = i;
            sum = 0.0;
        }
        run.push(m);
        sum += m;
        last = i;
    }
    close(&mut run, first, last);
    notes
}

/// A short held note an octave away from the notes right before and after
/// it is the tracker locking onto a harmonic or a subharmonic: fold it back
/// next to its neighbours. Melodies do leap an octave, but they seldom leap
/// and come straight back on a short note; a leap by any other interval is
/// left alone.
pub fn repair_octaves(notes: &mut [HeldNote]) {
    for i in 0..notes.len() {
        if notes[i].secs > 0.6 {
            continue;
        }
        let close_by = |j: usize| {
            let (a, b) = if j < i { (notes[j], notes[i]) } else { (notes[i], notes[j]) };
            (b.start - (a.start + a.secs as f64) <= 0.35).then_some(notes[j].midi)
        };
        let neighbours: Vec<f32> = [i.checked_sub(1), (i + 1 < notes.len()).then_some(i + 1)].into_iter().flatten().filter_map(close_by).collect();
        let m = notes[i].midi;
        // An octave, give or take the intonation either side of it.
        if neighbours.is_empty() || neighbours.iter().any(|n| !(10.5..=13.5).contains(&(m - n).abs())) {
            continue;
        }
        let reference = neighbours.iter().sum::<f32>() / neighbours.len() as f32;
        let folded = m - 12.0 * ((m - reference) / 12.0).round();
        if (folded - reference).abs() <= 4.0 {
            notes[i].midi = folded;
        }
    }
}

/// The extremes of a set of held notes: the lowest pitch with at least
/// `edge` seconds of singing at or below it, and the same from the top,
/// where `edge` is a share of all the held time kept within bounds.
fn range_of(notes: &[HeldNote], share: f32, edge_min: f32, edge_max: f32, min_total: f32) -> Option<NoteRange> {
    let total: f32 = notes.iter().map(|n| n.secs).sum();
    if notes.is_empty() || total < min_total {
        return None;
    }
    let mut sorted: Vec<(f32, f32)> = notes.iter().map(|n| (n.midi, n.secs)).collect();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let reach = |secs: f32, from_top: bool| {
        let mut held = 0.0;
        let mut pick = |&(midi, s): &(f32, f32)| {
            held += s;
            (held >= secs).then_some(midi)
        };
        let found = if from_top { sorted.iter().rev().find_map(&mut pick) } else { sorted.iter().find_map(&mut pick) };
        found.unwrap_or(if from_top { sorted[0].0 } else { sorted[sorted.len() - 1].0 })
    };
    let edge = (total * share).clamp(edge_min, edge_max).min(total);
    let core = total * 0.15;
    Some(NoteRange { low: reach(edge, false), high: reach(edge, true), core_low: reach(core, false), core_high: reach(core, true), held_secs: total })
}

/// Seconds of held melody below which a song is not given a range (an
/// instrumental, or a vocal the separation could not find).
pub const MELODY_MIN_SECS: f32 = 6.0;

/// The range of a song's melody. Notes as short as 0.12 s count (quick
/// melodies are made of them); an extreme needs a second of singing in all
/// (less in a short song), so a climax note held once counts and a stray
/// estimate does not.
pub fn melody_range(track: &PitchTrack) -> Option<NoteRange> {
    let mut notes = held_notes(track, 0.12);
    repair_octaves(&mut notes);
    range_of(&notes, 0.01, 0.4, 1.0, MELODY_MIN_SECS)
}

/// The notes a singer held in a take: a quarter of a second at least.
pub fn sung_notes(track: &PitchTrack) -> Vec<HeldNote> {
    let mut notes = held_notes(track, 0.25);
    repair_octaves(&mut notes);
    notes
}

/// Seconds of held singing needed before takes say anything about a range.
pub const SUNG_MIN_SECS: f32 = 20.0;

/// The range a singer has used in their takes. An extreme needs 3 % of all
/// the held singing (between 0.75 and 3 seconds): what was reached once,
/// perhaps straining, is not taken as comfortable.
pub fn sung_range(notes: &[HeldNote]) -> Option<NoteRange> {
    range_of(notes, 0.03, 0.75, 3.0, SUNG_MIN_SECS)
}

/// The range of a song's melody, from the separated vocal: cached beside
/// it, computed from the cached reference melody (or the vocal itself when
/// that is missing too). `None` when the song has too little melody.
pub fn song_range(dir: &ProjectDir, vocal: &Asset) -> Result<Option<NoteRange>> {
    if let Some(cached) = dir.cached_analysis::<Option<NoteRange>>(vocal, RANGE_ANALYZER, RANGE_VERSION) {
        return Ok(cached.data);
    }
    let melody = reference_melody(dir, vocal)?;
    let range = melody_range(&melody.data);
    let analysis = Analysis { analyzer: RANGE_ANALYZER.into(), analyzer_version: RANGE_VERSION, provenance: Provenance::Estimated, confidence: melody.confidence, data: range };
    dir.store_analysis(vocal, &analysis)?;
    Ok(range)
}

/// The held notes of a recorded take (decoded and tracked once, then
/// cached beside the recording).
pub fn take_notes(dir: &ProjectDir, take: &Asset) -> Result<Vec<HeldNote>> {
    if let Some(cached) = dir.cached_analysis::<Vec<HeldNote>>(take, HELD_NOTES_ANALYZER, HELD_NOTES_VERSION) {
        return Ok(cached.data);
    }
    let mut reader = dir.open_asset(take)?;
    let info = reader.info().clone();
    let channels = (info.channels as usize).max(1);
    let mut stream = PitchStream::new(info.sample_rate, HOP_SECS)?;
    let (mut frames, mut mono) = (Vec::new(), Vec::new());
    while let Some(chunk) = reader.next_chunk()? {
        mono.clear();
        mono.extend(chunk.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
        stream.push(&mono, &mut frames);
    }
    let mut track = PitchTrack { hop_secs: HOP_SECS, offset_secs: stream.frame_time(0), ..Default::default() };
    // As for a take being scored: quiet bleed far under the voice is not singing.
    let floor = silence_floor(&frames, HOP_SECS);
    for f in &frames {
        track.push_frame(f, floor);
    }
    let notes = sung_notes(&track);
    let analysis = Analysis { analyzer: HELD_NOTES_ANALYZER.into(), analyzer_version: HELD_NOTES_VERSION, provenance: Provenance::Measured, confidence: None, data: notes.clone() };
    dir.store_analysis(take, &analysis)?;
    Ok(notes)
}

/// How a song sits for a singer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fit {
    /// Fits the singer's range without a key change (perhaps sung an
    /// octave away from the original singer).
    Good,
    /// Written too high for the singer: all in all, the advice takes the
    /// melody down (a key change, or an octave down and the key raised a
    /// little).
    High,
    /// Written too low: all in all, the advice takes the melody up.
    Low,
    /// The melody spans more than the singer's range: no key fits it all.
    Wide,
    /// Too high for the singer even after the biggest key change (and an
    /// octave down): out of reach, not a matter of choosing a key.
    TooHigh,
    /// Too low the same way.
    TooLow,
}

impl Fit {
    /// Whether the song sings well in the advised key: as it is, or after
    /// the key change.
    pub fn suits(self) -> bool {
        matches!(self, Fit::Good | Fit::High | Fit::Low)
    }
}

/// The key to sing a song in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyAdvice {
    pub fit: Fit,
    /// Semitones to move the song (backing and guide together).
    pub shift: i32,
    /// Octaves away from the original singer to sing the melody in: -1
    /// (a man singing a woman's song, say), 0 or +1.
    pub octave: i32,
    /// The song's lowest and highest notes as they would then be sung.
    pub low: f32,
    pub high: f32,
}

/// How far a song's extreme may lie past the singer's comfortable range and
/// still count as inside: half a semitone, the precision of both estimates.
pub const FIT_TOLERANCE: f32 = 0.5;
/// What singing in another octave costs, in semitones of key change: a key
/// change of more than this is worse than changing octave.
const OCTAVE_COST: f32 = 2.0;
/// Weight of centring the song's core in the singer's range against the
/// size of the key change (each semitone of change costs 1).
const CENTRE_WEIGHT: f32 = 0.6;

/// Recommend a key change of at most `max_shift` semitones for a singer
/// whose comfortable range is `user` (lowest, highest MIDI) and a song whose
/// melody covers `song`. Among the keys (and octaves) that bring the whole
/// melody inside the range, the smallest change wins, with the song's core
/// centred in the voice as a tie-break; the original key wins whenever it
/// fits. When nothing fits, what lies past the voice is shared out: where
/// most of the melody is sung (its core) weighs twice its extremes, a
/// semitone too high twice a semitone too low (a note too low gets quiet,
/// one too high strains), and each semitone further out more than the one
/// before (a note just past the voice can be sung, one far past it cannot).
/// Such a song is [`Fit::Wide`] when it is wider than the voice, otherwise
/// out of reach ([`Fit::TooHigh`], [`Fit::TooLow`]).
pub fn recommend_key(user: (f32, f32), song: &NoteRange, max_shift: i32) -> KeyAdvice {
    let (lo, hi) = (user.0.min(user.1), user.0.max(user.1));
    let centre = (lo + hi) / 2.0;
    let song_centre = (song.core_low + song.core_high) / 2.0;
    let wide = song.span() > hi - lo + 2.0 * FIT_TOLERANCE;
    let candidates = || [0, -1, 1].into_iter().flat_map(move |octave| (-max_shift..=max_shift).map(move |shift| (shift, octave)));
    let moved = |(shift, octave): (i32, i32)| (shift + 12 * octave) as f32;
    // How far notes from `low` to `high` would lie past the voice, above and below.
    let past = |low: f32, high: f32, c| ((high + moved(c) - hi).max(0.0), (lo - low - moved(c)).max(0.0));
    let over = |c| past(song.low, song.high, c).0;
    let under = |c| past(song.low, song.high, c).1;
    let fits = |c| over(c) <= FIT_TOLERANCE && under(c) <= FIT_TOLERANCE;
    let cost = |c: (i32, i32)| c.0.abs() as f32 + if c.1 != 0 { OCTAVE_COST } else { 0.0 } + CENTRE_WEIGHT * (song_centre + moved(c) - centre).abs();
    let best = |keep: &dyn Fn((i32, i32)) -> bool, cost: &dyn Fn((i32, i32)) -> f32| {
        candidates().filter(|c| keep(*c)).fold(None, |best: Option<((i32, i32), f32)>, c| {
            let v = cost(c);
            if best.map_or(true, |(_, b)| v < b - 1e-4) {
                Some((c, v))
            } else {
                best
            }
        })
    };
    let (chosen, fit) = match best(&|c| !wide && fits(c), &cost) {
        Some((c, _)) => (c, if c.0 == 0 { Fit::Good } else if moved(c) < 0.0 { Fit::High } else { Fit::Low }),
        None => {
            let strain = |(over, under): (f32, f32)| 2.0 * over * over + under * under;
            let compromise = |c: (i32, i32)| {
                2.0 * strain(past(song.core_low, song.core_high, c)) + strain(past(song.low, song.high, c)) + 0.1 * c.0.abs() as f32 + if c.1 != 0 { 0.5 } else { 0.0 }
            };
            let c = best(&|_| true, &compromise).map_or((0, 0), |(c, _)| c);
            let fit = if wide {
                Fit::Wide
            } else if over(c) >= under(c) {
                Fit::TooHigh
            } else {
                Fit::TooLow
            };
            (c, fit)
        }
    };
    KeyAdvice { fit, shift: chosen.0, octave: chosen.1, low: song.low + moved(chosen), high: song.high + moved(chosen) }
}

/// The steps of the range test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestStep {
    /// Hold the most comfortable note: the anchor for the rest.
    Comfort,
    /// Glide down and hold the lowest note that is still comfortable.
    Down,
    /// Glide up and hold the highest one.
    Up,
    Done,
}

/// Seconds over which a note must be steady to be taken as held.
pub const STEADY_SECS: f64 = 0.5;
/// Seconds a note must be held to count as an edge of the range (the page
/// asks for a second). Longer than [`STEADY_SECS`], so the turning point of
/// a slow glide that goes straight back is not taken for a held note.
pub const EDGE_SECS: f64 = 0.8;
/// Seconds the comfortable note must be held.
pub const COMFORT_SECS: f64 = 1.5;
/// How far back the drawn pitch goes.
pub const TRAIL_SECS: f64 = 12.0;
/// Microphone level under which nothing counts as sung (about -50 dBFS).
const QUIET: f32 = 0.003;
/// The pitch a frame is checked against: the median of this much of what
/// was just sung. A pause longer than `PHRASE_GAP` starts afresh.
const CONTEXT_SECS: f64 = 0.15;
const PHRASE_GAP: f64 = 0.25;
/// A held note may drift this far (semitones) between the start and the
/// end of [`STEADY_SECS`], each end averaged over [`DRIFT_SPAN_SECS`] (about
/// one vibrato cycle, so vibrato averages out): a glide slower than about
/// 0.8 semitones a second, nothing a singer would call a glide.
const MAX_DRIFT: f32 = 0.25;
const DRIFT_SPAN_SECS: f64 = 0.18;
/// Singing that can be followed without a break back to within this many
/// semitones of the comfortable note is the singer's own voice, however far
/// it goes from there: the pitch is believed as the tracker hears it.
const NEAR_COMFORT: f32 = 9.0;
/// The largest step between two estimates of one phrase that still counts
/// as following on (a glide through a short drop-out); anything bigger is a
/// break, after which the phrase is judged against the comfortable note.
const FOLLOW_STEP: f32 = 4.0;
/// A note sung without such a link (a phrase begun far away, or after a
/// break) further than this above or below the comfortable note is an
/// octave error of the tracker. A comfortable top lies within two octaves
/// even of a comfortable note picked at speaking height; a comfortable
/// bottom within an octave and a fifth of it (where a creaky voice gives
/// the tracker subharmonics).
const FURTHEST_ABOVE: f32 = 24.0;
const FURTHEST_BELOW: f32 = 19.0;

#[derive(Clone, Debug)]
struct Hold {
    start: f64,
    end: f64,
    values: Vec<f32>,
}

impl Hold {
    fn note(&self) -> HeldNote {
        let mut values = self.values.clone();
        HeldNote { start: self.start, secs: (self.end - self.start) as f32, midi: median(&mut values) }
    }
}

/// The guided range test, fed with live pitch estimates. It follows the
/// voice, corrects octave errors against what was sung just before, and
/// keeps only notes that are held steadily: the comfortable note for
/// [`COMFORT_SECS`], the edges for [`EDGE_SECS`].
#[derive(Clone, Debug)]
pub struct RangeTest {
    step: TestStep,
    now: f64,
    /// What is drawn: (seconds, corrected MIDI, or 0 where nothing was sung).
    trail: VecDeque<(f64, f32)>,
    /// Raw voiced pitches of the last moment, the reference for the next.
    context: VecDeque<(f64, f32)>,
    /// The last pitch believed (seconds, MIDI) and whether the phrase it
    /// belongs to can be followed back to the comfortable note.
    last: Option<(f64, f32, bool)>,
    hold: Option<Hold>,
    comfort: Option<f32>,
    comfort_at: Option<f64>,
    lowest: Option<HeldNote>,
    highest: Option<HeldNote>,
    corrected: usize,
}

impl Default for RangeTest {
    fn default() -> Self {
        Self::new()
    }
}

impl RangeTest {
    pub fn new() -> Self {
        RangeTest { step: TestStep::Comfort, now: 0.0, trail: VecDeque::new(), context: VecDeque::new(), last: None, hold: None, comfort: None, comfort_at: None, lowest: None, highest: None, corrected: 0 }
    }

    pub fn step(&self) -> TestStep {
        self.step
    }

    /// Time of the latest estimate, in the seconds it was given in.
    pub fn now(&self) -> f64 {
        self.now
    }

    pub fn comfort(&self) -> Option<f32> {
        self.comfort
    }

    /// When the comfortable note was found.
    pub fn comfort_at(&self) -> Option<f64> {
        self.comfort_at
    }

    /// The lowest note held so far in the glide down, including one being
    /// held right now once it has lasted long enough.
    pub fn lowest(&self) -> Option<HeldNote> {
        match (self.lowest, self.counting(TestStep::Down)) {
            (Some(a), Some(b)) => Some(if b.midi < a.midi { b } else { a }),
            (a, b) => a.or(b),
        }
    }

    pub fn highest(&self) -> Option<HeldNote> {
        match (self.highest, self.counting(TestStep::Up)) {
            (Some(a), Some(b)) => Some(if b.midi > a.midi { b } else { a }),
            (a, b) => a.or(b),
        }
    }

    /// The note being held right now and for how long, if any.
    pub fn holding(&self) -> Option<HeldNote> {
        self.hold.as_ref().map(Hold::note)
    }

    /// The pitch being sung right now (corrected), if any.
    pub fn current(&self) -> Option<f32> {
        self.trail.back().filter(|(t, m)| *m > 0.0 && self.now - t < 0.1).map(|(_, m)| *m)
    }

    pub fn trail(&self) -> impl Iterator<Item = &(f64, f32)> {
        self.trail.iter()
    }

    /// Frames moved by an octave because they did not fit what was sung
    /// around them.
    pub fn corrected(&self) -> usize {
        self.corrected
    }

    /// Whether the step has what it asks for, so the test can go on.
    pub fn step_done(&self) -> bool {
        match self.step {
            TestStep::Comfort => self.comfort.is_some(),
            TestStep::Down => self.lowest().is_some(),
            TestStep::Up => self.highest().is_some(),
            TestStep::Done => true,
        }
    }

    /// One pitch estimate, `secs` into the test.
    pub fn push(&mut self, secs: f64, frame: &PitchFrame) {
        if self.step == TestStep::Done {
            return;
        }
        self.now = secs;
        let heard = (frame.f0 > 0.0 && frame.confidence >= VOICED_CONFIDENCE && frame.rms >= QUIET).then(|| hz_to_midi(frame.f0));
        let believed = heard.and_then(|m| self.believe(secs, m));
        self.trail.push_back((secs, believed.unwrap_or(0.0)));
        while self.trail.front().map_or(false, |(t, _)| *t < secs - TRAIL_SECS) {
            self.trail.pop_front();
        }
        self.follow(secs, believed);
    }

    /// The pitch to believe for a raw estimate `m`: itself, or an octave
    /// moved when it jumps that far from the moment before and folding
    /// brings it back; nothing when it jumps elsewhere (a glitch). A real
    /// leap takes over as soon as it is most of the moment.
    ///
    /// Singing that goes on without a break from near the comfortable note
    /// is believed wherever it goes: that is how the test is sung (from the
    /// comfortable note down, and up), and a voice can reach two octaves
    /// and more that way. Only a note that cannot be followed back to it
    /// is checked against the comfortable note for an octave error.
    fn believe(&mut self, secs: f64, m: f32) -> Option<f32> {
        if self.context.back().map_or(false, |(t, _)| secs - t > PHRASE_GAP) {
            self.context.clear();
        }
        while self.context.front().map_or(false, |(t, _)| *t < secs - CONTEXT_SECS) {
            self.context.pop_front();
        }
        self.context.push_back((secs, m));
        // At the start of a phrase there is nothing to judge by yet: the
        // first two frames are taken as they come (an onset an octave off
        // then stays a blip of a frame instead of dragging the next frames
        // along with it).
        let reference = if self.context.len() < 3 {
            m
        } else {
            let mut near: Vec<f32> = self.context.iter().map(|(_, v)| *v).collect();
            median(&mut near)
        };
        let d = m - reference;
        let mut believed = if d.abs() <= 7.0 {
            m
        } else {
            let folded = m - 12.0 * (d / 12.0).round();
            if (folded - reference).abs() > 3.0 {
                return None;
            }
            self.corrected += 1;
            folded
        };
        // Can this be followed back to the comfortable note?
        let before = self.last.filter(|(t, _, _)| secs - t <= PHRASE_GAP);
        let follows = before.map_or(false, |(_, b, joined)| joined && (believed - b).abs() <= FOLLOW_STEP);
        let joined = follows || self.comfort.map_or(true, |c| (believed - c).abs() <= NEAR_COMFORT);
        if let (false, Some(c)) = (joined, self.comfort) {
            let d = believed - c;
            if d > FURTHEST_ABOVE || d < -FURTHEST_BELOW {
                self.corrected += 1;
                believed -= 12.0 * d.signum();
            }
        }
        self.last = Some((secs, believed, joined));
        Some(believed)
    }

    /// The pitch over the last [`STEADY_SECS`], if it was held there: sung
    /// most of the time, nearly all of it within 0.6 semitones of its
    /// median, and not drifting (see [`MAX_DRIFT`]), so a slow glide does
    /// not pass for a held note.
    fn steady(&self, secs: f64) -> Option<f32> {
        let window: Vec<(f64, f32)> = self.trail.iter().rev().take_while(|(t, _)| *t > secs - STEADY_SECS + 1e-6).copied().collect();
        if (window.len() as f64) < 0.9 * STEADY_SECS / HOP_SECS {
            return None;
        }
        let mut voiced: Vec<f32> = window.iter().map(|(_, m)| *m).filter(|m| *m > 0.0).collect();
        if (voiced.len() as f32) < 0.8 * window.len() as f32 {
            return None;
        }
        let centre = median(&mut voiced);
        if (voiced.iter().filter(|m| (*m - centre).abs() <= 0.6).count() as f32) < 0.85 * voiced.len() as f32 {
            return None;
        }
        // The mean of each end (the stray estimates left out).
        let end = |from: f64, to: f64| {
            let near: Vec<f32> = window.iter().filter(|(t, m)| *t >= from && *t < to && *m > 0.0 && (*m - centre).abs() <= 0.6).map(|(_, m)| *m).collect();
            (!near.is_empty()).then(|| near.iter().sum::<f32>() / near.len() as f32)
        };
        let start = secs - STEADY_SECS + 1e-6;
        let (Some(first), Some(last)) = (end(start, start + DRIFT_SPAN_SECS), end(secs - DRIFT_SPAN_SECS + 1e-6, secs + 1e-6)) else { return None };
        if (last - first).abs() > MAX_DRIFT {
            return None;
        }
        Some(centre)
    }

    fn follow(&mut self, secs: f64, believed: Option<f32>) {
        match (self.steady(secs), self.hold.as_mut()) {
            (Some(centre), Some(hold)) if (centre - hold.note().midi).abs() <= 0.6 => {
                hold.end = secs;
                if let Some(m) = believed {
                    hold.values.push(m);
                }
            }
            (Some(_), _) => {
                self.close_hold();
                let values = self.trail.iter().filter(|(t, m)| *t > secs - STEADY_SECS + 1e-6 && *m > 0.0).map(|(_, m)| *m).collect();
                self.hold = Some(Hold { start: secs - STEADY_SECS, end: secs, values });
            }
            (None, Some(_)) => self.close_hold(),
            (None, None) => {}
        }
        if self.step == TestStep::Comfort {
            if let Some(note) = self.holding().filter(|n| n.secs as f64 >= COMFORT_SECS - 1e-6) {
                self.comfort = Some(note.midi);
                self.comfort_at = Some(secs);
                self.hold = None;
                self.step = TestStep::Down;
            }
        }
    }

    /// The note held right now, when it counts for `step`.
    fn counting(&self, step: TestStep) -> Option<HeldNote> {
        (self.step == step).then(|| self.holding()).flatten().filter(|n| self.counts(n))
    }

    /// Whether a held note counts for the step: long enough, and at least a
    /// semitone away from the comfortable note on the side the step is
    /// about (so going on holding that note does not count as an edge).
    fn counts(&self, note: &HeldNote) -> bool {
        let comfort = self.comfort.unwrap_or(note.midi);
        note.secs as f64 >= EDGE_SECS - 1e-6
            && match self.step {
                TestStep::Down => note.midi <= comfort - 1.0,
                TestStep::Up => note.midi >= comfort + 1.0,
                _ => false,
            }
    }

    fn close_hold(&mut self) {
        let Some(note) = self.hold.take().map(|h| h.note()) else { return };
        if !self.counts(&note) {
            return;
        }
        match self.step {
            TestStep::Down if self.lowest.map_or(true, |l| note.midi < l.midi) => self.lowest = Some(note),
            TestStep::Up if self.highest.map_or(true, |h| note.midi > h.midi) => self.highest = Some(note),
            _ => {}
        }
    }

    /// Go on to the next step (once this one has what it needs).
    pub fn next(&mut self) {
        if !self.step_done() {
            return;
        }
        self.close_hold();
        self.forget_phrase();
        self.step = match self.step {
            TestStep::Comfort => TestStep::Down,
            TestStep::Down => TestStep::Up,
            TestStep::Up | TestStep::Done => TestStep::Done,
        };
    }

    /// Forget what this step found and sing it again.
    pub fn redo(&mut self) {
        self.hold = None;
        self.forget_phrase();
        match self.step {
            TestStep::Comfort => {}
            TestStep::Down => self.lowest = None,
            TestStep::Up => self.highest = None,
            TestStep::Done => {
                self.highest = None;
                self.step = TestStep::Up;
            }
        }
    }

    /// Back to the step before. The glide steps hang on the comfortable
    /// note, so going back to it forgets them too; back from the glide up,
    /// what both glides found is kept (the singer may better the low note,
    /// and the high one is still there on coming back).
    pub fn back(&mut self) {
        self.hold = None;
        self.forget_phrase();
        match self.step {
            TestStep::Comfort | TestStep::Done => {}
            TestStep::Down => {
                (self.comfort, self.comfort_at, self.lowest, self.highest) = (None, None, None, None);
                self.step = TestStep::Comfort;
            }
            TestStep::Up => self.step = TestStep::Down,
        }
    }

    fn forget_phrase(&mut self) {
        self.context.clear();
        self.last = None;
    }

    /// Lowest, highest and most comfortable note, once the test is done.
    pub fn result(&self) -> Option<(f32, f32, f32)> {
        if self.step != TestStep::Done {
            return None;
        }
        let (comfort, low, high) = (self.comfort?, self.lowest?.midi, self.highest?.midi);
        Some((low.min(comfort), high.max(comfort), comfort))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_dsp::pitch::midi_to_hz;

    /// A live pitch stream on the 10 ms grid: `shape(t)` gives the sung
    /// MIDI note at `t` seconds (or None for silence).
    fn stream(test: &mut RangeTest, from: f64, secs: f64, shape: impl Fn(f64) -> Option<f32>) -> f64 {
        let n = (secs / HOP_SECS).round() as usize;
        for i in 0..n {
            let t = from + i as f64 * HOP_SECS;
            let frame = match shape(t - from) {
                Some(m) => PitchFrame { f0: midi_to_hz(m), confidence: 0.95, rms: 0.05 },
                None => PitchFrame { f0: 0.0, confidence: 0.1, rms: 0.0005 },
            };
            test.push(t, &frame);
        }
        from + n as f64 * HOP_SECS
    }

    /// Every 7th frame an octave off (alternately up and down), and every
    /// 23rd a burst of three frames a fifth plus an octave off: what a
    /// tracker does on a breathy or rough voice.
    fn glitchy(t: f64, m: f32) -> f32 {
        let i = (t / HOP_SECS).round() as i64;
        if i % 23 < 3 && i > 30 {
            m - 19.0
        } else if i % 7 == 0 {
            m + if i % 14 == 0 { 12.0 } else { -12.0 }
        } else {
            m
        }
    }

    fn vibrato(t: f64, m: f32) -> f32 {
        m + 0.3 * (std::f64::consts::TAU * 5.5 * t).sin() as f32
    }

    #[test]
    fn the_comfortable_note_is_found_through_octave_glitches_and_vibrato() {
        let mut test = RangeTest::new();
        // A scoop up to the note, then 1.8 s on E3 with vibrato.
        stream(&mut test, 0.0, 2.1, |t| Some(if t < 0.2 { 50.0 + 2.0 * (t / 0.2) as f32 } else { glitchy(t, vibrato(t, 52.0)) }));
        assert_eq!(test.step(), TestStep::Down, "held long enough");
        let comfort = test.comfort().unwrap();
        assert!((comfort - 52.0).abs() < 0.15, "{comfort}");
        assert!(test.corrected() > 10, "octave errors were folded back: {}", test.corrected());
    }

    #[test]
    fn glides_count_only_where_a_note_is_held() {
        let mut test = RangeTest::new();
        let mut t = stream(&mut test, 0.0, 1.8, |_| Some(55.0));
        assert_eq!(test.step(), TestStep::Down);
        // Glide down from G3 at 4 semitones a second to C3, hold C3 for
        // 1 s, then a short 0.3 s dip to A2 that is not held.
        t = stream(&mut test, t, 0.4, |_| None);
        t = stream(&mut test, t, 1.75, |x| Some(glitchy(x, 55.0 - 4.0 * x as f32)));
        t = stream(&mut test, t, 1.0, |x| Some(glitchy(x, vibrato(x, 48.0))));
        t = stream(&mut test, t, 0.3, |_| Some(45.0));
        t = stream(&mut test, t, 0.5, |_| None);
        let low = test.lowest().unwrap();
        assert!((low.midi - 48.0).abs() < 0.15, "{low:?}");
        assert!(low.secs as f64 >= EDGE_SECS);
        test.next();
        assert_eq!(test.step(), TestStep::Up);
        // Up: glide to E4, hold 1 s, then a 0.25 s squeak at B4.
        t = stream(&mut test, t, 2.25, |x| Some(glitchy(x, 55.0 + 4.0 * x as f32)));
        t = stream(&mut test, t, 1.0, |x| Some(glitchy(x, vibrato(x, 64.0))));
        t = stream(&mut test, t, 0.25, |_| Some(71.0));
        stream(&mut test, t, 0.3, |_| None);
        let high = test.highest().unwrap();
        assert!((high.midi - 64.0).abs() < 0.15, "{high:?}");
        test.next();
        let (lo, hi, comfort) = test.result().unwrap();
        assert!((lo - 48.0).abs() < 0.15 && (hi - 64.0).abs() < 0.15 && (comfort - 55.0).abs() < 0.15, "{lo} {hi} {comfort}");
    }

    #[test]
    fn a_slow_glide_is_not_a_held_note_and_a_short_one_is_not_enough() {
        let mut test = RangeTest::new();
        let t = stream(&mut test, 0.0, 1.8, |_| Some(57.0));
        // Down at 2 semitones a second all the way, never stopping.
        let t = stream(&mut test, t, 3.0, |x| Some(57.0 - 2.0 * x as f32));
        assert!(test.lowest().is_none(), "{:?}", test.lowest());
        // Held, but only 0.6 s.
        stream(&mut test, t, 0.6, |_| Some(50.0));
        assert!(test.lowest().is_none());
        assert!(!test.step_done());
        test.next();
        assert_eq!(test.step(), TestStep::Down, "cannot go on without a low note");
    }

    #[test]
    fn a_glide_slower_than_a_semitone_a_second_is_still_a_glide() {
        for (speed, wobble) in [(1.0f32, true), (1.25, true), (1.0, false), (1.25, false)] {
            let sung = |x: f64, m: f32| if wobble { vibrato(x, m) } else { m };
            // Straight down, never stopping.
            let mut test = RangeTest::new();
            let t = stream(&mut test, 0.0, 1.8, |_| Some(57.0));
            stream(&mut test, t, 6.0, |x| Some(sung(x, 57.0 - speed * x as f32)));
            assert!(test.lowest().is_none(), "{speed} st/s straight down: {:?}", test.lowest());
            // Down to E3 and straight back up: the turn is not a held note.
            let mut test = RangeTest::new();
            let t = stream(&mut test, 0.0, 1.8, |_| Some(57.0));
            let turn = 5.0 / speed as f64;
            let t = stream(&mut test, t, 2.0 * turn, |x| Some(sung(x, 52.0 + speed * (x - turn).abs() as f32)));
            stream(&mut test, t, 0.5, |_| None);
            assert!(test.lowest().is_none(), "{speed} st/s down and up: {:?}", test.lowest());
        }
        // A held note that sags a little (a third of a semitone a second)
        // with a wide vibrato is still held.
        let mut test = RangeTest::new();
        let t = stream(&mut test, 0.0, 1.8, |_| Some(57.0));
        let t = stream(&mut test, t, 0.4, |_| None);
        stream(&mut test, t, 1.2, |x| Some(50.0 - 0.33 * x as f32 + 0.5 * (std::f64::consts::TAU * 5.0 * x).sin() as f32));
        let low = test.lowest().expect("held");
        assert!((low.midi - 49.8).abs() < 0.25, "{low:?}");
    }

    #[test]
    fn a_note_held_an_octave_off_is_taken_back_to_the_voice() {
        let mut test = RangeTest::new();
        let t = stream(&mut test, 0.0, 1.8, |_| Some(57.0));
        // A whole held low note tracked an octave too low (a subharmonic):
        // C2 for a comfortable A3 is an octave and a half below.
        let t = stream(&mut test, t, 1.0, |_| Some(36.0));
        stream(&mut test, t, 0.3, |_| None);
        let low = test.lowest().unwrap();
        assert!((low.midi - 48.0).abs() < 0.01, "folded back towards the comfortable note: {low:?}");
        // Redoing the step forgets it.
        test.redo();
        assert!(test.lowest().is_none());
    }

    #[test]
    fn a_creaky_low_note_tracked_an_octave_down_mid_glide_is_folded_back() {
        let mut test = RangeTest::new();
        let t = stream(&mut test, 0.0, 1.8, |_| Some(57.0));
        let t = stream(&mut test, t, 0.4, |_| None);
        // Down to C3, and there the tracker locks onto a subharmonic (C2)
        // for the whole held note.
        let t = stream(&mut test, t, 2.25, |x| Some(57.0 - 4.0 * x as f32));
        let t = stream(&mut test, t, 1.2, |_| Some(36.0));
        stream(&mut test, t, 0.3, |_| None);
        let low = test.lowest().unwrap();
        assert!((low.midi - 48.0).abs() < 0.01, "{low:?}");
    }

    /// Comfortable note, a glide down to `low` held, a glide up to `high`
    /// held, each glide starting from the comfortable note: the test as the
    /// page asks for it, with the tracker's octave slips.
    fn sing_the_test(comfort: f32, low: f32, high: f32) -> RangeTest {
        let mut test = RangeTest::new();
        let mut t = stream(&mut test, 0.0, 1.8, |x| Some(glitchy(x, vibrato(x, comfort))));
        assert_eq!(test.step(), TestStep::Down);
        t = stream(&mut test, t, 0.4, |_| None);
        let down = (comfort - low) as f64 / 4.0;
        t = stream(&mut test, t, down, |x| Some(glitchy(x, comfort - 4.0 * x as f32)));
        t = stream(&mut test, t, 1.2, |x| Some(glitchy(x, vibrato(x, low))));
        t = stream(&mut test, t, 0.4, |_| None);
        test.next();
        assert_eq!(test.step(), TestStep::Up, "a low note was found");
        let up = (high - comfort) as f64 / 5.0;
        t = stream(&mut test, t, up, |x| Some(glitchy(x, comfort + 5.0 * x as f32)));
        t = stream(&mut test, t, 1.2, |x| Some(glitchy(x, vibrato(x, high))));
        stream(&mut test, t, 0.4, |_| None);
        test.next();
        test
    }

    #[test]
    fn a_top_two_octaves_above_a_comfortable_note_sung_low_is_kept() {
        // A low male voice that picks its comfortable note at speaking
        // height (B2) and reaches G4: 20 semitones above it.
        let (lo, hi, comfort) = sing_the_test(47.0, 40.0, 67.0).result().unwrap();
        assert!((lo - 40.0).abs() < 0.15 && (hi - 67.0).abs() < 0.15 && (comfort - 47.0).abs() < 0.15, "{lo} {hi} {comfort}");
        // A woman speaking around A3 who sings up to A5: two octaves.
        let (lo, hi, _) = sing_the_test(57.0, 50.0, 81.0).result().unwrap();
        assert!((lo - 50.0).abs() < 0.15 && (hi - 81.0).abs() < 0.15, "{lo} {hi}");
        // A top attacked afresh after a breath, not glided to, 22 semitones
        // above the comfortable note: kept too.
        let mut test = RangeTest::new();
        let t = stream(&mut test, 0.0, 1.8, |_| Some(47.0));
        let t = stream(&mut test, t, 0.4, |_| None);
        let t = stream(&mut test, t, 1.2, |x| Some(vibrato(x, 42.0)));
        stream(&mut test, t, 0.4, |_| None);
        test.next();
        let at = test.now() + 0.5;
        let t = stream(&mut test, at, 1.2, |x| Some(vibrato(x, 69.0)));
        stream(&mut test, t, 0.4, |_| None);
        assert!((test.highest().unwrap().midi - 69.0).abs() < 0.15, "{:?}", test.highest());
        // Attacked afresh 31 semitones above: the tracker heard an octave
        // too high.
        test.redo();
        let at = test.now() + 0.5;
        let t = stream(&mut test, at, 1.2, |_| Some(78.0));
        stream(&mut test, t, 0.4, |_| None);
        assert!((test.highest().unwrap().midi - 66.0).abs() < 0.01, "{:?}", test.highest());
    }

    #[test]
    fn going_back_to_the_comfortable_note_starts_the_glides_afresh() {
        let mut test = sing_the_test(52.0, 45.0, 64.0);
        assert_eq!(test.step(), TestStep::Done);
        // From the glide up back to the glide down: both edges are kept.
        let mut test2 = RangeTest::new();
        let t = stream(&mut test2, 0.0, 1.8, |_| Some(52.0));
        let t = stream(&mut test2, t, 0.4, |_| None);
        let t = stream(&mut test2, t, 1.2, |_| Some(47.0));
        stream(&mut test2, t, 0.4, |_| None);
        test2.next();
        assert_eq!(test2.step(), TestStep::Up);
        test2.back();
        assert_eq!(test2.step(), TestStep::Down);
        assert!((test2.lowest().unwrap().midi - 47.0).abs() < 0.01);
        // From the glide down back to the comfortable note: sung again.
        test2.back();
        assert_eq!(test2.step(), TestStep::Comfort);
        assert!(test2.comfort().is_none() && test2.lowest().is_none());
        let at = test2.now() + 0.5;
        let t = stream(&mut test2, at, 1.8, |_| Some(50.0));
        assert_eq!(test2.step(), TestStep::Down);
        assert!((test2.comfort().unwrap() - 50.0).abs() < 0.01);
        stream(&mut test2, t, 0.1, |_| None);
        // The result page goes nowhere back.
        test.back();
        assert_eq!(test.step(), TestStep::Done);
    }

    #[test]
    fn an_onset_an_octave_off_does_not_drag_the_next_frames_along() {
        let mut test = RangeTest::new();
        // A phrase whose first frame the tracker got an octave too high.
        stream(&mut test, 0.0, 0.5, |x| Some(if x < 0.005 { 67.0 } else { 55.0 }));
        let believed: Vec<f32> = test.trail().filter(|(_, m)| *m > 0.0).map(|(_, m)| *m).collect();
        assert_eq!(believed.len(), 50);
        assert!(believed[1..].iter().all(|m| (m - 55.0).abs() < 0.01), "{believed:?}");
    }

    #[test]
    fn a_held_note_on_the_wrong_side_does_not_count() {
        let mut test = RangeTest::new();
        let t = stream(&mut test, 0.0, 1.8, |_| Some(55.0));
        // In the glide-down step a note above the comfortable one is held.
        stream(&mut test, t, 1.0, |_| Some(60.0));
        assert!(test.lowest().is_none());
    }

    /// A melody track of (MIDI, seconds) notes with 50 ms gaps between them.
    fn melody(notes: &[(f32, f64)]) -> PitchTrack {
        let mut midi = vec![0.0; 20];
        for (m, secs) in notes {
            midi.extend(std::iter::repeat(*m).take((secs / 0.01).round() as usize));
            midi.extend([0.0; 5]);
        }
        PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }
    }

    #[test]
    fn a_melodys_range_keeps_a_climax_and_drops_octave_glitches() {
        // Verses between C4 and G4, a climax on C5 held twice for half a
        // second, a short note tracked an octave too high (an E5 between
        // two E4s) and a 0.08 s blip down at C3.
        let mut notes = Vec::new();
        for _ in 0..6 {
            notes.extend([(60.0, 0.5), (62.0, 0.3), (64.0, 0.4), (76.0, 0.2), (64.0, 0.4), (65.0, 0.3), (67.0, 0.6), (48.0, 0.08), (64.0, 0.5)]);
        }
        notes.extend([(72.0, 0.5), (67.0, 0.4), (72.0, 0.5)]);
        let range = melody_range(&melody(&notes)).unwrap();
        assert_eq!((range.low, range.high), (60.0, 72.0), "{range:?}");
        assert!(range.core_low >= 60.0 && range.core_high <= 67.0, "{range:?}");
        // Too little melody: no range.
        assert!(melody_range(&melody(&[(60.0, 2.0), (62.0, 2.0)])).is_none());
    }

    #[test]
    fn takes_give_a_range_only_from_enough_held_singing() {
        let take = melody(&[(50.0, 1.0), (52.0, 2.0), (55.0, 3.0), (57.0, 3.0), (59.0, 2.0), (62.0, 1.0), (55.0, 3.0), (52.0, 3.0), (57.0, 3.0), (66.0, 0.3)]);
        let notes = sung_notes(&take);
        assert_eq!(notes.len(), 10);
        let range = sung_range(&notes).unwrap();
        // The 0.3 s top note is under the 0.75 s needed at an edge.
        assert_eq!((range.low, range.high), (50.0, 62.0), "{range:?}");
        assert!(sung_range(&notes[..3]).is_none(), "six seconds are not enough");
    }

    #[test]
    fn a_takes_range_is_not_stretched_by_octave_errors() {
        // Phrases between D3 and A3. In each, one note the tracker heard an
        // octave off (G4 or G2 for a G3, 3 s of them in all: more than an
        // edge needs), and single frames jumping an octave all along.
        let mut notes = Vec::new();
        for i in 0..8 {
            notes.extend([(50.0, 1.0), (52.0, 0.8), (55.0, 1.2)]);
            notes.push(if i % 2 == 0 { (67.0, 0.4) } else { (43.0, 0.35) });
            notes.extend([(55.0, 0.8), (57.0, 1.0), (53.0, 0.9)]);
        }
        let mut track = melody(&notes);
        for i in (100..track.midi.len()).step_by(37) {
            if track.midi[i] > 0.0 {
                track.midi[i] += if i % 2 == 0 { 12.0 } else { -12.0 };
            }
        }
        let range = sung_range(&sung_notes(&track)).unwrap();
        assert_eq!((range.low, range.high), (50.0, 57.0), "{range:?}");
    }

    fn song(low: f32, high: f32) -> NoteRange {
        let core = (high - low) * 0.2;
        NoteRange { low, high, core_low: low + core, core_high: high - core, held_secs: 60.0 }
    }

    #[test]
    fn the_original_key_is_kept_when_it_fits() {
        let advice = recommend_key((48.0, 67.0), &song(50.0, 62.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::Good, 0, 0));
        // At the very edge, within the half-semitone tolerance.
        let advice = recommend_key((48.0, 67.0), &song(47.6, 67.4), 6);
        assert_eq!((advice.fit, advice.shift), (Fit::Good, 0));
    }

    #[test]
    fn a_high_song_is_lowered_and_a_low_one_raised_by_the_smallest_change() {
        // C3–G4 singer, song G3–A#4: three semitones down.
        let advice = recommend_key((48.0, 67.0), &song(55.0, 70.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::High, -3, 0));
        assert_eq!((advice.low, advice.high), (52.0, 67.0));
        // Song G#2–A#3: four up.
        let advice = recommend_key((48.0, 67.0), &song(44.0, 58.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::Low, 4, 0));
    }

    #[test]
    fn another_octave_is_chosen_when_it_saves_a_big_key_change() {
        // A3–E5 singer, a man's song C3–E4: the same key an octave up.
        let advice = recommend_key((57.0, 76.0), &song(48.0, 64.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::Good, 0, 1));
        // C3–G4 singer, a song G#3–B4: four down in its octave, or four up
        // an octave lower; the same change in the original octave wins.
        let advice = recommend_key((48.0, 67.0), &song(56.0, 71.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::High, -4, 0));
        // Song C4–D#5 for the same singer: no key change of six or less
        // fits in its octave; an octave lower it fits as it is.
        let advice = recommend_key((48.0, 67.0), &song(60.0, 75.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::Good, 0, -1));
        assert_eq!((advice.low, advice.high), (48.0, 63.0));
        // C3–C4 singer, song B3–A#4: an octave lower and a semitone up.
        // The song is written too high for this voice, and that is what
        // the label says, whichever way the key itself moves.
        let advice = recommend_key((48.0, 60.0), &song(59.0, 70.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::High, 1, -1));
        // And the other way: C4–C5 singer, song D3–D4, an octave up and
        // two semitones down.
        let advice = recommend_key((60.0, 72.0), &song(50.0, 62.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::Low, -2, 1));
    }

    #[test]
    fn a_song_wider_than_the_voice_keeps_its_core_inside() {
        // C3–G4 singer, song A2–C5 whose verses sit in D3–F#4: two down
        // keeps the verses inside and shares out the rest, three semitones
        // over the top and five under the bottom (a low note gets quiet, a
        // high one strains), rather than all eight under the bottom.
        let wide = song(45.0, 72.0);
        let advice = recommend_key((48.0, 67.0), &wide, 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::Wide, -2, 0), "{advice:?}");
        assert!(wide.core_low - 2.0 >= 48.0 && wide.core_high - 2.0 <= 67.0);
        assert!(!advice.fit.suits());
        // Verses low in a wide song (A#2–G#3): raising it to get them in
        // would take the climax far over the top; a semitone down shares
        // out what does not fit.
        let low_core = NoteRange { low: 45.0, high: 72.0, core_low: 46.0, core_high: 56.0, held_secs: 60.0 };
        let advice = recommend_key((48.0, 67.0), &low_core, 6);
        assert_eq!((advice.fit, advice.shift), (Fit::Wide, -1), "{advice:?}");
        // A melody that dwells on both its extremes (the core nearly as
        // wide as the song), ten semitones wider than the voice: four over
        // the top and six under, not all ten under the bottom.
        let both = NoteRange { low: 44.0, high: 73.0, core_low: 45.0, core_high: 72.0, held_secs: 60.0 };
        let advice = recommend_key((48.0, 67.0), &both, 6);
        assert_eq!((advice.fit, advice.shift), (Fit::Wide, -2), "{advice:?}");
        assert_eq!((advice.high - 67.0, 48.0 - advice.low), (4.0, 6.0));
    }

    #[test]
    fn a_song_out_of_reach_of_every_key_is_said_to_be() {
        // C2–D3 singer, song A4–A#5: even six down and an octave down it
        // sits above the voice. The closest is given, and it does not suit.
        let advice = recommend_key((36.0, 50.0), &song(69.0, 82.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::TooHigh, -6, -1));
        assert!(!advice.fit.suits());
        // And a bass song for a high voice.
        let advice = recommend_key((69.0, 84.0), &song(36.0, 48.0), 6);
        assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::TooLow, 6, 1));
        assert!(!advice.fit.suits());
        assert!(Fit::Good.suits() && Fit::High.suits() && Fit::Low.suits());
    }
}
