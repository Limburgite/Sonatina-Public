//! Practising on the karaoke page: going round a line or a few (a loop),
//! singing a line of the take again (punch-in), and a slower or faster
//! tempo with the pitch unchanged.
//!
//! What is kept, and why:
//!
//! * A take is one performance along the song's timeline, at the song's own
//!   tempo: the finished song is made from it. Singing round a loop, or at
//!   another tempo, is practice. It is followed and scored as it goes (pass
//!   by pass round a loop), and no audio is kept: passes round a loop lie on
//!   top of each other on the timeline, and a performance at 80 % does not
//!   fit the backing at its real tempo. Neither could become the take
//!   honestly, so the record key turns blue and says so.
//!   Only its last seconds stay in memory while it goes on, never on the
//!   disk: the lines are judged from them, without what the speakers played.
//! * Singing a line again (punch-in) is the one way to change part of a
//!   take. It needs the take's key and the original tempo. Playback starts
//!   two seconds before the line with the take heard; the take goes quiet
//!   for the line while it is sung again, and recording stops by itself a
//!   moment after it. The new line goes in between the quietest points
//!   near the line's ends (in the breaths), with 30 ms crossfades, on the
//!   timeline exactly as a whole take would be (the same latency
//!   compensation). The old version stays until the singer keeps the new
//!   one, and both can be compared round a loop. A new take, a moved or
//!   discarded one, or new lyrics (new lines) drop a line waiting to be sung
//!   again: it belonged to what was there before. The loop moves to the new
//!   lines over the same part of the song.

use super::{points, tracks, RawTake, Song, GUIDE};
use crate::env::Settings;
use crate::lang::tr;
use ams_core::{Error, Result};
use ams_dsp::pitch::{hz_to_midi, track_pitch, PitchTrack, HOP_SECS, VOICED_CONFIDENCE};
use ams_dsp::splice::{quiet_point, splice};
use ams_dsp::StreamResampler;
use ams_engine::{Deck, DeckClip};
use ams_project::{LyricLine, ProjectDir};
use ams_sing::session::{self, StoredTake, EDIT_REACH_SECS};
use ams_sing::{score_take, Score, ScoreOptions};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

/// The practice tempo, in percent of the original.
pub const MIN_TEMPO: u32 = 70;
pub const MAX_TEMPO: u32 = 130;
pub const TEMPO_STEP: u32 = 5;
/// Lead-in before the first looped line, in song seconds.
pub const PREROLL_SECS: f64 = 2.0;
/// What a loop plays after its last line.
const TAIL_SECS: f64 = 0.6;
/// How long recording goes on after the line sung again.
const PUNCH_TAIL_SECS: f64 = 0.8;
/// Crossfade where the new line meets the take.
const FADE_SECS: f64 = 0.03;
/// A loop where the song has no lines to go by.
pub const BARE_LOOP_SECS: f64 = 8.0;
/// Passes remembered for a loop.
const PASSES_KEPT: usize = 50;

/// Part of the song played over and over.
#[derive(Clone, Debug)]
pub struct Loop {
    /// The judged lines looped (first, last); `None` for a stretch of a song
    /// that has no lines.
    pub lines: Option<(usize, usize)>,
    /// From the first line's start to the last line's end.
    pub from: f64,
    pub to: f64,
    /// Scores of the passes sung round it, oldest first (`None`: nothing in
    /// it could be judged).
    pub passes: Vec<Option<f32>>,
}

impl Loop {
    /// What the deck goes round: the lines, a lead-in and a short tail.
    pub fn span(&self, duration: f64) -> (f64, f64) {
        ((self.from - PREROLL_SECS).max(0.0), (self.to + TAIL_SECS).min(duration))
    }

    /// Whether a pass heard from song second `a` to `b` went through all of it.
    fn sung_through(&self, (a, b): (f64, f64)) -> bool {
        a <= self.from + 0.3 && b >= self.to - 0.3
    }
}

/// Practice singing in progress: followed and scored, not kept.
pub struct Run {
    /// How many jumps playback had made when the pass in progress began.
    pub(super) jumps: u64,
    /// The earliest and latest song time heard in the pass in progress.
    heard: Option<(f64, f64)>,
    /// Passes of the loop before this run began.
    passes_before: usize,
}

/// A pass round the loop that is over and being judged.
struct Judging {
    job: Receiver<Option<Score>>,
    /// The loop it went round, and its first line.
    span: (f64, f64),
    first: Option<usize>,
    /// How many of its lines were judged while it was sung.
    said: usize,
}

/// A line sung again, before it is kept or thrown away.
pub struct Review {
    /// The whole take with the new line in it.
    samples: Vec<f32>,
    /// Where the new line went in (song seconds).
    pub cut: (f64, f64),
    /// The take's pitch with the new line, as drawable points.
    pub points: Vec<(f64, f32)>,
    /// The lines' score before and after; the take's total before and after.
    pub line_before: Option<f32>,
    pub line_after: Option<f32>,
    pub total_before: Option<f32>,
    pub total_after: Option<f32>,
    /// Which version is being heard.
    pub hearing_new: bool,
}

pub enum Stage {
    /// Waiting: the take is heard round a loop over the lines.
    Ready,
    Recording,
    Review(Box<Review>),
}

pub struct Punch {
    pub lines: (usize, usize),
    pub from: f64,
    pub to: f64,
    pub stage: Stage,
    /// The take around the lines, as the deck plays it.
    old: DeckClip,
    /// Song seconds the clips cover.
    window: (f64, f64),
    /// Why the last attempt changed nothing, shown while ready.
    pub note: Option<String>,
    /// The take it was begun on (asset, rate, length, start), so that a new
    /// version is never put into another take.
    made_from: (String, u32, usize, f64),
}

pub struct Practice {
    pub looped: Option<Loop>,
    pub run: Option<Run>,
    pub punch: Option<Punch>,
    /// Tempo heard, and asked for (they differ while it is computed), in percent.
    pub tempo: u32,
    pub tempo_wanted: u32,
    /// Something to tell the singer once.
    pub note: Option<String>,
    judging: Option<Judging>,
    /// How long after it was played what is sung to it was heard last.
    pub(super) delay_secs: f64,
    /// What a test has the microphone hear.
    #[cfg(test)]
    pub(super) pretended: Option<ams_engine::Heard>,
    /// Number of the latest key or tempo job: an earlier one still running
    /// gives up.
    jobs: Arc<AtomicU64>,
    // Only the worker threads take this lock. Repeated key changes must
    // not decode two full-length stems for every intermediate setting.
    stem_worker: Arc<std::sync::Mutex<()>>,
    /// A dropped line-sung-again left the deck with its recordings (silenced)
    /// and the original singer turned down: open a plain one at the next tick.
    reopen_due: bool,
    /// Rebuild only the audio buffers, never the project or the editing history.
    pub(super) output_rate: Option<u32>,
}

impl Drop for Practice {
    fn drop(&mut self) {
        // Closing the song also cancels a conversion that is already running.
        self.jobs.fetch_add(1, Relaxed);
    }
}

impl Default for Practice {
    fn default() -> Self {
        Practice { looped: None, run: None, punch: None, tempo: 100, tempo_wanted: 100, note: None, judging: None, delay_secs: 0.0, #[cfg(test)] pretended: None, jobs: Arc::default(), stem_worker: Arc::default(), reopen_due: false, output_rate: None }
    }
}

impl Practice {
    pub(super) fn heard_lately(&self, deck: &Deck, secs: f64) -> Option<ams_engine::Heard> {
        #[cfg(test)]
        if let Some(heard) = &self.pretended {
            return Some(heard.clone());
        }
        deck.heard_lately(secs)
    }
}

/// Mono audio from `rate` to `to`.
fn resample(samples: &[f32], rate: u32, to: u32) -> Result<Vec<f32>> {
    if rate == to {
        return Ok(samples.to_vec());
    }
    let mut resampler = StreamResampler::new(rate, to, 1)?;
    let mut out = Vec::with_capacity((samples.len() as f64 * to as f64 / rate as f64) as usize + 64);
    resampler.push(samples, &mut out)?;
    resampler.finish(&mut out)?;
    Ok(out)
}

/// Song seconds `a..b` of a mono recording whose first sample is at song
/// second `start`, at the rate `out_rate` (silence where it has no audio).
fn window_of(samples: &[f32], rate: u32, start: f64, (a, b): (f64, f64), out_rate: u32) -> Result<Vec<f32>> {
    let first = ((a - start) * rate as f64).round() as i64;
    let count = ((b - a) * rate as f64).round().max(0.0) as usize;
    let part: Vec<f32> = (0..count as i64).map(|k| first + k).map(|i| if i >= 0 && (i as usize) < samples.len() { samples[i as usize] } else { 0.0 }).collect();
    resample(&part, rate, out_rate)
}

/// Loudness of what is sung or played: the mean square of the louder half
/// of 50 ms blocks, so that rests do not count.
fn active_level(samples: &[f32], rate: u32) -> f32 {
    let block = (rate as usize / 20).max(1);
    let mut blocks: Vec<f32> = samples.chunks(block).map(|b| b.iter().map(|s| s * s).sum::<f32>() / b.len() as f32).collect();
    if blocks.is_empty() {
        return 0.0;
    }
    blocks.sort_by(|a, b| b.total_cmp(a));
    let half = &blocks[..blocks.len().div_ceil(2)];
    (half.iter().sum::<f32>() / half.len() as f32).sqrt()
}

/// The score of `lines`, sung as `points` from song second `from` to `to`.
pub(super) fn judge_practice(reference: &PitchTrack, points: &[(f64, f32)], lines: &[LyricLine], from: f64, to: f64, key: i32) -> Score {
    let sung = pitch_of(points, from - 0.5, to + 0.5);
    score_take(reference, &sung, Some(lines), ScoreOptions { key_shift: key as f32, forgive_delay: true, ..Default::default() })
}

/// What singing them was worth: the mean of the lines.
fn of_lines(score: &Score) -> Option<f32> {
    mean(score.lines.iter().filter_map(|l| l.score))
}

/// Pitch points (song seconds, MIDI) as a track over `from..to`.
pub(super) fn pitch_of(points: &[(f64, f32)], from: f64, to: f64) -> PitchTrack {
    let frames = ((to - from) / HOP_SECS).ceil().max(1.0) as usize + 1;
    let mut sung = PitchTrack { hop_secs: HOP_SECS, offset_secs: from, midi: vec![0.0; frames], confidence: vec![0.0; frames] };
    let first = points.partition_point(|(t, _)| *t < from);
    let mut previous: Option<(usize, f64, f32)> = None;
    for (t, midi) in &points[first..] {
        let i = ((t - from) / HOP_SECS).round() as usize;
        if i >= frames {
            break;
        }
        // Ten millisecond microphone hops are 13 ms apart at 130%.
        // A missing frame every 3-4 points would cause the 50 ms
        // voiced-run filter to drop even a continuously sung line.
        if let Some((j, at, m)) = previous {
            if i == j + 2 && t - at <= 0.014 && (m - midi).abs() < 1.0 {
                sung.midi[j + 1] = (m + midi) * 0.5;
                sung.confidence[j + 1] = 1.0;
            }
        }
        previous = Some((i, *t, *midi));
        sung.midi[i] = *midi;
        sung.confidence[i] = 1.0;
    }
    sung
}

/// What tells one take from another for a line sung again into it.
fn take_identity(take: &StoredTake, raw: &RawTake) -> (String, u32, usize, f64) {
    (take.asset.id.clone(), raw.rate, raw.samples.len(), take.song_start_secs)
}

fn mean(values: impl Iterator<Item = f32>) -> Option<f32> {
    let (sum, n) = values.fold((0.0, 0), |(s, n), v| (s + v, n + 1));
    (n > 0).then(|| sum / n as f32)
}

/// Where to cut near `near` (a sample of `old`): the quietest place, in
/// `old` and in `new` (which begins at sample `offset` of `old`) together,
/// from `before` samples ahead of it to `after` past it.
fn cut_near(old: &[f32], new: &[f32], offset: i64, near: usize, before: usize, after: usize, block: usize) -> usize {
    let from = near.saturating_sub(before + block);
    let to = (near + after + block).min(old.len());
    if to <= from {
        return near.min(old.len());
    }
    let aligned: Vec<f32> = (from..to).map(|i| i as i64 - offset).map(|j| if j >= 0 && (j as usize) < new.len() { new[j as usize] } else { 0.0 }).collect();
    from + quiet_point(&old[from..to], Some(&aligned), near - from, before.min(near - from), after, block)
}

/// How far into a line a cut may move to find a quiet place (line ends are
/// only known to about this).
const CUT_INTO_LINE_SECS: f64 = 0.05;

/// Where a new version of the lines `line` (samples of `old`) goes in:
/// the samples to cut at, each in the quietest place both recordings share
/// near a line's end, never into the neighbouring lines (`room`: the end
/// of the line before, the start of the line after) and only where `new`
/// (beginning at sample `offset` of `old`) has audio, with room for fades
/// of `fade` samples. `None` when the new recording does not cover the
/// lines: the old take would be left inside them.
fn place_cuts(old: &[f32], new: &[f32], offset: i64, rate: u32, (from, to): (usize, usize), (before, after): (usize, usize), fade: usize) -> Option<(usize, usize)> {
    let samples = |secs: f64| (secs * rate as f64).round() as usize;
    let (slack, gap, most) = (samples(CUT_INTO_LINE_SECS), samples(0.05), samples(0.4));
    let lead = from.saturating_sub(before).saturating_sub(gap).clamp(gap, most);
    let trail = after.saturating_sub(to).saturating_sub(gap).clamp(gap, most);
    let block = samples(0.01).max(1);
    let cut_from = cut_near(old, new, offset, from, lead, slack, block);
    let cut_to = cut_near(old, new, offset, to, slack, trail, block);
    // Only where the new recording has audio, with room for the fades.
    let cut_from = cut_from.max(offset.max(0) as usize + fade);
    let cut_to = cut_to.min(((offset + new.len() as i64).max(0) as usize).min(old.len()).saturating_sub(fade));
    (cut_from <= from + slack && cut_to + slack >= to && cut_to > cut_from + 2 * fade).then_some((cut_from, cut_to))
}

/// The lines (first, last) of `spans` over song seconds `from..to`: those
/// whose middle lies in it; else the one it lies in or is nearest to.
/// `None` when there are no lines.
fn lines_over(spans: &[(f64, f64, String)], from: f64, to: f64) -> Option<(usize, usize)> {
    let inside: Vec<usize> = (0..spans.len()).filter(|i| (from..=to).contains(&((spans[*i].0 + spans[*i].1) / 2.0))).collect();
    if let (Some(first), Some(last)) = (inside.first(), inside.last()) {
        return Some((*first, *last));
    }
    let centre = (from + to) / 2.0;
    let distance = |i: usize| (spans[i].0 - centre).max(centre - spans[i].1).max(0.0);
    (0..spans.len()).min_by(|a, b| distance(*a).total_cmp(&distance(*b))).map(|i| (i, i))
}

impl Song {
    /// Why singing cannot start yet while the song is being recomputed.
    pub(super) fn busy_text(&self) -> &'static str {
        if self.practice.output_rate.is_some() {
            tr("正在切换音频设备。")
        } else if self.key_wanted == self.key {
            tr("正在变速，请稍等几秒再开始")
        } else {
            tr("正在变调，请稍等几秒再开始")
        }
    }

    pub fn tempo_factor(&self) -> f64 {
        self.practice.tempo as f64 / 100.0
    }

    /// Whether the record key would practise (follow and score, keep no
    /// audio) rather than record a take.
    pub fn records_practice(&self) -> bool {
        self.practice.run.is_some() || (self.practice.punch.is_none() && (self.practice.looped.is_some() || self.practice.tempo_wanted != 100))
    }

    /// Practice singing is in progress.
    pub fn practising(&self) -> bool {
        self.practice.run.is_some()
    }

    /// Whether the record key practises, sings a line again or stops either.
    pub fn practice_owns_record(&self) -> bool {
        self.practising() || self.practice.punch.is_some() || (!self.is_recording() && self.records_practice())
    }

    pub fn punch_recording(&self) -> bool {
        matches!(self.practice.punch.as_ref().map(|p| &p.stage), Some(Stage::Recording))
    }

    /// A new version of a line waits to be kept or undone.
    pub fn punch_waiting(&self) -> bool {
        matches!(self.practice.punch.as_ref().map(|p| &p.stage), Some(Stage::Review(_)))
    }

    /// Step aside for what plays the song straight through (the lyrics
    /// editor): no line waiting to be sung again, no loop.
    pub fn leave_practice(&mut self, settings: &Settings) -> Result<()> {
        if self.practising() {
            self.finish_practice();
        }
        self.undo_punch(settings)?;
        self.loop_off();
        Ok(())
    }

    /// Compute the song in the wanted key and tempo, off the UI thread.
    /// A job asked for while another runs replaces it: the earlier one stops
    /// at its next check (a few hundred milliseconds of audio at most) and
    /// frees its memory, so that stepping through tempi does not pile up
    /// work.
    pub(super) fn start_job(&mut self) {
        let (key, tempo) = (self.key_wanted, self.practice.tempo_wanted);
        let (tx, rx) = channel();
        let (root, parts, rate, ctx) = (self.dir.root.clone(), self.parts.clone(), self.practice.output_rate.unwrap_or(self.rate), self.ctx.clone());
        let jobs = self.practice.jobs.clone();
        let serial = jobs.fetch_add(1, Relaxed) + 1;
        let gate = self.practice.stem_worker.clone();
        std::thread::spawn(move || {
            let go_on = move || jobs.load(Relaxed) == serial;
            let _guard = gate.lock().unwrap_or_else(|e| e.into_inner());
            if !go_on() { return; }
            let change = |audio: Vec<f32>| -> Result<Option<Vec<f32>>> {
                if tempo == 100 && key == 0 {
                    return Ok(Some(audio));
                }
                ams_dsp::stretch::change_tempo_and_key_while(&audio, 2, rate, tempo as f64 / 100.0, key as f32, &go_on)
            };
            let run = || -> Result<Option<(Vec<f32>, Vec<f32>)>> {
                let (dir, _) = ProjectDir::open(&root)?;
                if !go_on() { return Ok(None); }
                let backing = session::load_for_deck(&dir, &parts.accompaniment, rate)?;
                if !go_on() { return Ok(None); }
                let vocals = session::load_for_deck(&dir, &parts.vocals, rate)?;
                if !go_on() { return Ok(None); }
                // The two parts at once: half the wait.
                std::thread::scope(|scope| {
                    let other = scope.spawn(|| change(vocals));
                    let backing = change(backing)?;
                    let vocals = other.join().map_err(|_| Error::Invalid("tempo change failed".into()))??;
                    Ok(backing.zip(vocals))
                })
            };
            let result = match run() {
                Ok(Some(parts)) => Ok(parts),
                // Replaced by a later job, whose result is the one wanted.
                Ok(None) => return,
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(((key, tempo), result));
            ctx.request_repaint();
        });
        self.key_job = Some(rx);
    }

    /// Ask for the song at `percent` of its tempo, pitch unchanged.
    pub fn set_tempo(&mut self, percent: u32) {
        let percent = percent.clamp(MIN_TEMPO, MAX_TEMPO);
        if percent == self.practice.tempo_wanted || self.practice.output_rate.is_some() || self.is_recording() || self.practice.punch.is_some() {
            return;
        }
        self.practice.tempo_wanted = percent;
        self.start_job();
    }

    /// Housekeeping at every tick: the deck a dropped line-sung-again left
    /// behind is replaced by a plain one (with the settings' volumes).
    pub(super) fn practice_upkeep(&mut self, settings: &Settings) -> Result<()> {
        if self.practice.reopen_due && !self.is_recording() {
            let waiting = self.punch_waiting();
            if waiting || self.practice.punch.is_none() {
                self.practice.reopen_due = false;
                let (clips, choice) = self.output_clips(self.rate)?;
                self.reopen(clips, settings)?;
                self.deck.choose_clip(choice);
                if waiting {
                    self.deck.set_gain(GUIDE, 0.0);
                }
            }
        }
        Ok(())
    }

    /// A line being sung again (or waiting for it) no longer fits the take
    /// or the lines: drop it. `why` is told when a new version that was not
    /// kept is lost. Its recordings go quiet at once; the deck is replaced
    /// at the next tick.
    fn drop_punch(&mut self, why: &str) {
        let Some(punch) = self.practice.punch.take() else { return };
        match punch.stage {
            Stage::Recording => {
                self.deck.pause();
                self.deck.discard_take();
                self.live.clear();
                self.clear_live_score();
            }
            Stage::Review(_) => self.practice.note = Some(why.to_string()),
            Stage::Ready => {}
        }
        self.deck.set_gate(None);
        self.deck.choose_clip(None);
        self.practice.reopen_due = true;
    }

    /// The take was replaced, moved or thrown away.
    pub(super) fn take_changed(&mut self) {
        self.drop_punch(tr("现有录音变了，刚重录的这一句没有保留。"));
    }

    /// The lyrics changed, and with them the lines: a line waiting to be
    /// sung again is dropped (it was cut by the old lines), and the loop
    /// moves to the new lines over the same part of the song.
    pub(super) fn lines_changed(&mut self) {
        self.drop_punch(tr("歌词的分句变了，刚重录的这一句没有保留。"));
        let Some(old) = self.practice.looped.take() else { return };
        let mut new = match lines_over(&self.spans, old.from, old.to) {
            Some((a, b)) => Loop { lines: Some((a, b)), from: self.spans[a].0, to: self.spans[b].1, passes: Vec::new() },
            None => Loop { lines: None, from: old.from, to: old.to, passes: Vec::new() },
        };
        // The passes still count when the loop is where it was.
        if (new.from - old.from).abs() < 1e-6 && (new.to - old.to).abs() < 1e-6 {
            new.passes = old.passes;
        }
        match self.deck.set_loop(Some(new.span(self.deck.duration_secs()))) {
            Ok(()) => self.practice.looped = Some(new),
            Err(_) => {
                let _ = self.deck.set_loop(None);
            }
        }
    }

    /// A new deck for the same song, at the same place, with `clips` laid
    /// over it; tempo and loop carry over.
    pub(super) fn reopen(&mut self, clips: Vec<DeckClip>, settings: &Settings) -> Result<()> {
        let deck = Deck::open_with_clips(tracks(&self.stems, settings), clips, self.rate)?;
        self.install_deck(deck, settings, true)
    }

    /// Keep a review's A/B selection and rebuild both clips from the original
    /// take, never resampling an already resampled window on successive swaps.
    pub(super) fn output_clips(&self, rate: u32) -> Result<(Vec<DeckClip>, Option<usize>)> {
        let Some(p) = &self.practice.punch else { return Ok((Vec::new(), None)) };
        let (_, source_rate, _, start) = &p.made_from;
        let make = |samples: &[f32]| -> Result<DeckClip> {
            Ok(DeckClip {
                start_frame: (p.window.0 * rate as f64).round() as i64,
                samples: Arc::new(window_of(samples, *source_rate, *start, p.window, rate)?),
                gain: p.old.gain,
            })
        };
        let old = if rate == self.rate { p.old.clone() } else {
            let raw = self.raw_take.as_ref().ok_or_else(|| Error::Invalid("missing take".into()))?;
            make(&raw.samples)?
        };
        match &p.stage {
            Stage::Ready => Ok((vec![old], Some(0))),
            Stage::Review(r) => Ok((vec![old, make(&r.samples)?], Some(usize::from(r.hearing_new)))),
            Stage::Recording => Err(Error::Invalid(tr("录音时不能切换设备。").into())),
        }
    }

    pub fn change_output(&mut self, settings: &Settings) -> Result<()> {
        if self.is_recording() { return Err(Error::Invalid(tr("录音时不能切换设备。").into())); }
        if self.key_busy() { return Err(Error::Invalid(self.busy_text().into())); }
        let (rate, _) = Deck::output_format()?;
        self.stop_preview();
        if rate == self.rate {
            return self.install_output(self.stems.clone(), rate, settings);
        }
        // Reuse the background stem loader for the new sample rate. The
        // existing deck remains valid until *all* replacement audio is ready.
        self.practice.output_rate = Some(rate);
        self.start_job();
        Ok(())
    }

    pub(super) fn install_output(&mut self, stems: super::Stems, rate: u32, settings: &Settings) -> Result<()> {
        let (clips, choice) = self.output_clips(rate)?;
        let old = clips.first().cloned();
        let deck = self.deck.replacement_output(tracks(&stems, settings), clips, rate)?;
        deck.choose_clip(choice);
        if self.punch_waiting() { deck.set_gain(GUIDE, 0.0); }
        if let (Some(p), Some(old)) = (&mut self.practice.punch, old) { p.old = old; }
        self.stop_preview();
        self.rate = rate;
        self.stems = stems;
        self.install_deck(deck, settings, false)
    }

    pub(super) fn install_deck(&mut self, mut deck: Deck, settings: &Settings, keep_mic: bool) -> Result<()> {
        let (position, playing, had_input) = (self.deck.position_secs(), self.deck.is_playing(), self.deck.input_device().is_some());
        self.deck.pause();
        deck.install_monitor_guide(&self.melody, self.key);
        super::install_key(&deck, self.song_key.as_ref(), self.key);
        settings.apply_live(&deck,self.monitor_key.map(|s|s.shifted(self.key)));
        deck.set_monitor(settings.monitor, settings.monitor_gain, settings.monitor_reverb);
        deck.set_tempo(self.tempo_factor());
        deck.seek(position);
        if let Some(looped) = &self.practice.looped {
            let _ = deck.set_loop(Some(looped.span(deck.duration_secs())));
        }
        // The old deck lets go of the microphone first: in exclusive mode
        // (and with ASIO) the new one could not open it otherwise, and the
        // microphone would close without a word.
        let reopened = if had_input && keep_mic {
            self.deck.close_input();
            deck.open_input()
        } else {
            Ok(())
        };
        if playing {
            deck.play();
        }
        self.deck = deck;
        // A frame from the previous stream belongs to its old key/clock.
        self.mic_preview.clear();
        self.mic_fresh = None;
        reopened?;
        Ok(())
    }

    // ---------------------------------------------------------------- loop

    /// Go round judged lines `first..=last`.
    pub fn loop_lines(&mut self, first: usize, last: usize) {
        let (first, last) = (first.min(last), first.max(last));
        let (Some(a), Some(b)) = (self.spans.get(first), self.spans.get(last)) else { return };
        self.set_loop(Loop { lines: Some((first, last)), from: a.0, to: b.1, passes: Vec::new() });
    }

    /// Go round `from..to` of a song without lines.
    pub fn loop_range(&mut self, from: f64, to: f64) {
        let duration = self.deck.duration_secs();
        let (from, to) = (from.clamp(0.0, duration), to.clamp(0.0, duration));
        if to - from < 1.0 {
            return;
        }
        self.set_loop(Loop { lines: None, from, to, passes: Vec::new() });
    }

    fn set_loop(&mut self, looped: Loop) {
        if self.is_recording() || self.practice.punch.is_some() {
            return;
        }
        let same = self.practice.looped.as_ref().is_some_and(|l| l.lines == looped.lines && (l.from - looped.from).abs() < 1e-6 && (l.to - looped.to).abs() < 1e-6);
        if same {
            return;
        }
        let span = looped.span(self.deck.duration_secs());
        if self.deck.set_loop(Some(span)).is_err() {
            return;
        }
        // Straight to the lead-in, unless already inside the loop.
        let now = self.deck.position_secs();
        if !self.deck.is_playing() || now < span.0 || now >= span.1 {
            self.deck.seek(span.0);
        }
        self.practice.looped = Some(looped);
    }

    /// Stop going round; playback carries on.
    pub fn loop_off(&mut self) {
        if self.is_recording() || self.practice.punch.is_some() {
            return;
        }
        self.practice.looped = None;
        let _ = self.deck.set_loop(None);
    }

    /// The loop for the line at the playhead, or a stretch from it when the
    /// song has no lines.
    pub fn loop_here(&mut self) {
        let now = self.deck.position_secs();
        // Just before a line (in its lead-in) counts as that line.
        match self.spans.iter().position(|(start, _, _)| *start > now + 0.05).filter(|i| self.spans[*i].0 - now < 1.0).or_else(|| self.line_at(now)) {
            Some(line) => self.loop_lines(line, line),
            None if self.spans.is_empty() => self.loop_range(now, now + BARE_LOOP_SECS),
            None => self.loop_lines(0, 0),
        }
    }

    // ------------------------------------------------------------ practice

    /// Practise singing: from the loop's lead-in round the loop, or from
    /// here at another tempo. Followed and scored, not kept.
    pub fn start_practice(&mut self, settings: &Settings) -> Result<()> {
        if self.key_busy() {
            return Err(Error::Invalid(self.busy_text().into()));
        }
        self.stop_preview();
        self.deck.open_input()?;
        self.live.clear();
        self.last_voice = None;
        self.clear_live_score();
        self.apply_gains(settings);
        let passes_before = self.practice.looped.as_ref().map_or(0, |l| l.passes.len());
        if let Some(looped) = &self.practice.looped {
            self.deck.seek(looped.span(self.deck.duration_secs()).0);
        } else if self.deck.ended() {
            self.deck.seek(0.0);
        }
        self.deck.start_practice()?;
        self.deck.play();
        self.practice.run = Some(Run { jumps: 0, heard: None, passes_before });
        Ok(())
    }

    /// Stop practising and say how it went.
    pub fn finish_practice(&mut self) {
        self.deck.pause();
        self.settle_pass(true);
        // The pass in progress counts if it got through the lines; practice
        // along the song is about those it went all the way through.
        let heard = self.practice.run.as_ref().and_then(|run| run.heard);
        let (mut through, mut lines) = (None, 0);
        if let (Some(looped), Some(heard)) = (&self.practice.looped, heard) {
            through = looped.sung_through(heard).then_some((looped.lines, looped.from, looped.to));
        } else if let Some((a, b)) = heard {
            let whole: Vec<usize> = (0..self.spans.len()).filter(|i| self.spans[*i].0 >= a - 0.3 && self.spans[*i].1 <= b + 0.3).collect();
            if let (Some(first), Some(last)) = (whole.first(), whole.last()) {
                (through, lines) = (Some((Some((*first, *last)), self.spans[*first].0, self.spans[*last].1)), whole.len());
            }
        }
        // Judged from what is in memory, which the next step clears.
        let sung = through.and_then(|(lines, from, to)| self.practice_of(self.live.clone(), lines, from, to));
        self.deck.discard_take();
        self.clear_live_score();
        let Some(run) = self.practice.run.take() else { return };
        let score = sung.and_then(|sung| of_lines(&sung.judge()));
        let tempo = self.practice.tempo;
        let note = match self.practice.looped.clone() {
            Some(_) => {
                if through.is_some() { self.push_pass(score); }
                let passes = self.practice.looped.as_ref().map_or(&[][..], |l| &l.passes[run.passes_before.min(l.passes.len())..]);
                let best = passes.iter().flatten().fold(None, |b: Option<f32>, s| Some(b.map_or(*s, |b| b.max(*s))));
                match (passes.len(), best) {
                    (0, _) => tr("没有唱完整的一遍，这一轮没有打分。").to_string(),
                    (n, Some(best)) => tf!("这一轮唱了 {n} 遍，最好的一遍 {best} 分。", n = n, best = format!("{best:.0}")),
                    (n, None) => tf!("这一轮唱了 {n} 遍。", n = n),
                }
            }
            None => match score {
                Some(score) => tf!("练唱 {score} 分（{n} 句，速度 {tempo}%）。练唱不保存录音。", score = format!("{score:.0}"), n = lines, tempo = tempo),
                None => tr("练唱结束：没有唱完整的一句，没有打分。练唱不保存录音。").to_string(),
            },
        };
        self.practice.note = Some(note);
    }

    fn push_pass(&mut self, score: Option<f32>) {
        if let Some(looped) = self.practice.looped.as_mut() {
            looped.passes.push(score);
            if looped.passes.len() > PASSES_KEPT {
                looped.passes.remove(0);
            }
        }
    }

    /// The lines this singing is about: all of them, or those looped or sung
    /// again and not what leads in to them.
    pub(super) fn lines_meant(&self) -> std::ops::Range<usize> {
        let some = match &self.practice.punch {
            Some(punch) => Some(punch.lines),
            None => self.practice.looped.as_ref().and_then(|l| l.lines),
        };
        let all = self.spans.len();
        some.map_or(0..all, |(first, last)| first.min(all)..(last + 1).min(all))
    }

    /// A pass round the loop is over: score it if it went through the lines.
    fn end_pass(&mut self) {
        self.settle_pass(true);
        let Some(run) = self.practice.run.as_mut() else { return };
        let heard = run.heard.take();
        let live = std::mem::take(&mut self.live);
        let said = self.live_score.score.as_ref().map_or(0, |s| s.lines.len());
        let line = self.live_line.take();
        let looped = self.practice.looped.clone().filter(|l| heard.is_some_and(|heard| l.sung_through(heard)));
        let sung = looped.as_ref().and_then(|l| self.practice_of(live, l.lines, l.from, l.to));
        self.clear_live_score();
        let Some(looped) = looped else { return };
        let first = looped.lines.map(|(first, _)| first);
        // What is said about the last line stays until the next is over.
        self.live_line = line.filter(|_| first.is_some());
        let (tx, job) = channel();
        self.practice.judging = Some(Judging { job, span: (looped.from, looped.to), first, said });
        let listens = sung.as_ref().is_some_and(|sung| sung.practised.is_some());
        let ctx = self.ctx.clone();
        let work = move || {
            let _ = tx.send(sung.map(|sung| sung.judge()));
            ctx.request_repaint();
        };
        if listens { drop(std::thread::spawn(work)); } else { work(); self.settle_pass(true); }
    }

    /// Take over what the pass that is over was worth, once that is known.
    fn settle_pass(&mut self, wait: bool) {
        let Some(pass) = self.practice.judging.take() else { return };
        let judged = match if wait { pass.job.recv().map_err(|_| TryRecvError::Disconnected) } else { pass.job.try_recv() } {
            Ok(judged) => judged,
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => return self.practice.judging = Some(pass),
        };
        if self.practice.looped.as_ref().is_none_or(|l| (l.from, l.to) != pass.span) {
            return;
        }
        // The last line is said here only if there was no time for it while
        // singing, and not once the next pass has said something.
        if let (Some(score), Some(first), None) = (&judged, pass.first, &self.live_score.score) {
            match score.lines.iter().rposition(|l| l.score.is_some()) {
                Some(i) if i >= pass.said => self.live_line = Some((first + i, score.lines[i].clone())),
                Some(_) => {}
                None => self.live_line = None,
            }
        }
        self.push_pass(judged.as_ref().and_then(of_lines));
    }

    /// The mean score of lines `first..=last` (or of `from..to` when the
    /// song has no lines) sung as `points`.
    pub(crate) fn score_points(&self, points: &[(f64, f32)], lines: Option<(usize, usize)>, from: f64, to: f64) -> Option<f32> {
        of_lines(&judge_practice(self.practice_melody(lines.is_some()), points, &self.lines_to_judge(lines, from, to)?, from, to, self.key))
    }

    pub(super) fn lines_to_judge(&self, lines: Option<(usize, usize)>, from: f64, to: f64) -> Option<Vec<LyricLine>> {
        Some(match lines {
            Some((a, b)) => self.spans.get(a..=b)?.iter().map(|(s, e, t)| LyricLine { start: *s, end: Some(*e), text: t.clone() }).collect(),
            None => vec![LyricLine { start: from, end: Some(to), text: String::new() }],
        })
    }

    /// A dragged time range can start or end in a lyric gap. Its synthetic
    /// line must not make the entire gap singable again.
    pub(super) fn practice_melody(&self, by_lines: bool) -> &PitchTrack {
        if by_lines { &self.melody } else { &self.targets.melody }
    }

    /// Place the pitch the microphone heard on the song's timeline: through
    /// every pass of a loop, at any tempo.
    pub(super) fn follow_live(&mut self, settings: &Settings) -> Option<f64> {
        self.settle_pass(false);
        let mut observed = None;
        let pending = std::mem::take(&mut self.pending);
        let delay = self.deck.latency_secs() + settings.latency_trim_ms as f64 / 1000.0;
        self.practice.delay_secs = delay;
        for p in &pending {
            let Some((jumps, secs)) = self.deck.locate(p.take_secs, delay) else { continue };
            // Include silence. Finalizing too early drops late microphone
            // frames when the audio device has latency or practice is fast.
            observed = Some(secs);
            let new_pass = self.practice.run.as_ref().is_some_and(|run| jumps != run.jumps);
            if new_pass {
                self.end_pass();
                if let Some(run) = self.practice.run.as_mut() {
                    run.jumps = jumps;
                }
            }
            if let Some(run) = self.practice.run.as_mut() {
                run.heard = Some(run.heard.map_or((secs, secs), |(a, b)| (a.min(secs), b.max(secs))));
            }
            if p.frame.f0 > 0.0 && p.frame.confidence >= VOICED_CONFIDENCE && p.frame.rms >= 0.0015 {
                self.live.push((secs, hz_to_midi(p.frame.f0)));
                self.last_voice = Some(std::time::Instant::now());
            }
        }
        self.pending = pending;
        observed
    }

    /// While recording: stop practice or a line sung again when it is done.
    /// Returns whether it stopped here.
    pub(super) fn practice_tick(&mut self, settings: &Settings) -> Result<bool> {
        if self.practice.run.is_some() {
            if self.deck.take_ended() {
                self.finish_practice();
                return Ok(true);
            }
            return Ok(false);
        }
        if let Some(punch) = self.practice.punch.as_ref().filter(|p| matches!(p.stage, Stage::Recording)) {
            // What the microphone takes in now was sung to what played this
            // long ago: wait until the tail has been sung, not only played.
            if self.deck.take_ended() || self.deck.position_secs() - self.punch_delay(settings) >= punch.to + PUNCH_TAIL_SECS {
                self.finish_punch(settings);
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How long after it was played what is sung to it reaches the take:
    /// the device latency and the alignment setting (never less than none).
    fn punch_delay(&self, settings: &Settings) -> f64 {
        (self.deck.latency_secs() + settings.latency_trim_ms as f64 / 1000.0).max(0.0)
    }

    // ------------------------------------------------------------ punch-in

    /// Why the looped lines cannot be sung again into the take, if they
    /// cannot (in the interface language).
    pub fn punch_blocked(&self) -> Option<String> {
        let looped = self.practice.looped.as_ref()?;
        let Some((first, last)) = looped.lines else { return Some(tr("这首歌没有分句，不能单句重录").into()) };
        let (Some(take), Some(raw)) = (&self.take, &self.raw_take) else { return Some(tr("先完整唱一遍，有了录音才能单句重录").into()) };
        if self.take_key != self.key || self.key_wanted != self.key {
            return Some(tf!("现有录音是在「{n}」下唱的，换回这个调才能重录", n = crate::app::key_label(self.take_key)));
        }
        if self.practice.tempo != 100 || self.practice.tempo_wanted != 100 {
            return Some(tr("单句重录要在 100% 速度下进行").into());
        }
        // A key or tempo job still running would replace the deck the take
        // is heard on.
        if self.key_busy() {
            return Some(self.busy_text().into());
        }
        let end = take.song_start_secs + raw.samples.len() as f64 / raw.rate as f64;
        let inside = self.spans.get(first).zip(self.spans.get(last)).is_some_and(|(a, b)| a.0 - 0.2 >= take.song_start_secs && b.1 + 0.2 <= end);
        if !inside {
            return Some(tr("这几句不在现有录音的范围里").into());
        }
        None
    }

    /// Get ready to sing the looped lines again: the take is heard round
    /// the loop until recording starts.
    pub fn begin_punch(&mut self, settings: &Settings) -> Result<()> {
        if let Some(reason) = self.punch_blocked() {
            return Err(Error::Invalid(reason));
        }
        if self.is_recording() || self.practice.punch.is_some() {
            return Ok(());
        }
        let looped = self.practice.looped.clone().unwrap();
        let (take, raw) = (self.take.as_ref().unwrap(), self.raw_take.as_ref().unwrap());
        let duration = self.deck.duration_secs();
        let window = ((looped.from - PREROLL_SECS - 0.5).max(0.0), (looped.to + PUNCH_TAIL_SECS + 0.5).min(duration));
        let old = window_of(&raw.samples, raw.rate, take.song_start_secs, window, self.rate)?;
        // As loud as the backing, so that it can be heard against it.
        let first = (window.0 * self.rate as f64) as usize;
        let backing: Vec<f32> = self.stems[super::BACKING].chunks_exact(2).skip(first).take(old.len()).map(|f| 0.5 * (f[0] + f[1]) * settings.backing_gain).collect();
        let (voice, music) = (active_level(&old, self.rate), active_level(&backing, self.rate));
        let gain = if voice > 1e-5 && music > 1e-5 { (music / voice * 0.9).clamp(0.5, 8.0) } else { 1.0 };
        let old = DeckClip { start_frame: (window.0 * self.rate as f64).round() as i64, samples: Arc::new(old), gain };
        let made_from = take_identity(take, raw);
        self.practice.punch = Some(Punch { lines: looped.lines.unwrap(), from: looped.from, to: looped.to, stage: Stage::Ready, old: old.clone(), window, note: None, made_from });
        self.reopen(vec![old], settings)?;
        self.deck.choose_clip(Some(0));
        self.deck.pause();
        self.deck.seek(looped.span(duration).0);
        Ok(())
    }

    /// Sing the lines again: from the lead-in, the take heard up to them.
    pub fn punch_record(&mut self, settings: &Settings) -> Result<()> {
        if self.key_busy() {
            return Err(Error::Invalid(self.busy_text().into()));
        }
        let Some(punch) = self.practice.punch.as_ref() else { return Ok(()) };
        let (from, to) = (punch.from, punch.to);
        self.stop_preview();
        self.deck.open_input()?;
        self.deck.set_loop(None)?;
        self.deck.choose_clip(Some(0));
        self.deck.set_gate(Some((from, to)));
        self.deck.seek((from - PREROLL_SECS).max(0.0));
        self.live.clear();
        self.last_voice = None;
        self.clear_live_score();
        self.apply_gains(settings);
        self.deck.start_take()?;
        self.deck.play();
        if let Some(punch) = self.practice.punch.as_mut() {
            punch.stage = Stage::Recording;
            punch.note = None;
        }
        Ok(())
    }

    /// Back to waiting, round the loop, with `note` saying why.
    fn punch_ready(&mut self, note: Option<String>) {
        let duration = self.deck.duration_secs();
        if let Some(punch) = self.practice.punch.as_mut() {
            punch.stage = Stage::Ready;
            punch.note = note;
        }
        self.deck.pause();
        self.deck.set_gate(None);
        self.deck.choose_clip(Some(0));
        if let Some(looped) = &self.practice.looped {
            let span = looped.span(duration);
            let _ = self.deck.set_loop(Some(span));
            self.deck.seek(span.0);
        }
    }

    /// Recording stopped (by itself after the lines, or by the singer).
    pub fn finish_punch(&mut self, settings: &Settings) {
        // Where the singing that reached the take had got to.
        let at = self.deck.position_secs() - self.punch_delay(settings);
        self.deck.pause();
        let interrupted = self.deck.take_interrupted();
        let take = match self.deck.stop_take() {
            Ok(Some(take)) if interrupted => {
                let why = self.interrupted_take(take).to_string();
                return self.punch_ready(Some(why));
            }
            Ok(take) => take,
            Err(_) if self.deck.finalizing() => return,
            Err(e) => return self.punch_ready(Some(tf!("保存录音失败：{e}", e = e))),
        };
        self.deck.set_gate(None);
        let Some(to) = self.practice.punch.as_ref().map(|p| p.to) else { return };
        let Some(mut take) = take else {
            return self.punch_ready(Some(tr("没有录到声音，原来的录音没有改动。请检查麦克风。").into()));
        };
        if at < to + 0.1 {
            return self.punch_ready(Some(tr("在这一句唱完之前停了，原来的录音没有改动。").into()));
        }
        let start = take.song_start_secs - (take.latency_secs + settings.latency_trim_ms as f64 / 1000.0);
        if !take.isolate() || !take.samples.iter().any(|s| s.abs() > 0.0015) {
            return self.punch_ready(Some(tr("未检测到独立人声。请使用耳机，并选择麦克风输入。").into()));
        }
        match self.review_punch(take.samples, take.sample_rate, start, settings) {
            Ok(()) => self.deck.play(),
            Err(e) => self.punch_ready(Some(tf!("无法换入录音：{e}", e = e))),
        }
    }

    /// Stop recording the line and change nothing.
    pub fn cancel_punch_recording(&mut self) {
        self.deck.pause();
        self.deck.discard_take();
        self.punch_ready(Some(tr("已取消，原来的录音没有改动。").into()));
    }

    /// Put `new` (mono at `rate`, its first sample sung at song second
    /// `start`) into the take in place of the lines, ready to listen to
    /// both round the loop (from its lead-in, paused).
    pub(crate) fn review_punch(&mut self, new: Vec<f32>, new_rate: u32, start: f64, settings: &Settings) -> Result<()> {
        let (Some(punch), Some(take), Some(raw)) = (self.practice.punch.as_ref(), self.take.as_ref(), self.raw_take.as_ref()) else {
            return Err(Error::Invalid("nothing to sing again".into()));
        };
        let rate = raw.rate;
        let new = resample(&new, new_rate, rate)?;
        let t0 = take.song_start_secs;
        let sample = |secs: f64| ((secs - t0) * rate as f64).round().max(0.0) as usize;
        let samples = |secs: f64| (secs * rate as f64).round() as usize;
        let offset = ((start - t0) * rate as f64).round() as i64;
        let (first, last) = punch.lines;
        // The cuts go into the breaths around the lines, never into the
        // line before or after.
        let before = first.checked_sub(1).and_then(|i| self.spans.get(i)).map_or(0.0, |s| s.1);
        let after = self.spans.get(last + 1).map_or(f64::MAX, |s| s.0);
        let fade = samples(FADE_SECS);
        let old = &raw.samples;
        let not_covered = || Error::Invalid(tr("新录的声音没有盖住这一句").into());
        let (cut_from, cut_to) = place_cuts(old, &new, offset, rate, (sample(punch.from), sample(punch.to)), (sample(before), sample(after)), fade).ok_or_else(not_covered)?;
        let spliced = splice(old, &new, offset, cut_from, cut_to, fade).ok_or_else(not_covered)?;

        // The pitch of the new part, found the way the take's was (with
        // leaked backing taken out when the take had it), into the take's.
        let (r0, r1) = (cut_from.saturating_sub(samples(0.5)), (cut_to + samples(0.5)).min(spliced.len()));
        let region_start = t0 + r0 as f64 / rate as f64;
        let cleaned = if self.bleed.is_some() { self.without_bleed(&spliced[r0..r1], rate, region_start, settings).map(|(p, _)| p) } else { None };
        let region = match cleaned {
            Some(pitch) => pitch,
            None => {
                let mut pitch = track_pitch(&spliced[r0..r1], rate, HOP_SECS)?;
                pitch.offset_secs += region_start;
                pitch
            }
        };
        let cut = (t0 + cut_from as f64 / rate as f64, t0 + cut_to as f64 / rate as f64);
        let mut pitch = take.pitch.clone();
        for i in 0..pitch.midi.len() {
            let t = pitch.time(i);
            if t >= cut.0 && t < cut.1 {
                let j = ((t - region.offset_secs) / region.hop_secs).round();
                let (m, c) = if j >= 0.0 && (j as usize) < region.midi.len() { (region.midi[j as usize], region.confidence[j as usize]) } else { (0.0, 0.0) };
                pitch.midi[i] = m;
                if let Some(slot) = pitch.confidence.get_mut(i) {
                    *slot = c;
                }
            }
        }
        let score = score_take(&self.melody, &pitch, self.lyric_lines(), self.take_options());
        let of_lines = |s: &Score| mean(s.lines.get(first..=last).unwrap_or_default().iter().filter_map(|l| l.score));
        let new_clip = DeckClip { samples: Arc::new(window_of(&spliced, rate, t0, punch.window, self.rate)?), ..punch.old.clone() };
        let old_clip = punch.old.clone();
        let review = Review {
            cut,
            points: points(&pitch),
            line_before: self.score.as_ref().and_then(of_lines),
            line_after: of_lines(&score),
            total_before: self.score.as_ref().and_then(|s| s.total),
            total_after: score.total,
            samples: spliced,
            hearing_new: true,
        };
        if let Some(punch) = self.practice.punch.as_mut() {
            punch.stage = Stage::Review(Box::new(review));
            punch.note = None;
        }
        // Both versions round a loop, the new one first; the original
        // singer is left out so that only the take is compared. What was
        // just sung stays, also when the output has gone just now: the deck
        // is opened again at the next tick.
        if let Err(e) = self.reopen(vec![old_clip, new_clip], settings) {
            self.practice.reopen_due = true;
            self.practice.note = Some(e.to_string());
        }
        self.deck.choose_clip(Some(1));
        self.deck.set_gain(GUIDE, 0.0);
        if let Some(looped) = &self.practice.looped {
            let span = looped.span(self.deck.duration_secs());
            let _ = self.deck.set_loop(Some(span));
            self.deck.seek(span.0);
        }
        Ok(())
    }

    /// Hear the new version of the lines (true) or the take as it was.
    pub fn hear_punch(&mut self, new: bool) {
        if let Some(Stage::Review(review)) = self.practice.punch.as_mut().map(|p| &mut p.stage) {
            review.hearing_new = new;
            self.deck.choose_clip(Some(if new { 1 } else { 0 }));
        }
    }

    /// Keep the new version: it becomes the take, scored again.
    pub fn keep_punch(&mut self, settings: &Settings) -> Result<String> {
        let Some(punch) = self.practice.punch.take() else { return Ok(String::new()) };
        let Stage::Review(review) = punch.stage else {
            self.practice.punch = Some(punch);
            return Ok(String::new());
        };
        let (Some(take), Some(raw)) = (&self.take, &self.raw_take) else { return Ok(String::new()) };
        // Never into another take than the one it was made from (dropping
        // the line when the take changes sees to that; this is the guard).
        if punch.made_from != take_identity(take, raw) {
            self.practice.reopen_due = true;
            return Err(Error::Invalid(tr("现有录音变了，刚重录的这一句没有保留。").into()));
        }
        let start = take.song_start_secs;
        // Stored exactly where the take was: `place_take` takes the same
        // delay off again.
        let mut review = review;
        let raw = RawTake {
            samples: std::mem::take(&mut review.samples).into(),
            rate: raw.rate,
            song_start_secs: start + raw.device_latency_secs + settings.latency_trim_ms as f64 / 1000.0,
            device_latency_secs: raw.device_latency_secs,
            dropped: raw.dropped,
        };
        // Notes changed by hand outside the new part stay changed.
        let (a, b) = (review.cut.0 - start - EDIT_REACH_SECS, review.cut.1 - start + EDIT_REACH_SECS);
        // Those not read yet too: they are read now, or the line waits.
        let stored = match self.edits_at_hand() {
            Ok(()) => {
                let kept = self.edits.iter().filter(|e| e.start_secs < a || e.start_secs > b).copied().collect();
                self.replace_take(raw, self.take_key, kept, settings)
            }
            Err(e) => Err((e, raw)),
        };
        if let Err((e, raw)) = stored {
            // Still there to be kept, once there is room on the disk.
            review.samples = Arc::unwrap_or_clone(raw.samples);
            self.practice.punch = Some(Punch { stage: Stage::Review(review), ..punch });
            return Err(e);
        }
        // It is stored. A deck that does not open now is opened at the next
        // tick.
        self.practice.reopen_due = self.reopen(Vec::new(), settings).is_err();
        self.punch_done();
        let (first, last) = punch.lines;
        let line = self.score.as_ref().and_then(|s| mean(s.lines.get(first..=last).unwrap_or_default().iter().filter_map(|l| l.score)));
        let whole = |v: Option<f32>| v.map_or("—".to_string(), |v| format!("{v:.0}"));
        Ok(tf!("新录的已经换进录音：这一句 {before} → {after}，总分 {t0} → {t1}。", before = whole(review.line_before), after = whole(line), t0 = whole(review.total_before), t1 = whole(self.score.as_ref().and_then(|s| s.total))))
    }

    /// Throw the new version away (or stop waiting): back to the loop, the
    /// take as it was.
    pub fn undo_punch(&mut self, settings: &Settings) -> Result<()> {
        if self.punch_recording() {
            self.deck.discard_take();
        }
        if self.practice.punch.take().is_none() {
            return Ok(());
        }
        self.deck.pause();
        self.reopen(Vec::new(), settings)?;
        self.punch_done();
        Ok(())
    }

    /// Back to going round the lines, paused at the lead-in.
    fn punch_done(&mut self) {
        self.deck.pause();
        self.live.clear();
        self.last_voice = None;
        self.clear_live_score();
        if let Some(looped) = &self.practice.looped {
            self.deck.seek(looped.span(self.deck.duration_secs()).0);
        }
    }

    /// The take's pitch points as heard now: the new version while it is
    /// being compared.
    pub fn heard_take_points(&self) -> &[(f64, f32)] {
        match self.practice.punch.as_ref().map(|p| &p.stage) {
            Some(Stage::Review(review)) if review.hearing_new => &review.points,
            _ => &self.take_points,
        }
    }
}

/// Self-check pictures of the practice states, made without a microphone.
impl Song {
    /// A practice run round the loop in progress, with `passes` before it
    /// and the take's pitch standing in for what is being sung.
    pub(crate) fn show_practice_run(&mut self, passes: Vec<Option<f32>>) {
        let Some(looped) = self.practice.looped.as_mut() else { return };
        looped.passes = passes;
        let start = looped.span(self.deck.duration_secs()).0;
        let now = self.deck.position_secs();
        self.practice.run = Some(Run { jumps: 0, heard: None, passes_before: looped.passes.len() });
        self.live = self.take_points.iter().copied().filter(|(t, _)| *t >= start && *t <= now).collect();
        self.deck.pretend_take(start);
    }

    /// A line being sung again, the playhead at `at`.
    pub(crate) fn show_punch_recording(&mut self, at: f64) {
        let Some(punch) = self.practice.punch.as_mut() else { return };
        punch.stage = Stage::Recording;
        let (from, to) = (punch.from, punch.to);
        let _ = self.deck.set_loop(None);
        self.deck.set_gate(Some((from, to)));
        self.deck.seek(at);
        self.live = self.take_points.iter().copied().filter(|(t, _)| *t >= from - PREROLL_SECS && *t <= at).collect();
        self.deck.pretend_take((from - PREROLL_SECS).max(0.0));
    }

    /// The lines "sung again" by the original singer (the guide track),
    /// put into the take for review.
    pub(crate) fn show_punch_review(&mut self, settings: &Settings) -> Result<()> {
        let Some(window) = self.practice.punch.as_ref().map(|p| p.window) else { return Ok(()) };
        let first = (window.0 * self.rate as f64).round() as usize;
        let count = ((window.1 - window.0) * self.rate as f64).round() as usize;
        let guide: Vec<f32> = self.stems[GUIDE].chunks_exact(2).skip(first).take(count).map(|f| 0.5 * (f[0] + f[1])).collect();
        let rate = self.rate;
        self.review_punch(guide, rate, window.0, settings)
    }

    /// What the self-check should report about the practice state.
    pub(crate) fn practice_report(&self) -> String {
        let looped = self.practice.looped.as_ref().map(|l| format!("loop lines {:?} {:.2}..{:.2} s, deck {:?}, passes {:?}", l.lines, l.from, l.to, self.deck.loop_span().map(|(a, b)| ((a * 100.0).round() / 100.0, (b * 100.0).round() / 100.0)), l.passes.iter().map(|p| p.map(|v| v.round())).collect::<Vec<_>>()));
        let punch = self.practice.punch.as_ref().map(|p| match &p.stage {
            Stage::Ready => format!("punch ready, lines {:?}, note {:?}", p.lines, p.note),
            Stage::Recording => format!("punch recording, lines {:?}", p.lines),
            Stage::Review(r) => format!(
                "punch review: cut {:.3}..{:.3} s (lines {:.2}..{:.2}), line {:?} -> {:?}, total {:?} -> {:?}, hearing new {}",
                r.cut.0, r.cut.1, p.from, p.to, r.line_before.map(f32::round), r.line_after.map(f32::round), r.total_before.map(f32::round), r.total_after.map(f32::round), r.hearing_new
            ),
        });
        format!("practice: tempo {}% (wanted {}%), deck tempo {}, {:?}; {:?}; recording {} practising {}", self.practice.tempo, self.practice.tempo_wanted, self.deck.tempo(), looped, punch, self.is_recording(), self.practising())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn a_window_of_a_take_lines_up_with_the_song() {
        // A take whose first sample is at song second 1.0, at 8 kHz.
        let take: Vec<f32> = (0..16_000).map(|i| i as f32).collect();
        let part = window_of(&take, 8_000, 1.0, (1.5, 2.0), 8_000).unwrap();
        assert_eq!(part.len(), 4_000);
        assert_eq!(part[0], 4_000.0);
        // Before the take began and after it ended: silence.
        let part = window_of(&take, 8_000, 1.0, (0.5, 1.25), 8_000).unwrap();
        assert_eq!(part[..4_000], [0.0; 4_000]);
        assert_eq!(part[4_000], 0.0);
        assert_eq!(part[4_001], 1.0);
        let part = window_of(&take, 8_000, 1.0, (2.75, 3.5), 8_000).unwrap();
        assert_eq!(part[1_999], 15_999.0);
        assert!(part[2_000..].iter().all(|s| *s == 0.0));
    }

    #[test]
    fn the_cut_goes_into_the_breath_that_both_takes_share() {
        let rate = 8_000;
        let loud = |i: usize| 0.5 * (i as f32 * 0.3).sin();
        // Old take: a breath at 0.9..1.05 s. New take (starting at 0.5 s):
        // a breath at 0.95..1.1 s. Both are quiet at 0.95..1.05 s.
        let old: Vec<f32> = (0..rate * 3).map(|i| if (7_200..8_400).contains(&i) { 0.0 } else { loud(i) }).collect();
        let new: Vec<f32> = (0..rate * 2).map(|j| j + 4_000).map(|i| if (7_600..8_800).contains(&i) { 0.0 } else { loud(i) }).collect();
        let at = cut_near(&old, &new, 4_000, 8_800, 3_200, 400, 80);
        assert!((7_600..8_400).contains(&at), "cut at {at}");
    }

    #[test]
    fn the_louder_half_decides_the_level() {
        let mut audio = vec![0.0f32; 8_000];
        audio[..4_000].iter_mut().enumerate().for_each(|(i, s)| *s = if i % 2 == 0 { 0.5 } else { -0.5 });
        assert!((active_level(&audio, 8_000) - 0.5).abs() < 1e-6, "rests do not pull it down");
        assert_eq!(active_level(&[], 8_000), 0.0);
    }

    #[test]
    fn points_become_a_track_on_the_song_timeline() {
        let track = pitch_of(&[(1.0, 60.0), (1.5, 62.0), (9.0, 64.0)], 0.5, 2.0);
        assert_eq!(track.at(1.0), Some(60.0));
        assert_eq!(track.midi[100], 62.0);
        assert_eq!(track.midi.iter().filter(|m| **m > 0.0).count(), 2, "outside the stretch is left out");
        assert_eq!(mean([1.0, 2.0, 6.0].into_iter()), Some(3.0));
        assert_eq!(mean(std::iter::empty()), None);
    }

    #[test]
    fn a_new_line_goes_in_only_when_it_covers_the_line() {
        let rate = 8_000u32;
        let secs = |s: f64| (s * rate as f64) as usize;
        let tone = |n: usize| (0..n).map(|i| 0.3 * (i as f32 * 0.2).sin()).collect::<Vec<f32>>();
        let old = tone(secs(6.0));
        let (line, room, fade) = ((secs(2.0), secs(3.0)), (secs(1.0), secs(4.0)), secs(0.03));
        // Sung from 0.5 s to 4.5 s: both cuts near the line's ends, outside
        // the neighbouring lines.
        let new = tone(secs(4.0));
        let (a, b) = place_cuts(&old, &new, secs(0.5) as i64, rate, line, room, fade).expect("covers the line");
        assert!(a <= line.0 + secs(CUT_INTO_LINE_SECS) && a >= room.0, "cut in at {a}");
        assert!(b + secs(CUT_INTO_LINE_SECS) >= line.1 && b <= room.1, "cut out at {b}");
        // Stopped (or arriving, after the delay) before the line was over:
        // the old take would stay in its last syllable, so nothing goes in.
        let short = tone(secs(2.3));
        assert_eq!(place_cuts(&old, &short, secs(0.5) as i64, rate, line, room, fade), None);
        // Begun after the line had started: the same.
        assert_eq!(place_cuts(&old, &new, secs(2.2) as i64, rate, line, room, fade), None);
    }

    #[test]
    fn a_loop_follows_its_lines_when_the_lyrics_change() {
        let spans = |times: &[(f64, f64)]| times.iter().map(|(a, b)| (*a, *b, String::new())).collect::<Vec<_>>();
        let lines = spans(&[(1.0, 3.0), (3.5, 6.0), (6.5, 9.0), (9.5, 12.0)]);
        assert_eq!(lines_over(&lines, 3.5, 9.0), Some((1, 2)));
        // The lyrics moved 0.1 s later: the same lines.
        let moved = spans(&[(1.1, 3.1), (3.6, 6.1), (6.6, 9.1), (9.6, 12.1)]);
        assert_eq!(lines_over(&moved, 3.5, 9.0), Some((1, 2)));
        // Lines 2 and 3 merged into one.
        let merged = spans(&[(1.0, 3.0), (3.5, 9.0), (9.5, 12.0)]);
        assert_eq!(lines_over(&merged, 3.5, 6.0), Some((1, 1)));
        assert_eq!(lines_over(&merged, 6.5, 12.0), Some((2, 2)));
        // Fewer lines than the loop's old numbers: never past the end.
        let few = spans(&[(1.0, 3.0)]);
        assert_eq!(lines_over(&few, 9.5, 12.0), Some((0, 0)));
        assert_eq!(lines_over(&[], 9.5, 12.0), None);
    }

    const RATE: u32 = 16_000;

    pub(in crate::song) fn lyrics(lines: &[(f64, f64)]) -> ams_project::Lyrics {
        let lines = lines.iter().enumerate().map(|(k, (a, b))| LyricLine { start: *a, end: Some(*b), text: format!("line {k}") }).collect();
        ams_project::Lyrics { lines, provenance: ams_core::Provenance::User, source: String::new() }
    }

    /// A 20 s song at 16 kHz, sung on C4 in five lines (1–3, 4–6, 7–9,
    /// 10–12 and 13–15 s), on a deck that plays into nothing (no sound, no
    /// device needed, no microphone), with a take over the whole song.
    pub(in crate::song) fn song_with_a_take(dir: &std::path::Path) -> (Song, Settings) {
        ams_engine::silent_output_only();
        let frames = 20 * RATE as usize;
        let asset = |name: &str| ams_project::Asset {
            id: name.into(),
            original_name: name.into(),
            path: name.into(),
            kind: ams_project::AssetKind::Derived,
            media: ams_core::MediaInfo { codec: "pcm".into(), sample_rate: RATE, channels: 2, bits_per_sample: None, declared_frames: None, lossless: true },
            decoder: "symphonia".into(),
            timing_exact: true,
            added_ms: 0,
            rights_acknowledged: false,
            derived: None,
        };
        let parts = session::SongParts { source: asset("source"), vocals: asset("vocals"), accompaniment: asset("backing") };
        let voiced = |t: f64| t % 3.0 >= 1.0 && t < 15.0;
        let midi: Vec<f32> = (0..(20.0 / HOP_SECS) as usize).map(|i| if voiced(i as f64 * HOP_SECS) { 60.0 } else { 0.0 }).collect();
        let melody = PitchTrack { hop_secs: HOP_SECS, offset_secs: 0.0, confidence: midi.iter().map(|m| (*m > 0.0) as u8 as f32).collect(), midi };
        let c4 = |i: usize| 0.2 * (std::f32::consts::TAU * 261.63 * i as f32 / RATE as f32).sin();
        let loaded = crate::jobs::Loaded {
            dir: ProjectDir::create(dir, "practice", RATE).unwrap(),
            parts,
            melody: ams_core::Analysis { analyzer: "test".into(), analyzer_version: 1, provenance: ams_core::Provenance::Measured, confidence: None, data: melody },
            rate: RATE,
            backing: vec![0.0; frames * 2],
            vocals: (0..frames).flat_map(|i| [c4(i), c4(i)]).collect(),
            key: None,
        };
        let settings = Settings::default();
        let mut song = Song::from_loaded(loaded, &settings, &eframe::egui::Context::default()).unwrap();
        song.set_lyrics(Some(lyrics(&[(1.0, 3.0), (4.0, 6.0), (7.0, 9.0), (10.0, 12.0), (13.0, 15.0)]))).unwrap();
        let take: Vec<f32> = (0..frames).map(|i| if voiced(i as f64 / RATE as f64) { c4(i) } else { 0.0 }).collect();
        song.apply_take(RawTake { samples: take.into(), rate: RATE, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 }, &settings).unwrap();
        (song, settings)
    }

    /// What the microphone hears of `song_with_a_take` from song second
    /// `from` to `to`: the original out of the loudspeakers and, `voice`
    /// loud, somebody singing the same notes.
    fn heard_in_the_room(from: f64, to: f64, voice: f32) -> ams_engine::Heard {
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed as i32 as f32 / i32::MAX as f32
        };
        let count = ((to - from) * RATE as f64) as usize;
        let on = |i: usize| { let t = from + i as f64 / RATE as f64; (t % 3.0 >= 1.0 && t < 15.0) as u8 as f32 };
        let played: Vec<f32> = (0..count).map(|i| on(i) * 0.3 * (std::f32::consts::TAU * 261.63 * i as f32 / RATE as f32).sin() + 0.1 * noise()).collect();
        let at = |i: usize, back: usize| i.checked_sub(back).map_or(0.0, |j| played[j]);
        let mut phase = 0.0f32;
        let mic = (0..count).map(|i| {
            let wave = 0.3 * (std::f32::consts::TAU * 5.5 * i as f32 / RATE as f32).sin();
            phase += std::f32::consts::TAU * 261.63 * (wave / 12.0).exp2() / RATE as f32;
            let sung = voice * on(i) * (phase.sin() + 0.5 * (2.0 * phase).sin() + 0.3 * (3.0 * phase).sin());
            0.5 * at(i, 192) + 0.15 * at(i, 310) + sung
        }).collect();
        ams_engine::Heard { rate: RATE, from_secs: 0.0, mic, played }
    }

    #[test]
    fn practice_gives_no_points_for_the_original_out_of_the_loudspeakers() {
        use crate::song::live_score::tests::said;
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        // The readout follows the original when nobody sings, and follows
        // nothing where it drowns the singer.
        let original = song.take_points.clone();
        song.deck.pretend_take(0.0);
        song.deck.discard_take();
        song.loop_lines(1, 2);
        // The deck goes to the loop first: a jump later on is another pass.
        let started = std::time::Instant::now();
        while song.deck.locate(0.0, 0.0).unwrap().0 == 0 {
            assert!(started.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut pass = |voice: f32, readout: &[(f64, f32)], finish: bool| {
            song.deck.pretend_take(2.0);
            let (jumps, _) = song.deck.locate(0.0, 0.0).unwrap();
            song.practice.run = Some(Run { jumps, heard: None, passes_before: 0 });
            song.practice.pretended = Some(heard_in_the_room(2.0, 9.4, voice));
            // The first line is over, the second not yet judged.
            said(&mut song, &settings, readout, 2.0, 9.4);
            let live = song.live_score.score.as_ref().unwrap().lines.iter().filter_map(|l| l.score).fold(0.0, f32::max);
            assert_eq!(song.live_score.score.as_ref().unwrap().lines.len(), 1);
            song.practice.run.as_mut().unwrap().heard = Some((2.0, 9.4));
            if finish { song.finish_practice() } else { song.end_pass() }
            song.settle_pass(true);
            let passes = &song.practice.looped.as_ref().unwrap().passes;
            (live, passes.last().copied().flatten().unwrap_or(0.0), passes.len())
        };
        for (finish, count) in [(false, 1), (true, 3)] {
            let (live, whole, passes) = pass(0.0, &original, finish);
            assert!(live < 5.0 && whole < 5.0 && passes == count, "nobody sang: {live} {whole}, {passes} passes");
            let (live, whole, passes) = pass(0.1, &[], finish);
            assert!(live > 90.0 && whole > 90.0 && passes == count + 1, "sung: {live} {whole}, {passes} passes");
        }
    }

    #[test]
    fn a_looped_line_is_said_once_a_pass_and_what_leads_in_never() {
        use crate::song::live_score::tests::said;
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        song.set_lyrics(Some(lyrics(&[(1.0, 3.0), (4.0, 5.0), (5.2, 6.0), (7.0, 9.0)]))).unwrap();
        let points = song.take_points.clone();
        // The last line but one, round from 3.2 s: the line before it is
        // sung in the lead-in.
        song.loop_lines(2, 2);
        song.practice.run = Some(Run { jumps: 0, heard: None, passes_before: 0 });
        song.deck.pretend_take(3.2);
        for pass in 1..=2 {
            let lines = said(&mut song, &settings, &points, 3.2, 6.6);
            assert!(lines.len() == 1 && lines[0].0 == 2, "{lines:?}");
            // Said while singing: the jump leaves it as it is.
            let shown = Some(12.5 * pass as f32);
            song.live_line.as_mut().unwrap().1.score = shown;
            song.practice.run.as_mut().unwrap().heard = Some((3.2, 6.6));
            song.end_pass();
            assert_eq!(song.live_line.as_ref().map(|(i, l)| (*i, l.score)), Some((2, shown)), "said again at the jump");
            assert_eq!(song.practice.looped.as_ref().unwrap().passes.len(), pass);
        }
        // Too low this time, and round again before it could be judged.
        let low: Vec<(f64, f32)> = points.iter().map(|(t, m)| (*t, m - 1.0)).collect();
        assert!(said(&mut song, &settings, &low, 3.2, 6.3).is_empty());
        song.practice.run.as_mut().unwrap().heard = Some((3.2, 6.3));
        song.end_pass();
        let (line, score) = song.live_line.as_ref().map(|(i, l)| (*i, l.score.unwrap())).unwrap();
        assert!(line == 2 && (60.0..80.0).contains(&score), "{line}: {score}");
        assert_eq!(song.practice.looped.as_ref().unwrap().passes.len(), 3);
    }

    /// Line 2 (4–6 s) sung again a little louder, from 2 s to 8 s.
    pub(in crate::song) fn sing_line_two_again(song: &mut Song, settings: &Settings) {
        song.loop_lines(1, 1);
        song.begin_punch(settings).unwrap();
        let raw = song.raw_take.as_ref().unwrap();
        let new: Vec<f32> = raw.samples[2 * RATE as usize..8 * RATE as usize].iter().map(|s| s * 1.5).collect();
        song.review_punch(new, RATE, 2.0, settings).unwrap();
        assert!(song.punch_waiting());
    }

    #[test]
    fn output_swap_keeps_undo_and_both_punch_versions() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        sing_line_two_again(&mut song, &settings);
        song.hear_punch(false);
        song.work.undo.push(song.work.arrangement.clone());
        song.work.arrangement.delay_ms = 386.0;
        song.work.redo.push(song.work.arrangement.clone());
        let id = song.take.as_ref().unwrap().asset.id.clone();
        let (clips, selection) = song.output_clips(44100).unwrap();
        assert_eq!((clips.len(), selection), (2, Some(0)));
        assert_eq!(clips[0].samples.len(), clips[1].samples.len());
        assert_ne!(clips[0].samples, clips[1].samples);
        song.install_output(song.stems.clone(), RATE, &settings).unwrap();
        assert!(song.punch_waiting() && song.deck.loop_span().is_some());
        assert_eq!(song.output_clips(RATE).unwrap().1, Some(0));
        assert_eq!(song.take.as_ref().unwrap().asset.id, id);
        assert_eq!((song.work.undo.len(), song.work.redo.len()), (1, 1));
        assert_eq!(song.work.arrangement.delay_ms, 386.0);
        song.hear_punch(true);
        assert_eq!(song.output_clips(RATE).unwrap().1, Some(1));
        song.keep_punch(&settings).unwrap();
        assert!(!song.punch_waiting());
    }

    #[test]
    fn monitor_print_roundtrip_and_manual_edit() {
        let dir=tempfile::tempdir().unwrap();
        let (mut song,mut settings)=song_with_a_take(dir.path());
        let path=song.dir.asset_path(&song.take.as_ref().unwrap().asset);
        let before=std::fs::read(&path).unwrap();
        let wet:Vec<_>=(0..RATE*2).map(|i|0.17*(i as f32*0.042).sin()).collect();
        song.store_print(wet,RATE,0.).unwrap();
        settings.latency_trim_ms=80.;
        song.realign(&settings).unwrap();
        let (opened,_)=ams_project::ProjectDir::open(dir.path()).unwrap();
        let work=crate::song::arrangement::Work::load(&opened.project);
        work.arrangement.check(&opened.project).unwrap();
        let layer=&work.arrangement.layers[0];
        assert!(layer.strip.muted && (layer.offset-0.08).abs()<1e-5 && (layer.length-1.92).abs()<1e-5);
        assert!(opened.asset_path(opened.project.asset(&layer.asset).unwrap()).is_file());
        song.work.arrangement.layers[0].start=3.0;
        settings.latency_trim_ms=0.;
        song.realign(&settings).unwrap();
        assert_eq!(song.work.arrangement.layers[0].start,3.0);
        assert!(before==std::fs::read(path).unwrap());
    }

    #[test]
    fn delay_edits_keep_the_same_recording_and_only_move_the_clip() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song,mut settings) = song_with_a_take(dir.path());
        let take = song.take.as_ref().unwrap();
        let path = song.dir.asset_path(&take.asset);
        let id = take.track_id.clone();
        let before = std::fs::read(&path).unwrap();
        for trim in [90.,90.,-60.,0.] {
            settings.latency_trim_ms = trim;
            song.realign(&settings).unwrap();
            let take = song.take.as_ref().unwrap();
            let clip = &song.dir.project.tracks.iter().find(|t| t.id == id).unwrap().clips[0];
            assert!((take.song_start_secs + trim as f64 / 1000.).abs() < 1e-5);
            assert_eq!(clip.start, ((-trim).max(0.) * RATE as f32 / 1000.).round() as u64);
            assert_eq!(clip.source_offset, (trim.max(0.) * RATE as f32 / 1000.).round() as u64);
            assert_eq!(std::fs::read(&path).unwrap(),before);
        }
    }

    #[test]
    fn a_line_sung_again_replaces_only_its_part_of_the_take() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        let before = song.raw_take.as_ref().unwrap().samples.clone();
        sing_line_two_again(&mut song, &settings);
        let note = song.keep_punch(&settings).unwrap();
        assert!(!note.is_empty(), "the singer is told the scores");
        assert!(song.practice.punch.is_none());
        let after = &song.raw_take.as_ref().unwrap().samples;
        assert_eq!(after.len(), before.len());
        let changed: Vec<usize> = (0..after.len()).filter(|i| (after[*i] - before[*i]).abs() > 1e-6).collect();
        let (first, last) = (changed[0] as f64 / RATE as f64, *changed.last().unwrap() as f64 / RATE as f64);
        assert!(first >= 3.0 && first <= 4.05 && last >= 5.95 && last <= 7.0, "changed {first:.3}..{last:.3} s");
    }

    #[test]
    fn practice_ranges_skip_interludes_and_respond_to_lyrics_changes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, _) = song_with_a_take(dir.path());
        song.set_lyrics(Some(lyrics(&[(1., 3.), (7., 9.)]))).unwrap();
        assert_eq!(song.score_points(&song.take_points, None, 4., 6.), None);
        assert!(song.score_points(&song.take_points, None, 7., 9.).unwrap() > 95.);
        song.set_lyrics(None).unwrap();
        assert!(song.score_points(&song.take_points, None, 4., 6.).unwrap() > 95.);
    }

    #[test]
    fn changing_the_lyrics_under_a_loop_never_points_past_the_lines() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        // Waiting to sing the last line again when the lyrics lose lines.
        song.loop_lines(4, 4);
        song.begin_punch(&settings).unwrap();
        song.set_lyrics(Some(lyrics(&[(1.0, 3.0), (4.0, 6.0)]))).unwrap();
        assert!(song.practice.punch.is_none(), "it was cut by the old lines");
        assert!(song.practice.note.is_none(), "nothing sung was lost");
        let looped = song.practice.looped.clone().unwrap();
        assert_eq!(looped.lines, Some((1, 1)), "the nearest line that is left");
        assert_eq!((looped.from, looped.to), (4.0, 6.0));
        assert_eq!(song.deck.loop_span(), Some(looped.span(song.deck.duration_secs())));
        assert!(song.punch_blocked().is_none());
        song.practice_upkeep(&settings).unwrap();
        assert!(!song.practice.reopen_due, "the plain deck is back");

        // A new version waiting to be kept is dropped, and the singer told.
        sing_line_two_again(&mut song, &settings);
        song.shift_lyrics(0.1).unwrap();
        assert!(song.practice.punch.is_none() && song.practice.note.is_some());
        assert_eq!(song.practice.looped.as_ref().unwrap().lines, Some((1, 1)), "moved with its line");
        // No lyrics: the lines come from the melody, and the loop with them.
        song.set_lyrics(None).unwrap();
        let (a, b) = song.practice.looped.as_ref().unwrap().lines.unwrap();
        assert!(a <= b && b < song.spans.len());
        let _ = song.punch_blocked();
    }

    #[test]
    fn a_new_version_of_a_line_is_never_put_into_another_take() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        sing_line_two_again(&mut song, &settings);
        // Another take comes in, at another rate, before it is kept.
        let other = vec![0.05f32; 20 * 22_050];
        song.apply_take(RawTake { samples: other.clone().into(), rate: 22_050, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 }, &settings).unwrap();
        assert!(song.practice.punch.is_none());
        assert!(song.practice.note.take().is_some(), "the singer is told");
        assert_eq!(song.keep_punch(&settings).unwrap(), "");
        let raw = song.raw_take.as_ref().unwrap();
        assert!(raw.rate == 22_050 && *raw.samples == other, "the new take is left as it came");
        song.practice_upkeep(&settings).unwrap();

        // Thrown away while waiting to sing: nothing is left behind.
        song.loop_lines(1, 1);
        song.begin_punch(&settings).unwrap();
        song.discard_take().unwrap();
        assert!(song.practice.punch.is_none() && song.practice.reopen_due);
        assert!(song.practice.note.is_none(), "nothing sung was lost");
        assert!(song.punch_blocked().is_some(), "no take to sing into");
    }

    #[test]
    fn a_line_is_not_sung_again_while_the_song_is_being_recomputed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        song.loop_lines(1, 1);
        // Back to 100 % before the 95 % job has finished: a job is running.
        song.set_tempo(95);
        song.set_tempo(100);
        assert!(song.key_busy());
        assert_eq!(song.punch_blocked().as_deref(), Some(song.busy_text()));
        assert!(song.begin_punch(&settings).is_err());
        assert!(song.practice.punch.is_none());
    }

    fn write_test_stems(song: &Song) {
        for (asset, hz) in [(&song.parts.accompaniment, 196.), (&song.parts.vocals, 261.63)] {
            let buffer = ams_core::AudioBuffer {
                samples: (0..RATE*4).flat_map(|i| [0.2 * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin();2]).collect(),
                sample_rate: RATE, channels: 2,
            };
            ams_media::write_wav(&song.dir.asset_path(asset), &buffer, ams_media::BitDepth::I16, false).unwrap();
        }
    }

    #[test]
    fn a_burst_of_key_and_speed_changes_commits_only_the_last_pair() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        write_test_stems(&song);
        let gate = song.practice.stem_worker.clone();
        let held = gate.lock().unwrap();
        let ctx = eframe::egui::Context::default();
        for key in [1, 2, -3, 5, 2] { song.set_key(key, &ctx); }
        for speed in [80, 85, 95] { song.set_tempo(speed); }
        let frame = ams_dsp::pitch::PitchFrame { f0: 440., confidence: 1., rms: 0.1 };
        song.show_mic_frame(frame, 2.);
        assert!(song.key_busy() && song.mic_fresh.is_some());
        assert_eq!(song.key, 0);
        drop(held);
        let start = std::time::Instant::now();
        while song.key_busy() {
            assert!(start.elapsed().as_secs() < 15);
            std::thread::sleep(std::time::Duration::from_millis(5));
            song.tick(&settings).unwrap();
        }
        assert_eq!((song.key, song.practice.tempo), (2, 95));
        assert!(song.mic_preview.is_empty() && song.mic_fresh.is_none());
        let jobs = song.practice.jobs.clone();
        let before = jobs.load(Relaxed);
        drop(song);
        assert!(jobs.load(Relaxed) > before);
    }

    #[test]
    fn preview_never_scores_and_both_stems_follow_the_selected_key() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        let old = song.score.as_ref().unwrap().total;
        let frame = ams_dsp::pitch::PitchFrame { f0: 440., confidence: 0.96, rms: 0.008 };
        for time in [2., 2.1, 2.1, 0.4] { song.show_mic_frame(frame, time); }
        assert_eq!(song.mic_preview, vec![(0.4,69.)]);
        assert!(song.live.is_empty() && song.live_line.is_none());
        assert_eq!(old, song.score.as_ref().unwrap().total);
        write_test_stems(&song);
        for key in [-6,-1,1,6,0] {
            song.set_key(key, &eframe::egui::Context::default());
            let start = std::time::Instant::now();
            while song.key_busy() {
                assert!(start.elapsed().as_secs() < 15);
                std::thread::sleep(std::time::Duration::from_millis(8));
                song.tick(&settings).unwrap();
            }
            assert_eq!(song.key, key);
            for (audio,hz) in song.stems.iter().zip([196.0f32,261.63]) {
                let mono: Vec<_> = audio.iter().step_by(2).copied().collect();
                assert!((mono.len() as i64 - RATE as i64 * 4).abs() <= 2);
                let pitch = track_pitch(&mono, RATE, HOP_SECS).unwrap();
                let mut notes: Vec<f32> = pitch.midi.into_iter().filter(|v| *v > 0.).collect();
                notes.sort_by(f32::total_cmp);
                let measured = notes[notes.len()/2];
                let error = measured - hz_to_midi(hz) - key as f32;
                println!("key {key:+} {hz}Hz -> {:.2}Hz, {:.1} cents",440. * 2f32.powf((measured-69.)/12.),error*100.);
                assert!(error.abs() < 0.12);
            }
            let voiced: Vec<_> = (0..200).map(|i|(1.+i as f64/100.,60.+key as f32)).collect();
            let grade = song.score_points(&voiced, Some((0,0)), 1., 3.).unwrap();
            assert!(grade > 85., "key {key}, grade {grade}");
        }
    }

    #[test]
    fn a_loop_leads_in_and_stops_at_the_ends_of_the_song() {
        let near = |(a, b): (f64, f64), (c, d): (f64, f64)| assert!((a - c).abs() < 1e-9 && (b - d).abs() < 1e-9, "{a}..{b} is not {c}..{d}");
        let looped = Loop { lines: Some((2, 3)), from: 9.8, to: 18.2, passes: Vec::new() };
        near(looped.span(30.0), (7.8, 18.8));
        let early = Loop { lines: Some((0, 0)), from: 1.0, to: 5.0, passes: Vec::new() };
        near(early.span(30.0), (0.0, 5.6));
        near(Loop { from: 27.0, to: 29.8, ..early }.span(30.0), (25.0, 30.0));
    }
}

#[test]
fn fast_practice_preserves_notes_but_does_not_fill_a_rest() {
    for speed in [0.7, 1.0, 1.15, 1.3] {
        let points: Vec<_> = (0..200).filter(|i| !(70..110).contains(i))
            .map(|i| (i as f64*0.01*speed, 61.5)).collect();
        let pitch = pitch_of(&points, 0., 2.*speed).cleaned(0.05);
        assert!(pitch.voiced_frames() as f64 >= 155.*speed, "speed {speed}");
        assert_eq!(pitch.at(0.9*speed),None);
    }
}
