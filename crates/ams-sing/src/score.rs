//! Scoring a sung take against the reference melody.
//!
//! Every number comes from comparing two measured pitch curves; nothing is
//! random and nothing is padded. Where there is too little to compare, the
//! result says so instead of producing a score.
//!
//! What is deliberately *not* penalised:
//! * singing an octave (or two) away from the original,
//! * singing in another key, when the caller passes the transposition,
//! * vibrato, scoops and glides: what is compared is the pitch each curve
//!   settles on (see [`settled`]), and at a change of note either note counts,
//! * coming in early or late does not also count as "wrong notes": pitch is
//!   judged after aligning each line, and timing is reported separately,
//! * a delay every line shares, when the caller asks for it: that is the
//!   sound card or the headphones, not the singer.
//!
//! What earns nothing by itself: making a sound. Being on time, holding
//! notes and singing all of the line count as far as the line follows the
//! melody's ups and downs ([`Parts`]), so humming one note does not score.
//!
//! What is not judged at all: a line the original speaks ([`spoken`]), whose
//! pitch never settles, so that there is no note to hit; and a line the take
//! does not reach, because it began later in the song or was stopped before.

use ams_dsp::pitch::PitchTrack;
use ams_project::LyricLine;

#[derive(Clone, Copy, Debug)]
pub struct ScoreOptions {
    /// Semitones the singer is expected to be above the reference (the
    /// karaoke key-change setting). Octaves never matter.
    pub key_shift: f32,
    /// Full credit within this many cents...
    pub full_credit_cents: f32,
    /// ...falling linearly to none at this many.
    pub no_credit_cents: f32,
    /// Do not hold a delay that all lines share against the singer.
    pub forgive_delay: bool,
}

impl Default for ScoreOptions {
    fn default() -> Self {
        ScoreOptions { key_shift: 0.0, full_credit_cents: 25.0, no_credit_cents: 150.0, forgive_delay: false }
    }
}

/// Weights of the five dimensions in a line's (and the overall) score.
/// A line without a long note has no breath measurement; its other four
/// weights are scaled up to fill the gap.
pub const WEIGHT_PITCH: f32 = 0.50;
pub const WEIGHT_RHYTHM: f32 = 0.18;
pub const WEIGHT_STABILITY: f32 = 0.10;
pub const WEIGHT_BREATH: f32 = 0.10;
pub const WEIGHT_COVERAGE: f32 = 0.12;

/// A reference note at least this long counts as a "long note" for breath.
const LONG_NOTE_SECS: f64 = 0.6;

/// Changes whenever the same take would get another score: scores kept from
/// an earlier version are not compared with new ones.
pub const SCORE_VERSION: u32 = 3;

/// The dimensions of a line as they count, each 0..=1, and how much they
/// weigh in the take.
#[derive(Clone, Copy, Debug, Default)]
pub struct Parts {
    pub pitch: f32,
    pub rhythm: f32,
    pub stability: f32,
    pub breath: f32,
    pub coverage: f32,
    /// Frames of reference melody, and those in the second halves of long
    /// notes.
    pub frames: usize,
    pub held: usize,
}

impl Parts {
    /// 0..=100.
    fn score(&self) -> f32 {
        let rest = WEIGHT_PITCH * self.pitch + WEIGHT_RHYTHM * self.rhythm + WEIGHT_STABILITY * self.stability + WEIGHT_COVERAGE * self.coverage;
        if self.held > 0 { 100.0 * (rest + WEIGHT_BREATH * self.breath) } else { 100.0 * rest / (1.0 - WEIGHT_BREATH) }
    }
}

#[derive(Clone, Debug)]
pub struct LineScore {
    pub start: f64,
    pub end: f64,
    pub text: String,
    /// 0..=100, or `None` when the reference has no melody here to judge by
    /// or the line was not recorded.
    pub score: Option<f32>,
    /// Whether the take reaches over the whole line.
    pub recorded: bool,
    pub parts: Parts,
    /// Share of the line's melody frames sung within the full-credit tolerance.
    pub pitch_accuracy: f32,
    /// Median deviation in cents; negative = flat.
    pub mean_cents: Option<f32>,
    /// How late (+) or early (-) the line was sung, in milliseconds, a
    /// forgiven delay not counted.
    pub timing_ms: Option<f32>,
    /// Spread of the pitch error around its median, in cents.
    pub stability_cents: Option<f32>,
    /// Share of the line's melody frames during which anything was sung.
    pub coverage: f32,
    /// Breath: how much of the second half of each long note (0.6 s or more)
    /// was still being sung, 0..=1. `None` when the line has no long note.
    pub breath: Option<f32>,
    /// Observations for this line, as measured.
    pub notes: Vec<Advice>,
    /// The same in plain Chinese.
    pub advice: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Score {
    /// 0..=100; `None` when there was not enough to compare.
    pub total: Option<f32>,
    pub pitch: f32,
    pub rhythm: f32,
    pub stability: f32,
    /// 0..=100; `None` when the song has no long notes to hold.
    pub breath: Option<f32>,
    pub coverage: f32,
    pub lines: Vec<LineScore>,
    /// Seconds of reference melody that were compared.
    pub compared_secs: f64,
    /// Seconds there are to compare in all lines, recorded or not.
    pub melody_secs: f64,
    /// How late (+) or early (-) all lines were sung alike, in milliseconds:
    /// not held against the singer.
    pub delay_ms: Option<f32>,
}

const LAG_RANGE_SECS: f64 = 0.4;
/// A line needs at least this much reference melody to be judged.
const MIN_LINE_MELODY_SECS: f64 = 0.2;
/// A take may begin this much after a line does, or stop this much before
/// its last note is over, and the line still counts as recorded.
const CUT_SECS: f64 = 0.3;
/// A take needs at least this much in total for an overall score.
const MIN_TOTAL_MELODY_SECS: f64 = 3.0;

fn wrapped_cents(sung: f32, reference: f32, key_shift: f32) -> f32 {
    let d = sung - reference - key_shift;
    (d - 12.0 * (d / 12.0).round()) * 100.0
}

fn ramp(value: f32, full: f32, none: f32) -> f32 {
    ((none - value) / (none - full)).clamp(0.0, 1.0)
}

fn median(values: &mut [f32]) -> f32 {
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

/// Lines to judge: the lyric lines if there are any, otherwise the phrases
/// of the reference melody (voiced stretches separated by 0.4 s or more).
/// Each is (start, end, text) in song seconds.
pub fn judged_lines(reference: &PitchTrack, lines: Option<&[LyricLine]>) -> Vec<(f64, f64, String)> {
    segments(reference, lines)
}

/// A pause this long in the reference ends a line that has no end of its own.
const INTERLUDE_SECS: f64 = 2.0;

/// Where a line without an end of its own stops, at the latest at `limit`
/// (the next line, or the last sound of the reference).
///
/// The reference is the separated voice, and in an interlude or an outro it
/// still carries a little of the instruments. Counted into the line before,
/// that would be shown as notes to sing and judged as notes missed. So the
/// line stops where its singing pauses for [`INTERLUDE_SECS`]. Bound the
/// duration by the words, allowing a single continuously held vowel.
fn sung_until(reference: &PitchTrack, line: &LyricLine, limit: f64) -> f64 {
    // Slow singing with long held notes: a second and a half a syllable,
    // and four seconds over.
    let longest = (crate::place::syllables(&line.text) as f64 * 1.5 + 4.0).max(8.0);
    let cap = limit.min(line.start + longest);
    let frame = |t: f64| (((t - reference.offset_secs) / reference.hop_secs).round().max(0.0) as usize).min(reference.len());
    let mut sung: Option<usize> = None;
    let mut voiced = 0;
    for i in frame(line.start)..frame(cap) {
        if reference.midi[i] > 0.0 {
            voiced += 1;
            sung = Some(i);
        } else if let Some(last) = sung {
            if (i - last) as f64 * reference.hop_secs >= INTERLUDE_SECS {
                // A short false onset followed by a rest cannot be a scored
                // phrase. Do not lose the real entrance after it.
                if voiced as f64 * reference.hop_secs >= MIN_LINE_MELODY_SECS {
                    return (reference.time(last + 1) + 0.3).min(cap);
                }
                sung = None;
                voiced = 0;
            }
        }
    }
    // A held vowel or hum can outlast the word-count estimate. Only extend
    // an uninterrupted, stable pitch carried from the start of this line.
    if cap < limit {
        let start = frame(line.start);
        let at = frame(cap);
        if let Some(first) = (start..at).find(|&i| reference.midi[i] > 0.) {
            let held = |i: usize| (reference.midi[i] - reference.midi[first]).abs() <= 1.2;
            if reference.time(first) - line.start < 1. && (first..at).all(held) {
                let stop = (at..frame(limit)).find(|&i| !held(i)).unwrap_or(frame(limit));
                return reference.time(stop).clamp(cap, limit);
            }
        }
    }
    cap
}

fn segments(reference: &PitchTrack, lines: Option<&[LyricLine]>) -> Vec<(f64, f64, String)> {
    if let Some(lines) = lines.filter(|l| !l.is_empty()) {
        return lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                // Don't count overlapping subtitle lines twice.
                let end = match (l.end, lines.get(i + 1).map(|n| n.start)) {
                    // LRC imports (including already saved projects) store
                    // the next timestamp in place of a missing line end.
                    (Some(stop), Some(limit)) if stop == limit => sung_until(reference, l, limit),
                    (Some(stop), Some(limit)) => stop.min(limit),
                    (Some(stop), None) => stop,
                    // A file without line ends (most .lrc files): the line
                    // lasts as long as it is sung, not through the
                    // interlude or the outro that follows it.
                    (None, Some(limit)) => sung_until(reference, l, limit),
                    (None, None) => reference.midi.iter().rposition(|m| *m > 0.0)
                        .map_or(l.start + 8.0, |i| sung_until(reference, l, reference.time(i + 1)).max(l.start + 0.2)),
                };
                (l.start, end.max(l.start), l.text.clone())
            })
            .collect();
    }
    let gap = (0.4 / reference.hop_secs).round() as usize;
    let mut out = Vec::new();
    let mut start = None;
    let mut last_voiced = 0;
    for (i, m) in reference.midi.iter().enumerate() {
        if *m > 0.0 {
            if start.is_none() {
                start = Some(i);
            }
            last_voiced = i;
        } else if let Some(s) = start {
            if i - last_voiced >= gap {
                out.push((reference.time(s), reference.time(last_voiced + 1), String::new()));
                start = None;
            }
        }
    }
    if let Some(s) = start {
        out.push((reference.time(s), reference.time(last_voiced + 1), String::new()));
    }
    out
}

// Exact standalone cues only. Empty labels are also used by melody-only
// practice and are intentionally singable.
fn instrumental_cue(text: &str) -> bool {
    let name = text.trim_matches(|c: char| c.is_whitespace() || "[]【】()（）<>".contains(c));
    matches!(name, "前奏" | "间奏" | "間奏" | "尾奏" | "纯音乐" | "純音樂" | "伴奏" | "간주" | "전주" | "후주")
        || ["intro", "instrumental", "interlude", "outro"].iter().any(|label| name.eq_ignore_ascii_case(label))
        || (!name.is_empty() && name.chars().all(|c| c.is_whitespace() || "♩♪♫♬🎵🎶".contains(c)))
}

// A single selection rule for the live display, practice and final score.
// Visit just the frames of the phrase. Keep boundaries exact even when
// the reference clock has a fractional offset.
fn melody_frames(reference: &PitchTrack, start: f64, end: f64, text: &str) -> Vec<usize> {
    if instrumental_cue(text) { return Vec::new(); }
    let frame = |t: f64| (((t - reference.offset_secs) / reference.hop_secs).floor() as usize).min(reference.len());
    let melody: Vec<usize> = (frame(start).saturating_sub(1)..(frame(end)+2).min(reference.len()))
        .filter(|&i| reference.midi[i] > 0.0 && reference.time(i) >= start && reference.time(i) < end)
        .collect();
    // As in sung_until, an isolated sub-threshold onset before a long
    // break cannot establish a phrase, even if the actual singing later
    // makes the whole line long enough to score.
    let mut from = 0;
    for (i, pair) in melody.windows(2).enumerate() {
        if (i + 1 - from) as f64 * reference.hop_secs >= MIN_LINE_MELODY_SECS { break; }
        if (pair[1] - pair[0] - 1) as f64 * reference.hop_secs >= INTERLUDE_SECS {
            from = i + 1;
        }
    }
    if (melody.len() - from) as f64 * reference.hop_secs < MIN_LINE_MELODY_SECS {
        Vec::new()
    } else if from > 0 {
        melody[from..].to_vec()
    } else {
        melody
    }
}

/// Whether the original speaks a line instead of singing it. Singing rests
/// on its notes; the pitch of speech slides nearly all the time, and is cut
/// short by the voiceless sounds. But a fast run has no time to rest, and a
/// wide vibrato never holds still: only where nothing at all speaks for
/// singing is a line taken for speech. A spoken line judged by its pitch is
/// a small wrong, a sung one that is not judged a large one.
fn spoken(reference: &PitchTrack, melody: &[usize]) -> bool {
    let frames = |secs: f64| (secs / reference.hop_secs).round() as usize;
    let (half, turn, step, plateau) = (frames(SETTLE_SECS), frames(0.11), frames(0.05).max(1), frames(0.06).max(2));
    let extremes = |part: &[f32]| part.iter().fold((f32::MAX, f32::MIN), |(low, high), m| (low.min(*m), high.max(*m)));
    let (mut settles, mut swings_evenly, mut holds, mut told) = (0, 0, 0, 0);
    let mut lengths = Vec::new();
    let mut near = Vec::with_capacity(2 * half + 1);
    for run in melody.chunk_by(|a, b| b - a == 1) {
        lengths.push(run.len());
        let sung = &reference.midi[run[0]..=run[run.len() - 1]];
        let around = |k: usize, reach: usize| &sung[k.saturating_sub(reach)..(k + reach + 1).min(sung.len())];
        for k in (step..run.len().saturating_sub(step)).step_by(2) {
            told += 1;
            // The settled pitch hardly moves in a tenth of a second.
            let mut settled = |k: usize| {
                near.clear();
                near.extend_from_slice(around(k, half));
                median(&mut near)
            };
            settles += usize::from((settled(k + step) - settled(k - step)).abs() < 0.4);
            // Nor does the middle between the highest and the lowest pitch
            // of a whole turn of a vibrato, however wide.
            let middle = |k: usize| { let (low, high) = extremes(around(k, turn)); (low + high) / 2.0 };
            swings_evenly += usize::from((middle(k + step) - middle(k - step)).abs() < 0.4);
            // Or the pitch itself holds, if only for a very short note.
            holds += usize::from((k.saturating_sub(plateau - 1)..=k).filter_map(|from| sung.get(from..from + plateau))
                .any(|part| { let (low, high) = extremes(part); high - low < 0.3 }));
        }
    }
    // Half of what is voiced lies in stretches no longer than this.
    lengths.sort_unstable();
    let mut sum = 0;
    let stretch = lengths.into_iter().find(|n| { sum += n; 2 * sum >= melody.len() }).unwrap_or_default();
    // Too short to tell counts as sung.
    let under = |n: usize, share: f32| (n as f32) < share * told as f32;
    told >= frames(0.1) && under(settles, 0.5) && under(swings_evenly, 0.6) && under(holds, 0.6) && stretch < frames(LONGEST_SPOKEN_SECS)
}

/// Melody to display for the spans from [`judged_lines`], spoken lines
/// included: should a sung line be taken for a spoken one, its notes are
/// still there to sing. Leave the full reference intact for editing,
/// alignment and professional tuning.
pub fn judged_melody(reference: &PitchTrack, spans: &[(f64, f64, String)]) -> PitchTrack {
    let mut track = PitchTrack {
        hop_secs: reference.hop_secs, offset_secs: reference.offset_secs,
        midi: vec![0.; reference.len()], confidence: vec![0.; reference.len()],
    };
    for (start, end, text) in spans {
        for i in melody_frames(reference, *start, *end, text) {
            track.midi[i] = reference.midi[i];
            track.confidence[i] = reference.confidence.get(i).copied().unwrap_or_default();
        }
    }
    track
}

/// Speech is seldom voiced for longer without a break.
const LONGEST_SPOKEN_SECS: f64 = 0.8;
/// Half the stretch a settled pitch is taken over: one turn of a vibrato.
const SETTLE_SECS: f64 = 0.09;
/// A pitch swinging further than this either way (semitones) is no vibrato
/// any more but a wobble, and is judged as it was sung.
const WIDEST_VIBRATO: f32 = 0.9;
/// This close to a change of note the note before or after counts too: a
/// voice glides, and what is late here is judged as timing.
const GLIDE_SECS: f64 = 0.06;
/// A sung pitch within this many cents of the note, the line's own offset
/// taken off, follows the melody.
const FOLLOWS_CENTS: f32 = 150.0;

/// The pitch a curve settles on, frame by frame: the middle of what is sung
/// around it without a break. Vibrato swings evenly around that and a scoop
/// is over before it, so neither is held against the note.
fn settled(track: &PitchTrack) -> PitchTrack {
    let half = (SETTLE_SECS / track.hop_secs).round() as usize;
    let mut out = track.clone();
    let mut near = Vec::with_capacity(2 * half + 1);
    let (mut a, mut b) = (0, 0);
    for i in 0..track.len() {
        if track.midi[i] <= 0.0 {
            continue;
        }
        if i >= b {
            a = i;
            b = track.midi[i..].iter().position(|m| *m <= 0.0).map_or(track.len(), |n| i + n);
        }
        near.clear();
        near.extend_from_slice(&track.midi[i.saturating_sub(half).max(a)..(i + half + 1).min(b)]);
        let mid = median(&mut near);
        // The mean distance from the middle of a sine is 2/pi of its swing.
        let swing = std::f32::consts::FRAC_PI_2 * near.iter().map(|m| (m - mid).abs()).sum::<f32>() / near.len() as f32;
        out.midi[i] = mid + ((swing - WIDEST_VIBRATO) / 0.2).clamp(0.0, 1.0) * (track.midi[i] - mid);
    }
    out
}

/// How well a line fits the melody at every shift of the take, and how much
/// melody that was measured on. What is compared is the shape: how far the
/// line as a whole is off its notes is left out of it. Somebody a semitone
/// sharp is nowhere on the notes, and the shift where most of them happen to
/// meet the note before or after says nothing about when they were sung.
struct Fit {
    by_lag: Vec<f32>,
    frames: f32,
}

/// The middle of differences in cents that are each taken to the nearest
/// octave. Half an octave off, that is now above, now below: around where
/// most of them are it is one distance. They are taken to that here.
fn centre(errors: &mut [f32]) -> f32 {
    let turn = std::f32::consts::TAU / 1200.0;
    let (y, x) = errors.iter().map(|e| (e * turn).sin_cos()).fold((0.0, 0.0), |sum, at| (sum.0 + at.0, sum.1 + at.1));
    let about = y.atan2(x) / turn;
    errors.iter_mut().for_each(|e| *e = about + wrapped_cents((*e - about) / 100.0, 0.0, 0.0));
    let middle = errors.len() / 2;
    *errors.select_nth_unstable_by(middle, f32::total_cmp).1
}

/// The delay the lines share, in frames: where all of them together fit the
/// melody best and clearly better than without, if most of what was sung
/// fits there about as well as at its own best. Lines that fit nowhere tell
/// nothing about it, but count as not agreeing. One or two lines cannot tell
/// a slow sound card from a late singer.
fn shared_delay(fits: &[Fit], max_lag: i64, hop: f64) -> i64 {
    let best = |f: &Fit| f.by_lag.iter().copied().fold(0.0, f32::max);
    let told: Vec<&Fit> = fits.iter().filter(|f| best(f) > 0.4).collect();
    if told.len() < 3 {
        return 0;
    }
    let together = |lag: i64| told.iter().map(|f| f.by_lag[(lag + max_lag) as usize] * f.frames).sum::<f32>();
    let delay = (-max_lag..=max_lag).map(|lag| (lag, together(lag))).fold((0, together(0)), |acc, cur| if cur.1 > acc.1 + 1e-6 { cur } else { acc }).0;
    let frames = |least: f32| fits.iter().filter(|f| best(f) > least).map(|f| f.frames).sum::<f32>();
    let agree = told.iter().filter(|f| f.by_lag[(delay + max_lag) as usize] >= 0.9 * best(f)).map(|f| f.frames).sum::<f32>();
    // Up to 60 ms costs nothing anyway: naming so little would only come
    // and go from line to line.
    let clear = delay.abs() as f64 * hop >= 0.06 - 1e-6 && together(delay) - together(0) >= 0.05 * frames(0.4);
    if clear && agree > 0.6 * frames(0.1) { delay } else { 0 }
}

/// Two curves to compare, both as settled pitch.
struct Judge<'a> {
    reference: &'a PitchTrack,
    goal: PitchTrack,
    sung: PitchTrack,
    /// What the take covers, in song seconds.
    recorded: (f64, f64),
    options: ScoreOptions,
    max_lag: i64,
}

impl<'a> Judge<'a> {
    fn new(reference: &'a PitchTrack, sung: &PitchTrack, options: ScoreOptions) -> Self {
        let max_lag = (LAG_RANGE_SECS / reference.hop_secs).round() as i64;
        let recorded = (sung.offset_secs - CUT_SECS, sung.time(sung.len()) + CUT_SECS);
        Judge { reference, goal: settled(reference), sung: settled(&sung.cleaned(0.05)), recorded, options, max_lag }
    }

    /// Score one line of a take that is `delay` frames late as a whole.
    fn line(&self, (start, end, text): &(f64, f64, String), delay: i64) -> (LineScore, Option<Fit>) {
        let (reference, options, max_lag, hop) = (self.reference, &self.options, self.max_lag, self.reference.hop_secs);
        let melody = melody_frames(reference, *start, *end, text);
        let mut line = LineScore {
            start: *start,
            end: *end,
            text: text.clone(),
            score: None,
            recorded: true,
            parts: Parts::default(),
            pitch_accuracy: 0.0,
            mean_cents: None,
            timing_ms: None,
            stability_cents: None,
            coverage: 0.0,
            breath: None,
            notes: Vec::new(),
            advice: Vec::new(),
        };
        if melody.is_empty() || spoken(reference, &melody) {
            return (line, None);
        }
        let first = melody[0];
        let last = *melody.last().unwrap();
        line.recorded = reference.time(first) >= self.recorded.0 && reference.time(last) <= self.recorded.1;
        if !line.recorded {
            line.parts.frames = melody.len();
            return (line, None);
        }
        // The +/-400 ms lag search can otherwise award two short
        // repeated phrases for one sung syllable. Allow the singer into
        // the adjacent rest, but stop at the neighbouring vocal.
        let lower = (first.saturating_sub(max_lag as usize)..first).rev()
            .find(|&i| reference.midi[i] > 0.0).map(|i| reference.time(i + 1));
        let upper = (last+1..(last+1+max_lag as usize).min(reference.len()))
            .find(|&i| reference.midi[i] > 0.0).map(|i| reference.time(i));
        let late = delay as f64 * hop;
        let sung_at = |i: usize, lag: i64| -> Option<f32> {
            let at = reference.time(i) + lag as f64 * hop;
            if lower.is_some_and(|t| at < t - 1e-6) || upper.is_some_and(|t| at >= t - 1e-6) { return None; }
            self.sung.at(at + late)
        };
        let off = |sung: f32, i: usize| wrapped_cents(sung, self.goal.midi[i], options.key_shift);
        let credit = |cents: f32| ramp(cents.abs(), options.full_credit_cents, options.no_credit_cents);
        let n = melody.len() as f32;
        let mut shape = Vec::with_capacity(melody.len());
        let mut soft_at = |lag: i64| {
            shape.clear();
            shape.extend(melody.iter().filter_map(|i| Some(off(sung_at(*i, lag)?, *i))));
            if shape.is_empty() { return 0.0; }
            let mid = centre(&mut shape);
            shape.iter().map(|e| credit(e - mid)).sum::<f32>() / n
        };
        // Timing: the shift of the take that best matches the melody. Only
        // believed when it is clearly better than no shift.
        let fit = Fit { by_lag: (-max_lag..=max_lag).map(&mut soft_at).collect(), frames: n };
        let at_zero = fit.by_lag[max_lag as usize];
        let (best_lag, best) = (-max_lag..=max_lag).zip(fit.by_lag.iter().copied()).fold((0i64, at_zero), |acc, cur| {
            // Prefer the smaller shift on ties.
            if cur.1 > acc.1 + 1e-6 || (cur.1 > acc.1 - 1e-6 && cur.0.abs() < acc.0.abs()) { cur } else { acc }
        });
        // An isolated late entry can be far enough off pitch that all
        // pitch matches are zero. Only trust the voiced envelope if BOTH
        // boundaries are clear and coverage improves substantially. Never
        // borrow syllables from an adjacent lyric or give pitch credit for timing.
        let lag = if best > 0.3 && best - at_zero > 0.05 {
            best_lag
        } else if best <= 0.3 && lower.is_none() && upper.is_none() && n * hop as f32 >= 0.45 {
            let covered = |lag| melody.iter().filter(|i| sung_at(**i, lag).is_some()).count();
            let base = covered(0);
            let (shift, count) = (-max_lag..=max_lag).map(|l| (l, covered(l)))
                .max_by_key(|(l, count)| (*count, -l.abs())).unwrap_or((0, base));
            let start = reference.time(first) + shift as f64 * hop + late;
            let end = reference.time(last) + shift as f64 * hop + late;
            if count as f32 >= n * 0.75 && (count - base) as f32 >= n * 0.10
                && self.sung.at(start - 0.06).is_none() && self.sung.at(end + 0.06).is_none() {
                shift
            } else { 0 }
        } else { 0 };

        // Breath: split the line's melody into notes (consecutive frames
        // that stay within 0.8 semitone of their neighbour) and look at the
        // second half of each long one.
        let long_frames = (LONG_NOTE_SECS / hop).round() as usize;
        let (mut tail_frames, mut tail_sung) = (0usize, 0usize);
        let mut a = 0;
        while a < melody.len() {
            let mut b = a + 1;
            while b < melody.len()
                && melody[b] == melody[b - 1] + 1
                && (reference.midi[melody[b]] - reference.midi[melody[b - 1]]).abs() < 0.8
            {
                b += 1;
            }
            if b - a >= long_frames {
                let tail = &melody[a + (b - a) / 2..b];
                tail_frames += tail.len();
                tail_sung += tail.iter().filter(|i| sung_at(**i, lag).is_some()).count();
            }
            a = b;
        }
        if tail_frames > 0 {
            line.breath = Some(tail_sung as f32 / tail_frames as f32);
        }

        // How far off a frame is from the nearest of what the melody does
        // within a glide of it; on the way from one note to the next, not.
        let glide = (GLIDE_SECS / hop).round() as usize;
        let nearest = |sung: f32, i: usize| {
            let from = i.saturating_sub(glide) + (glide.min(i)) % 2;
            let (mut best, goal) = (off(sung, i), self.goal.midi[i]);
            let (mut low, mut high, mut bottom, mut top) = (best, best, goal, goal);
            for j in (from..(i + glide + 1).min(reference.len())).step_by(2).filter(|j| self.goal.midi[*j] > 0.0) {
                let cents = off(sung, j);
                if cents.abs() < best.abs() { best = cents }
                (low, high) = (low.min(cents), high.max(cents));
                (bottom, top) = (bottom.min(self.goal.midi[j]), top.max(self.goal.midi[j]));
            }
            // Between them, and not between one and another one's octave.
            let between = low < 0.0 && high > 0.0 && high - low <= (top - bottom) * 100.0 + 1.0;
            if between { 0.0 } else { best }
        };
        let mut errors: Vec<f32> = melody.iter().filter_map(|i| Some(nearest(sung_at(*i, lag)?, *i))).collect();
        line.coverage = errors.len() as f32 / n;
        line.pitch_accuracy = errors.iter().filter(|e| e.abs() <= options.full_credit_cents).count() as f32 / n;
        let mut parts = Parts { frames: melody.len(), held: tail_frames, pitch: errors.iter().map(|e| credit(*e)).sum::<f32>() / n, coverage: line.coverage, ..Parts::default() };
        let mut follows = 0.0;
        let (mut flat, mut sharp) = (0, 0);
        if !errors.is_empty() {
            let mid = centre(&mut errors);
            line.mean_cents = Some(wrapped_cents(mid / 100.0, 0.0, 0.0));
            for e in &errors {
                if e - mid < -75.0 { flat += 1 } else if e - mid > 75.0 { sharp += 1 }
            }
            // Whether the singing goes where the melody goes, whatever its
            // offset: how much more of it is near the melody than of one
            // note held through the line would be.
            let near = |cents: f32| cents.abs() <= FOLLOWS_CENTS;
            let sung_near = errors.iter().filter(|e| near(**e - mid)).count() as f32 / errors.len() as f32;
            let one_note = median(&mut melody.iter().map(|i| self.goal.midi[*i]).collect::<Vec<_>>()) + options.key_shift;
            let held_near = (melody.iter().filter(|i| near(nearest(one_note, **i))).count() as f32 / n).min(0.6);
            follows = ((sung_near - held_near) / (1.0 - held_near) / 0.5).clamp(0.0, 1.0);
            let mut spread: Vec<f32> = errors.iter().map(|e| (e - mid).abs()).collect();
            // Median absolute deviation, scaled to a standard deviation.
            let stab = 1.4826 * median(&mut spread);
            line.stability_cents = Some(stab);
            parts.stability = ramp(stab, 25.0, 100.0);
            if line.coverage >= 0.2 {
                let ms = lag as f32 * hop as f32 * 1000.0;
                line.timing_ms = Some(ms);
                parts.rhythm = ramp(ms.abs(), 60.0, 350.0);
            }
        }
        // A single short trace doesn't establish stability or rhythm, and
        // sound that goes its own way is no performance of this melody.
        let evidence = (line.coverage / 0.5).clamp(0.0, 1.0) * follows;
        parts.stability *= evidence;
        parts.rhythm *= evidence;
        parts.breath = line.breath.unwrap_or_default() * follows;
        parts.coverage *= follows;
        line.parts = parts;
        line.score = Some(parts.score());
        line.notes = advice(&line, follows, flat as f32 / n, sharp as f32 / n);
        line.advice = line.notes.iter().map(Advice::text).collect();
        (line, Some(fit))
    }

    fn delay_ms(&self, delay: i64) -> Option<f32> {
        (delay != 0).then_some(delay as f32 * self.reference.hop_secs as f32 * 1000.0)
    }
}

/// Compare `sung` with `reference`. Both are on the song's timeline.
pub fn score_take(reference: &PitchTrack, sung: &PitchTrack, lines: Option<&[LyricLine]>, options: ScoreOptions) -> Score {
    score_spans(reference, sung, &segments(reference, lines), options)
}

/// [`score_take`] for some of the [`judged_lines`]: while singing, those that
/// are over. Every line gets what it would get in the whole take.
pub fn score_spans(reference: &PitchTrack, sung: &PitchTrack, spans: &[(f64, f64, String)], options: ScoreOptions) -> Score {
    let judge = Judge::new(reference, sung, options);
    let (mut lines, fits): (Vec<_>, Vec<_>) = spans.iter().map(|span| judge.line(span, 0)).unzip();
    let fits: Vec<Fit> = fits.into_iter().flatten().collect();
    let delay = if options.forgive_delay { shared_delay(&fits, judge.max_lag, reference.hop_secs) } else { 0 };
    if delay != 0 {
        lines = spans.iter().map(|span| judge.line(span, delay).0).collect();
    }
    Score { delay_ms: judge.delay_ms(delay), ..Score::of(lines, reference.hop_secs) }
}

impl Score {
    /// The score of a take (or of what has been sung of it) from its lines.
    pub fn of(lines: Vec<LineScore>, hop_secs: f64) -> Score {
        let judged = || lines.iter().filter_map(|l| l.score.map(|s| (s, &l.parts)));
        let frames: usize = judged().map(|(_, p)| p.frames).sum();
        let held: usize = judged().map(|(_, p)| p.held).sum();
        let mean = |part: fn(&Parts) -> f32| if frames > 0 { 100.0 * judged().map(|(_, p)| part(p) * p.frames as f32).sum::<f32>() / frames as f32 } else { 0.0 };
        let compared_secs = frames as f64 * hop_secs;
        Score {
            total: (compared_secs >= MIN_TOTAL_MELODY_SECS).then(|| judged().map(|(s, p)| s * p.frames as f32).sum::<f32>() / frames as f32),
            pitch: mean(|p| p.pitch),
            rhythm: mean(|p| p.rhythm),
            stability: mean(|p| p.stability),
            breath: (held > 0).then(|| 100.0 * judged().map(|(_, p)| p.breath * p.held as f32).sum::<f32>() / held as f32),
            coverage: mean(|p| p.coverage),
            compared_secs,
            melody_secs: lines.iter().map(|l| l.parts.frames).sum::<usize>() as f64 * hop_secs,
            delay_ms: None,
            lines,
        }
    }

    /// Whether less than half of the song was recorded. One good line is no
    /// take of a song: its total is no match for that of a whole one.
    pub fn of_a_part(&self) -> bool {
        self.compared_secs < 0.5 * self.melody_secs
    }
}

/// One observation about a sung line. The numbers are what was measured;
/// how to say it is up to whoever shows it ([`Advice::text`] says it in
/// Chinese).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Advice {
    /// Hardly any of the line was sung.
    NotSung,
    /// Only about this share of the line was sung.
    PartlySung { percent: f32 },
    Flat { cents: f32 },
    Sharp { cents: f32 },
    Late { ms: f32 },
    Early { ms: f32 },
    /// In tune on the whole, but about this share of the line was well below
    /// or above its notes.
    LowNotes { percent: f32 },
    HighNotes { percent: f32 },
    /// Something was sung, but not this melody.
    OffMelody,
    /// The pitch wandered by about this much.
    Unsteady { cents: f32 },
    /// Long notes were held for only about this share of their second half.
    CutShort { percent: f32 },
    Good,
}

impl Advice {
    pub fn text(&self) -> String {
        match *self {
            Advice::NotSung => "这一句基本没有唱到。".to_string(),
            Advice::PartlySung { percent } => format!("这一句只唱到了约 {percent:.0}%，有音没有唱满。"),
            Advice::Flat { cents } => format!("这一句整体偏低约 {cents:.0} 音分。"),
            Advice::Sharp { cents } => format!("这一句整体偏高约 {cents:.0} 音分。"),
            Advice::Late { ms } => format!("进入偏晚，比原唱慢了约 {ms:.0} 毫秒。"),
            Advice::Early { ms } => format!("进入偏早，比原唱快了约 {ms:.0} 毫秒。"),
            Advice::LowNotes { percent } => format!("这一句约有 {percent:.0}% 的音唱低了。"),
            Advice::HighNotes { percent } => format!("这一句约有 {percent:.0}% 的音唱高了。"),
            Advice::OffMelody => "这一句没有跟上旋律的高低。".to_string(),
            Advice::Unsteady { cents } => format!("音高不够稳，上下浮动约 {cents:.0} 音分。"),
            Advice::CutShort { percent } => format!("长音没有唱满，后半段只撑住了约 {percent:.0}%。"),
            Advice::Good => "这一句唱得很准。".to_string(),
        }
    }
}

/// What to say about a line, what cost the most first. `flat` and `sharp`
/// are the shares of the line sung well off its own middle.
fn advice(line: &LineScore, follows: f32, flat: f32, sharp: f32) -> Vec<Advice> {
    if line.coverage < 0.2 {
        return vec![Advice::NotSung];
    }
    if follows < 0.4 {
        return vec![Advice::OffMelody];
    }
    let mut out: Vec<(f32, Advice)> = Vec::new();
    let mut say = |cost: f32, advice| out.push((cost, advice));
    if line.coverage < 0.6 {
        say((WEIGHT_PITCH + WEIGHT_COVERAGE) * (1.0 - line.coverage), Advice::PartlySung { percent: line.coverage * 100.0 });
    }
    let cents = line.mean_cents.unwrap_or_default();
    let offset = WEIGHT_PITCH * (cents.abs() / 150.0).min(1.0);
    if cents < -25.0 {
        say(offset, Advice::Flat { cents: -cents });
    } else if cents > 25.0 {
        say(offset, Advice::Sharp { cents });
    }
    let lost = |ms: f32| WEIGHT_RHYTHM * (1.0 - ramp(ms, 60.0, 350.0));
    match line.timing_ms {
        Some(ms) if ms >= 80.0 => say(lost(ms), Advice::Late { ms }),
        Some(ms) if ms <= -80.0 => say(lost(-ms), Advice::Early { ms: -ms }),
        _ => {}
    }
    match line.stability_cents {
        Some(cents) if cents >= 45.0 => say(WEIGHT_STABILITY * (1.0 - ramp(cents, 25.0, 100.0)), Advice::Unsteady { cents }),
        _ if flat.max(sharp) < 0.12 => {}
        _ if flat >= sharp => say(WEIGHT_PITCH * flat, Advice::LowNotes { percent: flat * 100.0 }),
        _ => say(WEIGHT_PITCH * sharp, Advice::HighNotes { percent: sharp * 100.0 }),
    }
    if let Some(breath) = line.breath.filter(|b| *b < 0.6) {
        say(WEIGHT_BREATH * (1.0 - breath), Advice::CutShort { percent: breath * 100.0 });
    }
    if out.is_empty() && line.pitch_accuracy >= 0.8 {
        out.push((0.0, Advice::Good));
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    out.into_iter().map(|(_, advice)| advice).collect()
}

/// The range the singer actually used: 5th to 95th percentile of the sung
/// pitches, as MIDI note numbers. `None` if too little was sung.
pub fn vocal_range(sung: &PitchTrack) -> Option<(f32, f32)> {
    let mut notes: Vec<f32> = sung.cleaned(0.05).midi.into_iter().filter(|m| *m > 0.0).collect();
    if notes.len() < 100 {
        return None;
    }
    notes.sort_by(f32::total_cmp);
    Some((notes[notes.len() * 5 / 100], notes[notes.len() * 95 / 100]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_without_an_end_stops_where_its_singing_does() {
        // Sung 1.0-5.0 s and 6.0-9.0 s; then 20 s of interlude in which the
        // separated voice still carries an instrument (12.0-24.0 s); a
        // third line at 30 s, and after it an outro to the end.
        let mut midi = vec![0.0f32; 6000];
        for (from, to, note) in [(100, 500, 60.0), (600, 900, 62.0), (1200, 2400, 55.0), (3000, 3300, 64.0), (3320, 5800, 50.0)] {
            midi[from..to].fill(note);
        }
        let reference = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi };
        let line = |start: f64, end: Option<f64>, text: &str| LyricLine { start, end, text: text.into() };
        let lines = [line(1.0, None, "把晚风折成一只纸船"), line(6.0, None, "漂过旧城的河岸"), line(30.0, None, "再见")];
        let got: Vec<(f64, f64)> = judged_lines(&reference, Some(&lines)).iter().map(|(a, b, _)| (*a, *b)).collect();
        // Up to the next line when that follows at once,
        assert_eq!(got[0], (1.0, 6.0));
        // to just after the last note when a pause follows (not to 30 s),
        assert!((got[1].1 - 9.3).abs() < 0.02, "{:?}", got[1]);
        // and, with sound running on without a pause, no longer than the
        // words can take: two syllables, eight seconds.
        assert!((got[2].1 - 38.0).abs() < 0.02, "{:?}", got[2]);
        // An end given by the file is kept as it is.
        let given = [line(6.0, Some(20.0), "漂过旧城的河岸")];
        assert_eq!(judged_lines(&reference, Some(&given))[0].1, 20.0);
    }

    /// A melody of 1-second notes with 0.5 s rests (so each note is its own
    /// phrase), on a 10 ms grid.
    fn melody(notes: &[f32]) -> PitchTrack {
        let mut midi = vec![0.0; 50];
        for n in notes {
            midi.extend(vec![*n; 100]);
            midi.extend(vec![0.0; 50]);
        }
        PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }
    }

    fn altered(track: &PitchTrack, f: impl Fn(usize, f32) -> f32) -> PitchTrack {
        let mut t = track.clone();
        t.midi = track.midi.iter().enumerate().map(|(i, m)| if *m > 0.0 { f(i, *m) } else { 0.0 }).collect();
        t
    }

    fn delayed(track: &PitchTrack, frames: usize) -> PitchTrack {
        let mut t = track.clone();
        let mut midi = vec![0.0; frames];
        midi.extend_from_slice(&track.midi[..track.midi.len() - frames]);
        t.midi = midi;
        t
    }

    const SONG: [f32; 6] = [60.0, 62.0, 64.0, 65.0, 67.0, 64.0];

    #[test]
    fn imported_lrc_gaps_are_not_part_of_the_preceding_line() {
        let lyrics = crate::parse_lrc("[00:01.00]夜空中的星光\n[00:20.00]哼唱\n", "a.lrc").unwrap();
        let mut r = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![0.; 2600], confidence: vec![1.;2600] };
        r.midi[100..390].fill(60.);
        r.midi[600..1800].fill(52.); // a separated instrument in the interlude
        r.midi[2000..2250].fill(65.);
        let mut take = r.clone();
        take.midi[600..1800].fill(0.);
        let lines = Some(&lyrics.lines[..]);
        let judged = judged_lines(&r, lines);
        assert!(judged[0].1 < 5., "{judged:?}");
        let score = score_take(&r, &take, lines, ScoreOptions::default());
        assert_eq!(score.lines[0].score, Some(100.));
        assert!((score.compared_secs - 5.4).abs() < 0.001);
    }

    #[test]
    fn a_lyric_cue_does_not_create_a_vocal_but_humming_counts() {
        let r = melody(&SONG);
        let lines = ["（间奏）", "[Instrumental]", "♪", "嗯——", "Woo", "前奏响起"].map(str::to_string);
        let lines: Vec<_> = lines.into_iter().enumerate().map(|(i, text)| {
            let start = i as f64 * 1.5;
            LyricLine { start, end: Some(start + 1.5), text }
        }).collect();
        let score = score_take(&r, &r, Some(&lines), ScoreOptions::default());
        assert!(score.lines[..3].iter().all(|l| l.score.is_none()));
        assert!(score.lines[3..].iter().all(|l| l.score == Some(100.)));
        assert_eq!(score.compared_secs, 3.);
    }

    #[test]
    fn display_uses_only_frames_that_are_judged() {
        let mut r = PitchTrack { hop_secs: 0.01, offset_secs: 0.003, midi: vec![60.; 880], confidence: vec![1.;880] };
        let lines = crate::parse_srt("1\n00:00:01,127 --> 00:00:04,555\nHello\n\n2\n00:00:06,000 --> 00:00:06,100\nAh", "a.srt").unwrap();
        let text = Some(&lines.lines[..]);
        let guide = judged_melody(&r, &judged_lines(&r, text));
        let result = score_take(&r, &r, text, ScoreOptions::default());
        assert_eq!(guide.at(0.9), None);
        assert_eq!(guide.at(1.2), Some(60.));
        assert_eq!(guide.at(4.6), None);
        assert_eq!(guide.at(6.05), None);
        assert_eq!(guide.voiced_frames() as f64 * guide.hop_secs, result.compared_secs);
        // Humming in a song with no lyrics. Isolated tracker blips don't count.
        r.midi[400..860].fill(0.);
        r.midi[877..].fill(0.);
        let guide = judged_melody(&r, &judged_lines(&r, None));
        assert_eq!(guide.voiced_frames(), 400);
        assert_eq!(r.voiced_frames(), 417);
    }

    #[test]
    fn a_held_hum_survives_the_estimate_and_a_false_start_does_not_end_a_line() {
        let mut r = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![60.; 2000], confidence: vec![1.;2000] };
        r.midi[1100..1300].fill(0.);
        r.midi[1310..1600].fill(0.);
        let lyrics = crate::parse_lrc("[00:00]嗯\n[00:13]唱起来吧\n", "a.lrc").unwrap();
        let spans = judged_lines(&r, Some(&lyrics.lines));
        assert!((spans[0].1 - 11.).abs() < 0.01);
        assert_eq!(spans[1].1, 20.);
        let guide = judged_melody(&r, &spans);
        assert_eq!(guide.at(13.05), None);
        assert_eq!(guide.at(16.05), Some(60.));
    }

    #[test]
    fn short_repeated_lines_cannot_borrow_the_next_utterance() {
        let reference = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![60.; 90], confidence: vec![1.;90] };
        let mut sung = reference.clone();
        sung.midi[..30].fill(0.);
        sung.midi[60..].fill(0.);
        let lines: Vec<_> = (0..3).map(|i| LyricLine { start:i as f64*0.3,
            end: Some(i as f64*0.3 + 0.42), text: "la".into() }).collect();
        let result = score_take(&reference,&sung,Some(&lines),ScoreOptions::default());
        assert_eq!(result.lines[0].end,0.3);
        assert_eq!(result.lines[0].score,Some(0.0));
        assert_eq!(result.lines[1].score,Some(100.0));
        assert_eq!(result.lines[2].score,Some(0.0));
        assert!((result.compared_secs - 0.9).abs() < 0.01);
        for i in 0..3 {
            let line = LyricLine { end:Some(result.lines[i].end), ..lines[i].clone() };
            assert_eq!(score_take(&reference,&sung,Some(&[line]),ScoreOptions::default()).lines[0].score, result.lines[i].score);
        }
    }

    #[test]
    fn wrong_pitch_does_not_hide_a_clearly_late_entry() {
        let guide = melody(&SONG);
        let late = altered(&delayed(&guide, 20), |_, m| m + 3.);
        let result = score_take(&guide, &late, None, ScoreOptions::default());
        for line in &result.lines {
            assert!(line.pitch_accuracy < 0.01);
            assert!((line.timing_ms.unwrap() - 200.).abs() <= 11., "{line:?}");
        }
        let weak = altered(&guide, |i, m| if i % 10 == 0 { m + 3. } else { 0. });
        let result = score_take(&guide, &weak, None, ScoreOptions::default());
        assert!(result.lines.iter().all(|l| l.timing_ms.is_none()));
    }

    #[test]
    fn a_perfect_take_scores_full_marks() {
        let reference = melody(&SONG);
        let score = score_take(&reference, &reference, None, ScoreOptions::default());
        assert!((score.total.unwrap() - 100.0).abs() < 0.01, "{:?}", score.total);
        assert_eq!(score.lines.len(), 6, "one phrase per note");
        assert!(score.lines.iter().all(|l| l.advice == ["这一句唱得很准。"]));
        assert!((score.compared_secs - 6.0).abs() < 0.01);
    }

    #[test]
    fn flat_singing_is_measured_in_cents_and_said_plainly() {
        let reference = melody(&SONG);
        let sung = altered(&reference, |_, m| m - 0.40);
        let score = score_take(&reference, &sung, None, ScoreOptions::default());
        for line in &score.lines {
            assert!((line.mean_cents.unwrap() + 40.0).abs() < 0.5);
            assert_eq!(line.advice, ["这一句整体偏低约 40 音分。"]);
        }
        // A sustained 40-cent error should not score as perfect.
        assert!((93.5..94.5).contains(&score.total.unwrap()));
        let sharp = altered(&reference, |_, m| m + 1.0);
        let score = score_take(&reference, &sharp, None, ScoreOptions::default());
        assert!((score.pitch - 40.0).abs() < 1.0, "a semitone off earns 40% pitch credit: {}", score.pitch);
        assert!(score.lines[0].advice[0].contains("偏高约 100 音分"));
    }

    #[test]
    fn octaves_and_an_agreed_key_change_cost_nothing() {
        let reference = melody(&SONG);
        let low = altered(&reference, |_, m| m - 12.0);
        assert!(score_take(&reference, &low, None, ScoreOptions::default()).total.unwrap() > 99.9);
        let transposed = altered(&reference, |_, m| m + 3.0 - 12.0);
        let wrong_key = score_take(&reference, &transposed, None, ScoreOptions::default());
        assert!(wrong_key.pitch < 5.0, "three semitones off without telling the scorer is wrong");
        let agreed = score_take(&reference, &transposed, None, ScoreOptions { key_shift: 3.0, ..Default::default() });
        assert!(agreed.total.unwrap() > 99.9);
    }

    #[test]
    fn late_entries_are_timed_and_not_also_marked_as_wrong_notes() {
        let reference = melody(&SONG);
        let score = score_take(&reference, &delayed(&reference, 20), None, ScoreOptions::default());
        for line in &score.lines {
            assert!((line.timing_ms.unwrap() - 200.0).abs() < 15.0, "{:?}", line.timing_ms);
            assert!(line.advice.iter().any(|a| a.contains("进入偏晚") && a.contains("200")), "{:?}", line.advice);
        }
        assert!(score.pitch > 95.0, "pitch is judged after alignment: {}", score.pitch);
        assert!(score.rhythm < 60.0 && score.rhythm > 40.0, "200 ms late: {}", score.rhythm);
        assert!(score.total.unwrap() < 95.0);
    }

    #[test]
    fn vibrato_is_not_punished_but_wobble_is_reported() {
        let reference = melody(&SONG);
        let vibrato = altered(&reference, |i, m| m + 0.3 * (i as f32 * 0.35).sin());
        let score = score_take(&reference, &vibrato, None, ScoreOptions::default());
        assert!(score.total.unwrap() > 95.0, "{:?}", score.total);
        let wobble = altered(&reference, |i, m| m + 1.2 * (i as f32 * 0.35).sin());
        let score = score_take(&reference, &wobble, None, ScoreOptions::default());
        assert!(score.lines[0].advice.iter().any(|a| a.contains("不够稳")), "{:?}", score.lines[0].advice);
        assert!(score.total.unwrap() < 80.0);
    }

    #[test]
    fn not_singing_scores_nothing_and_too_little_material_gives_no_score() {
        let reference = melody(&SONG);
        let silent = altered(&reference, |_, _| 0.0);
        let score = score_take(&reference, &silent, None, ScoreOptions::default());
        assert_eq!(score.total, Some(0.0));
        assert_eq!(score.lines[0].advice, ["这一句基本没有唱到。"]);
        // Half the song sung.
        let half = altered(&reference, |i, m| if i < reference.len() / 2 { m } else { 0.0 });
        let score = score_take(&reference, &half, None, ScoreOptions::default());
        assert!((score.coverage - 50.0).abs() < 10.0);
        // Two seconds of melody is not enough for an overall number.
        let short = melody(&SONG[..2]);
        assert_eq!(score_take(&short, &short, None, ScoreOptions::default()).total, None);
        // No melody at all (e.g. the reference could not be extracted).
        let empty = altered(&reference, |_, _| 0.0);
        let score = score_take(&empty, &reference, None, ScoreOptions::default());
        assert_eq!(score.total, None);
        assert!(score.lines.is_empty());
    }

    #[test]
    fn lyric_lines_define_the_segments_when_present() {
        let reference = melody(&SONG);
        let lines = vec![
            LyricLine { start: 0.0, end: Some(3.0), text: "第一句".into() },
            LyricLine { start: 3.0, end: None, text: "第二句".into() },
            LyricLine { start: 60.0, end: Some(65.0), text: "没有旋律的一句".into() },
        ];
        let sung = altered(&reference, |i, m| if i < 300 { m } else { m - 0.6 });
        let score = score_take(&reference, &sung, Some(&lines), ScoreOptions::default());
        assert_eq!(score.lines.len(), 3);
        assert_eq!(score.lines[0].text, "第一句");
        assert!(score.lines[0].score.unwrap() > 99.0);
        assert!((score.lines[1].mean_cents.unwrap() + 60.0).abs() < 1.0);
        assert_eq!(score.lines[2].score, None, "nothing to judge against is not a zero");
    }

    #[test]
    fn breath_measures_whether_long_notes_are_held_to_the_end() {
        let reference = melody(&SONG);
        let full = score_take(&reference, &reference, None, ScoreOptions::default());
        assert_eq!(full.breath, Some(100.0));
        // Every 1-second note is dropped after 0.6 s: only a fifth of each
        // note's second half is sung.
        let clipped = altered(&reference, |i, m| if (i + 100) % 150 < 60 { m } else { 0.0 });
        let score = score_take(&reference, &clipped, None, ScoreOptions::default());
        assert!((score.breath.unwrap() - 20.0).abs() < 3.0, "{:?}", score.breath);
        assert!(score.lines[0].advice.iter().any(|a| a.contains("长音没有唱满")), "{:?}", score.lines[0].advice);
        assert!(score.pitch > 55.0 && score.pitch < 65.0, "pitch credit only where sung: {}", score.pitch);
        // Short notes only: nothing to hold, so no breath figure and no penalty.
        let mut staccato = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: Vec::new(), midi: vec![0.0; 50] };
        for n in 0..12 {
            staccato.midi.extend(vec![60.0 + (n % 5) as f32 * 2.0; 40]);
            staccato.midi.extend(vec![0.0; 50]);
        }
        staccato.confidence = vec![1.0; staccato.midi.len()];
        let score = score_take(&staccato, &staccato, None, ScoreOptions::default());
        assert_eq!(score.breath, None);
        assert!((score.total.unwrap() - 100.0).abs() < 0.01);
    }

    /// Four lines of four half-second notes each, a second of rest between
    /// the lines, and the lines.
    fn verse() -> (PitchTrack, Vec<(f64, f64, String)>) {
        let (mut midi, mut spans) = (vec![0.0; 100], Vec::new());
        for notes in [[60.0, 64.0, 67.0, 64.0], [62.0, 65.0, 69.0, 65.0], [67.0, 64.0, 60.0, 62.0], [65.0, 62.0, 59.0, 60.0]] {
            let start = midi.len() as f64 * 0.01;
            notes.iter().for_each(|n| midi.extend(vec![*n; 50]));
            spans.push((start, midi.len() as f64 * 0.01, "la la la la".to_string()));
            midi.extend(vec![0.0; 100]);
        }
        (PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }, spans)
    }

    #[test]
    fn one_note_through_the_song_is_not_singing_it() {
        let (guide, spans) = verse();
        let total = |sung: &PitchTrack| score_spans(&guide, sung, &spans, ScoreOptions::default()).total.unwrap();
        let hum = altered(&guide, |_, _| 64.0);
        assert!(total(&hum) < 40.0, "{}", total(&hum));
        let line = &score_spans(&guide, &hum, &spans, ScoreOptions::default()).lines[1];
        assert_eq!(line.notes, [Advice::OffMelody]);
        // Following the melody a little out of tune is worth far more.
        assert!(total(&altered(&guide, |i, m| m + if i % 100 < 50 { 0.5 } else { -0.5 })) > 70.0);
    }

    #[test]
    fn a_wide_vibrato_costs_a_good_singer_nothing() {
        let (guide, spans) = verse();
        let sung = altered(&guide, |i, m| m + 0.75 * (std::f32::consts::TAU * 5.5 * i as f32 * 0.01).sin());
        let total = score_spans(&guide, &sung, &spans, ScoreOptions::default()).total.unwrap();
        assert!(total > 95.0, "{total}");
    }

    #[test]
    fn gliding_from_note_to_note_costs_nothing() {
        let (guide, spans) = verse();
        // A tenth of a second from one note to the next.
        let sung = altered(&guide, |i, m| {
            let (a, b) = (guide.midi[i.saturating_sub(5)], guide.midi[(i + 5).min(guide.len() - 1)]);
            let change = (i - 5..i + 5).find(|j| guide.midi[*j] != guide.midi[j + 1]);
            change.filter(|_| a > 0.0 && b > 0.0).map_or(m, |j| a + (b - a) * (i as f32 - j as f32 + 4.0) / 10.0)
        });
        let total = score_spans(&guide, &sung, &spans, ScoreOptions::default()).total.unwrap();
        assert!(total > 98.5, "{total}");
    }

    #[test]
    fn half_an_octave_off_is_steadily_off() {
        let (guide, spans) = verse();
        let sung = altered(&guide, |i, m| m + 6.0 + if i % 20 < 10 { 0.05 } else { -0.05 });
        for line in score_spans(&guide, &sung, &spans, ScoreOptions::default()).lines {
            assert!(line.stability_cents.unwrap() < 25.0 && !line.notes.contains(&Advice::OffMelody), "{line:?}");
        }
    }

    #[test]
    fn a_delay_all_lines_share_is_forgiven_but_a_late_line_is_not() {
        let (guide, spans) = verse();
        let forgive = ScoreOptions { forgive_delay: true, ..Default::default() };
        let slow_device = score_spans(&guide, &delayed(&guide, 20), &spans, forgive);
        assert!((slow_device.delay_ms.unwrap() - 200.0).abs() < 1.0);
        assert!(slow_device.total.unwrap() > 98.0 && slow_device.lines.iter().all(|l| l.timing_ms == Some(0.0)), "{slow_device:?}");
        // Asked to judge it, or with too few lines to tell, it is late.
        assert!(score_spans(&guide, &delayed(&guide, 20), &spans, ScoreOptions::default()).rhythm < 60.0);
        assert_eq!(score_spans(&guide, &delayed(&guide, 20), &spans[..2], forgive).delay_ms, None);
        // Only the third line late: that is the singer.
        let mut one_late = guide.clone();
        let (a, b) = ((spans[2].0 * 100.0) as usize, (spans[2].1 * 100.0) as usize);
        one_late.midi[a..b + 20].copy_from_slice(&delayed(&guide, 20).midi[a..b + 20]);
        let score = score_spans(&guide, &one_late, &spans, forgive);
        assert_eq!(score.delay_ms, None);
        assert!((score.lines[2].timing_ms.unwrap() - 200.0).abs() < 15.0 && matches!(score.lines[2].notes[0], Advice::Late { .. }), "{:?}", score.lines[2]);
    }

    #[test]
    fn what_was_not_recorded_is_not_held_against_the_singer() {
        let (guide, spans) = verse();
        let judge = |sung: &PitchTrack| score_spans(&guide, sung, &spans, ScoreOptions::default());
        // Recorded from the second line on, and stopped in the fourth.
        let (from, to) = ((spans[1].0 * 100.0) as usize - 40, (spans[3].1 * 100.0) as usize - 60);
        let part = PitchTrack { hop_secs: 0.01, offset_secs: from as f64 * 0.01, midi: guide.midi[from..to].to_vec(), confidence: vec![1.0; to - from] };
        let score = judge(&part);
        assert_eq!(score.lines.iter().map(|l| (l.recorded, l.score.is_some())).collect::<Vec<_>>(), [(false, false), (true, true), (true, true), (false, false)]);
        assert!(score.total.unwrap() > 99.0 && (score.compared_secs - 4.0).abs() < 0.01, "{score:?}");
        assert!((score.melody_secs - guide.voiced_frames() as f64 * 0.01).abs() < 0.01 && !score.of_a_part(), "half of the song is a take");
        // Stopped in the third line: one line is part of a song, no take.
        let one = PitchTrack { midi: part.midi[..part.len() - 300].to_vec(), confidence: vec![1.0; part.len() - 300], ..part };
        let score = judge(&one);
        assert!(score.of_a_part() && score.lines.iter().filter(|l| l.score.is_some()).count() == 1, "{score:?}");
        // Recorded all through and not sung there, it is.
        let mut silent = guide.clone();
        silent.midi[..from].fill(0.0);
        silent.midi[to..].fill(0.0);
        let score = judge(&silent);
        assert!(score.lines.iter().all(|l| l.recorded && l.score.is_some()) && score.total.unwrap() < 80.0, "{score:?}");
        // Stopped with the last note as good as over: that counts.
        let short = PitchTrack { midi: guide.midi[..to + 40].to_vec(), ..guide.clone() };
        assert!(judge(&short).lines[3].recorded);
    }

    #[test]
    fn a_line_the_original_speaks_is_not_judged_by_its_pitch() {
        let (mut guide, spans) = verse();
        // Speech: short syllables whose pitch falls all the time.
        for i in 0..200 {
            guide.midi[(spans[1].0 * 100.0) as usize + i] = if i % 25 < 18 { 58.0 - 0.35 * (i % 25) as f32 } else { 0.0 };
        }
        let mut sung = guide.clone();
        sung.midi[(spans[1].0 * 100.0) as usize..(spans[1].1 * 100.0) as usize].fill(0.0);
        let score = score_spans(&guide, &sung, &spans, ScoreOptions::default());
        assert_eq!(score.lines[1].score, None);
        assert!(score.total.unwrap() > 99.0 && score.lines.iter().enumerate().all(|(i, l)| i == 1 || l.score.is_some()));
        assert!(judged_melody(&guide, &spans).at(spans[1].0 + 0.05).is_some(), "but shown: it could have been sung after all");
        // Vibrato and a run of short notes are singing.
        let shaken = altered(&verse().0, |i, m| m + 0.6 * (i as f32 * 0.35).sin());
        assert!(score_spans(&shaken, &shaken, &spans, ScoreOptions::default()).lines.iter().all(|l| l.score.is_some()));
    }

    /// Lines of notes of `frames` hundredths, each a step or a third from
    /// the last, a second of rest between the lines.
    fn runs(frames: usize) -> (PitchTrack, Vec<(f64, f64, String)>) {
        let (mut midi, mut spans, mut at) = (vec![0.0; 100], Vec::new(), 0usize);
        for line in 0..4 {
            let start = midi.len() as f64 * 0.01;
            for note in 0..240 / frames {
                at = (at + [1, 2, 6, 1, 5, 2][(note + line) % 6]) % 7;
                midi.extend(vec![[60.0, 62.0, 64.0, 65.0, 67.0, 69.0, 71.0][at]; frames]);
            }
            spans.push((start, midi.len() as f64 * 0.01, "la la la la".to_string()));
            midi.extend(vec![0.0; 100]);
        }
        (PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }, spans)
    }

    #[test]
    fn fast_notes_and_a_wide_vibrato_are_singing_and_not_speech() {
        let judged = |guide: &PitchTrack, spans: &[(f64, f64, String)], what: &str| {
            let score = score_spans(guide, guide, spans, ScoreOptions::default());
            assert!(score.lines.iter().all(|l| l.score.is_some_and(|s| s > 95.0)), "{what}: {:?}", score.lines.iter().map(|l| l.score).collect::<Vec<_>>());
            assert_eq!(judged_melody(guide, spans).voiced_frames(), guide.voiced_frames(), "{what}");
        };
        // Sixteenths at 125 and at 105 beats a minute, the pitch gliding a
        // little from each to the next.
        for frames in [12, 14] {
            let (guide, spans) = runs(frames);
            let glided = altered(&guide, |i, m| { let near: Vec<f32> = guide.midi[i - 2..i + 3].iter().copied().filter(|n| *n > 0.0).collect(); m * 0.0 + near.iter().sum::<f32>() / near.len() as f32 });
            judged(&glided, &spans, &format!("{frames}0 ms a note"));
        }
        // An opera singer's vibrato is this wide, and slow or quick.
        let (guide, spans) = verse();
        for hz in [4.5, 5.5, 6.5] {
            let shaken = altered(&guide, |i, m| m + 1.2 * (std::f32::consts::TAU * hz * i as f32 * 0.01).sin());
            judged(&shaken, &spans, &format!("+-120 cents at {hz} Hz"));
        }
    }

    #[test]
    fn off_pitch_and_on_time_is_not_late() {
        // Going up and down by steps: sung this much too high, most notes
        // are nearer to the one before or after than to their own.
        let (guide, spans) = runs(30);
        let forgive = ScoreOptions { forgive_delay: true, ..Default::default() };
        for off in [-1.3, -1.0, -0.7, 0.7, 1.0, 1.3, 1.7] {
            let score = score_spans(&guide, &altered(&guide, |_, m| m + off), &spans, forgive);
            assert_eq!(score.delay_ms, None, "{off} semitones");
            assert!(score.lines.iter().all(|l| l.timing_ms == Some(0.0) && (l.mean_cents.unwrap() - 100.0 * off).abs() < 1.0), "{off} semitones: {:?}", score.lines.iter().map(|l| (l.timing_ms, l.mean_cents)).collect::<Vec<_>>());
            // And with a slow device as well, the delay is still found.
            let late = score_spans(&guide, &delayed(&altered(&guide, |_, m| m + off), 20), &spans, forgive);
            assert!(late.delay_ms.is_some_and(|ms| (ms - 200.0).abs() < 1.0), "{off} semitones: {:?}", late.delay_ms);
            assert!((late.total.unwrap() - score.total.unwrap()).abs() < 3.0, "{off} semitones: {:?} {:?}", late.total, score.total);
        }
    }

    #[test]
    fn a_line_scores_while_singing_what_it_scores_in_the_end() {
        let (guide, spans) = verse();
        let options = ScoreOptions { forgive_delay: true, ..Default::default() };
        let sung = altered(&delayed(&guide, 5), |i, m| m + 0.4 * (i as f32 * 0.013).sin());
        let whole = score_spans(&guide, &sung, &spans, options);
        let mut take = crate::live::LiveTake::default();
        let mut before = 0.0;
        for (i, (_, end, _)) in spans.iter().enumerate() {
            take.keep(&sung, before, end + 0.45);
            before = end + 0.45;
            let so_far = take.score(&guide, &spans[..=i], options);
            assert_eq!(so_far.lines.len(), i + 1, "every line that is over");
            assert!((so_far.lines[i].score.unwrap() - whole.lines[i].score.unwrap()).abs() < 1.0, "line {i}");
        }
        assert!((take.score(&guide, &spans, options).total.unwrap() - whole.total.unwrap()).abs() < 0.5);
    }

    #[test]
    fn range_of_the_singer() {
        let reference = melody(&SONG);
        let (lo, hi) = vocal_range(&reference).unwrap();
        assert_eq!((lo, hi), (60.0, 67.0));
        assert_eq!(vocal_range(&melody(&[])), None);
    }
}
