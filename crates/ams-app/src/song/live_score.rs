//! The score while singing: every line as soon as it is over, and the total
//! up to there (see `ams_sing::live`). Worked out off the UI thread; while
//! one line is being judged the next ones wait, and none is left out.

use super::{practice::{judge_practice, pitch_of}, Song};
use crate::env::Settings;
use ams_dsp::pitch::{PitchTrack, HOP_SECS};
use ams_engine::Heard;
use ams_project::LyricLine;
use ams_sing::live::{hear, LiveTake, WINDOW_SECS};
use ams_sing::Score;
use std::sync::mpsc::{channel, Receiver, TryRecvError};

/// How long after its end a line is judged: a late singer is still singing.
const AFTER_SECS: f64 = 0.45;

#[derive(Default)]
pub struct LiveScore {
    /// The lines that are over, from line `first` on, and their total.
    pub score: Option<Score>,
    take: Option<LiveTake>,
    first: usize,
    /// The first line not judged yet, and up to where the singing was heard.
    next: usize,
    to: f64,
    job: Option<Receiver<(LiveTake, Score)>>,
}

/// Where to take up a recording that begins at song second `start` to judge
/// what was sung from song second `from` up to `now`, with enough before it
/// to tell the playback from the voice: seconds into the recording, and the
/// song second sung there.
fn window(start: f64, from: f64, now: f64) -> (f64, f64) {
    let since = ((now - WINDOW_SECS).min(from - 0.5) - start).max(0.0);
    (since, start + since)
}

/// The last of the practice in progress. No recording is kept of it, but
/// this much is in memory: the pitch readout follows the original where the
/// speakers drown the singer, and would give points for it.
pub(super) struct Practised {
    heard: Heard,
    /// The seconds of practice that belong to the pass in progress, and the
    /// song second and tempo there.
    pass: (f64, f64),
    at: f64,
    tempo: f64,
}

impl Practised {
    /// What was sung: `readout` up to where this begins, and from there on
    /// what is heard without the playback. Takes a moment.
    fn sung(&self, readout: &[(f64, f32)]) -> Vec<(f64, f32)> {
        let Ok(pitch) = hear(&self.heard.mic, &self.heard.played, self.heard.rate, self.heard.from_secs) else { return readout.to_vec() };
        let heard = (0..pitch.len()).filter(|i| pitch.midi[*i] > 0.0).map(|i| (pitch.time(i), pitch.midi[i])).filter(|(t, _)| (self.pass.0..=self.pass.1).contains(t));
        let before = readout.iter().copied().filter(|(t, _)| *t < self.at);
        before.chain(heard.map(|(t, midi)| (self.at + (t - self.pass.0) * self.tempo, midi))).collect()
    }
}

/// Lines that practice went all the way through, to be judged together.
pub(super) struct Practice {
    pub practised: Option<Practised>,
    readout: Vec<(f64, f32)>,
    so_far: LiveScore,
    reference: PitchTrack,
    lines: Vec<LyricLine>,
    from: f64,
    to: f64,
    key: i32,
}

impl Practice {
    /// Takes a moment if there is something to listen to.
    pub fn judge(self) -> Score {
        let sung = match &self.practised {
            Some(practised) => {
                // The lines judged while singing are not listened to again.
                let LiveScore { take, job, to, .. } = self.so_far;
                let take = job.and_then(|job| job.recv().ok()).map(|(take, _)| take).or(take);
                let to = if take.is_some() { to } else { f64::NEG_INFINITY };
                let mut sung = take.map(|t| t.points()).unwrap_or_default();
                sung.extend(practised.sung(&self.readout).into_iter().filter(|(t, _)| *t >= to));
                sung
            }
            None => self.readout,
        };
        judge_practice(&self.reference, &sung, &self.lines, self.from, self.to, self.key)
    }
}

impl Song {
    /// The pass of practice in progress from song second `from` to `to`, as
    /// far as it is in memory. `None` in a take.
    fn practised(&self, from: f64, to: f64) -> Option<Practised> {
        let jumps = self.practice.run.as_ref()?.jumps;
        let tempo = self.deck.tempo();
        let heard = self.practice.heard_lately(&self.deck, WINDOW_SECS.max((to - from) / tempo + 2.0))?;
        let place = |i: usize| self.deck.locate(heard.from_secs + i as f64 * HOP_SECS, self.practice.delay_secs);
        let frames = (heard.mic.len() as f64 / heard.rate as f64 / HOP_SECS) as usize;
        let mut own = (0..frames).filter(|i| place(*i).is_some_and(|(n, _)| n == jumps));
        let first = own.next()?;
        let last = own.last().unwrap_or(first);
        let (_, at) = place(first)?;
        let secs = |i: usize| heard.from_secs + i as f64 * HOP_SECS;
        Some(Practised { pass: (secs(first), secs(last)), at, tempo, heard })
    }

    /// What was sung in the pass in progress, judged by `lines` (or by the
    /// melody of `from..to` when the song has none). `readout` is what the
    /// pitch readout said meanwhile.
    pub(super) fn practice_of(&mut self, readout: Vec<(f64, f32)>, lines: Option<(usize, usize)>, from: f64, to: f64) -> Option<Practice> {
        let lines_judged = self.lines_to_judge(lines, from, to)?;
        let so_far = std::mem::take(&mut self.live_score);
        let judged = so_far.take.is_some() || so_far.job.is_some();
        Some(Practice {
            practised: self.practised(if judged { so_far.to } else { from - 0.5 }, to + 0.5),
            readout,
            so_far,
            reference: self.practice_melody(lines.is_some()).clone(),
            lines: lines_judged,
            from,
            to,
            key: self.key,
        })
    }

    /// A whole take is being sung: no practice, no single line again.
    pub fn singing_take(&self) -> bool {
        self.is_recording() && !self.practising() && self.practice.punch.is_none()
    }

    /// Forget what was judged while singing.
    pub(super) fn clear_live_score(&mut self) {
        self.live_score = LiveScore::default();
        self.live_line = None;
    }

    /// While recording: judge the lines that are over at song second `now`,
    /// the way the finished take will be.
    pub(super) fn score_finished_line(&mut self, now: f64, settings: &Settings) {
        self.take_live_score();
        let Some(began) = self.deck.take_song_start_secs() else { return };
        if self.live_score.job.is_some() {
            return;
        }
        // What is sung reaches the recording `delay` after it was played.
        let start = began - self.deck.latency_secs() - settings.latency_trim_ms as f64 / 1000.0;
        let meant = self.lines_meant();
        let first = meant.start;
        let next = self.live_score.next.max(first).max(self.spans.partition_point(|(_, end, _)| *end <= start));
        let over = self.spans.partition_point(|(_, end, _)| end + AFTER_SECS <= now).min(meant.end);
        if over <= next {
            return;
        }
        let begin = self.spans[next].0 - 0.5;
        let from = if self.live_score.score.is_some() { begin.min(self.live_score.to) } else { begin }.max(start).max(0.0);
        let (since, heard_from) = window(start, from, now);
        let practised = self.practised(from, now);
        let audio = if self.practising() { None } else { self.deck.take_since(since) };
        // Without either the pitch readout has to do.
        let readout = self.live[self.live.partition_point(|(t, _)| *t < from)..].to_vec();
        let (melody, spans, mut options) = (self.melody.clone(), self.spans[first..over].to_vec(), self.take_options());
        options.key_shift = self.key as f32;
        let mut take = self.live_score.take.clone().unwrap_or_else(|| LiveTake::starting(start));
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let part = match (practised, audio) {
                (Some(practised), _) => pitch_of(&practised.sung(&readout), from, now),
                (None, audio) => audio.and_then(|(rate, mic, played)| hear(&mic, &played, rate, heard_from).ok()).unwrap_or_else(|| pitch_of(&readout, from, now)),
            };
            take.keep(&part, from, now);
            let score = take.score(&melody, &spans, options);
            let _ = tx.send((take, score));
            ctx.request_repaint();
        });
        (self.live_score.first, self.live_score.next, self.live_score.to) = (first, over, now);
        self.live_score.job = Some(rx);
    }

    /// Pick up lines that have been judged.
    fn take_live_score(&mut self) {
        match self.live_score.job.as_ref().map(Receiver::try_recv) {
            Some(Ok((take, score))) => self.show_live_score(take, score),
            Some(Err(TryRecvError::Disconnected)) => self.live_score.job = None,
            _ => {}
        }
    }

    fn show_live_score(&mut self, take: LiveTake, score: Score) {
        // The newest line with a melody to judge it by: a spoken line or a
        // cue does not wipe out the one before. A line is said once: when it
        // is judged again with the lines after it, that goes into the total.
        let said = self.live_score.score.as_ref().map_or(0, |s| s.lines.len());
        if let Some(i) = score.lines.iter().rposition(|l| l.score.is_some()).filter(|i| *i >= said) {
            self.live_line = Some((self.live_score.first + i, score.lines[i].clone()));
        }
        self.live_score.take = Some(take);
        self.live_score.score = Some(score);
        self.live_score.job = None;
    }

    /// Self-check picture, made without a microphone: the stored take as if
    /// it were being sung, the playhead at `at`.
    pub(crate) fn show_take_recording(&mut self, at: f64) {
        self.clear_live_score();
        self.live = self.take_points.iter().copied().filter(|(t, _)| *t <= at).collect();
        self.deck.pretend_take(0.0);
        let over = self.spans.partition_point(|(_, end, _)| end + AFTER_SECS <= at);
        let mut take = LiveTake::default();
        take.keep(&pitch_of(&self.live, 0.0, at), 0.0, at);
        let score = take.score(&self.melody, &self.spans[..over], self.take_options());
        self.show_live_score(take, score);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::practice::tests::{lyrics, song_with_a_take};
    use super::super::{PreviousTake, RawTake};
    use super::*;

    pub fn wait(song: &mut Song) {
        let start = std::time::Instant::now();
        while song.live_score.job.is_some() {
            assert!(start.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(5));
            song.take_live_score();
        }
    }

    #[test]
    fn every_line_that_is_over_is_judged_once_and_as_in_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        let whole = song.score.clone().unwrap();
        song.deck.pretend_take(0.0);
        assert!(song.singing_take());
        let sung = song.take_points.clone();
        let sing_to = |song: &mut Song, now: f64| {
            song.live = sung.iter().copied().filter(|(t, _)| *t <= now).collect();
            song.score_finished_line(now, &settings);
            wait(song);
        };
        sing_to(&mut song, 2.9);
        assert!(song.live_line.is_none() && song.live_score.score.is_none(), "the first line is not over");
        sing_to(&mut song, 3.5);
        assert_eq!(song.live_line.as_ref().unwrap().0, 0);
        // The interface was held up while two lines ended: neither is lost.
        sing_to(&mut song, 9.6);
        let so_far = song.live_score.score.as_ref().unwrap();
        assert_eq!((so_far.lines.len(), song.live_line.as_ref().unwrap().0), (3, 2));
        for (live, end) in so_far.lines.iter().zip(&whole.lines) {
            assert!((live.score.unwrap() - end.score.unwrap()).abs() < 2.0, "{live:?} {end:?}");
        }
        assert!((so_far.total.unwrap() - whole.total.unwrap()).abs() < 2.0);
        // Nothing new is over: nothing is judged again.
        song.score_finished_line(9.7, &settings);
        assert!(song.live_score.job.is_none());
    }

    /// Sing `points` from song second `from` to `to`, looking every tenth of
    /// a second, and return the lines as they were said.
    pub fn said(song: &mut Song, settings: &Settings, points: &[(f64, f32)], from: f64, to: f64) -> Vec<(usize, u32)> {
        let key = |song: &Song| song.live_line.as_ref().map(|(i, l)| (*i, l.score.unwrap().to_bits()));
        let (mut said, mut before) = (Vec::new(), key(song));
        for now in (0..=((to - from) * 10.0).round() as usize).map(|n| from + n as f64 * 0.1) {
            song.live = points.iter().copied().filter(|(t, _)| (from..=now).contains(t)).collect();
            song.score_finished_line(now, settings);
            wait(song);
            if key(song) != before {
                before = key(song);
                said.extend(before);
            }
        }
        said
    }

    #[test]
    fn a_part_of_the_song_ends_with_the_score_it_had_while_singing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        // The take is the original itself: not as a leak of the guide.
        let settings = Settings { guide_gain: 0.0, ..settings };
        // From 3.5 s, after the first line, to 13.9 s, in the last one.
        let raw = song.raw_take.as_ref().unwrap();
        let rate = raw.rate as usize;
        let part = RawTake { samples: raw.samples[rate * 7 / 2..rate * 139 / 10].to_vec().into(), rate: raw.rate, song_start_secs: 3.5, device_latency_secs: 0.0, dropped: 0 };
        song.apply_take(part, &settings).unwrap();
        let whole = song.score.clone().unwrap();
        assert_eq!(whole.lines.iter().map(|l| l.score.is_some()).collect::<Vec<_>>(), [false, true, true, true, false]);
        assert!(whole.total.unwrap() > 95.0, "{:?}", whole.total);
        song.deck.pretend_take(3.5);
        let points = song.take_points.clone();
        let lines: Vec<usize> = said(&mut song, &settings, &points, 3.5, 13.9).iter().map(|(i, _)| *i).collect();
        assert_eq!(lines, [1, 2, 3]);
        let so_far = song.live_score.score.as_ref().unwrap();
        assert!((so_far.total.unwrap() - whole.total.unwrap()).abs() < 2.0, "{:?} {:?}", so_far.total, whole.total);
    }

    #[test]
    fn what_practice_heard_is_placed_at_its_tempo_and_in_its_pass() {
        // Ten seconds of practice in memory, from the 100th on. The pass
        // began at the 104th, on song second 30, at 80 %.
        let rate = 16_000u32;
        let note = |i: usize| if (6..8).contains(&(i / rate as usize)) { 0.2 * (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() } else { 0.0 };
        let mic: Vec<f32> = (0..10 * rate as usize).map(note).collect();
        let heard = Heard { rate, from_secs: 100.0, played: vec![0.0; mic.len()], mic };
        let practised = Practised { heard, pass: (104.0, 109.9), at: 30.0, tempo: 0.8 };
        let sung = practised.sung(&[(29.0, 50.0), (31.0, 50.0)]);
        // Before that only the readout knows; after it only what was heard.
        assert_eq!(sung[0], (29.0, 50.0));
        let (first, last) = (sung[1], sung[sung.len() - 1]);
        assert!((first.0 - 31.6).abs() < 0.05 && (last.0 - 33.2).abs() < 0.05, "{first:?} {last:?}");
        assert!(sung[1..].iter().all(|(_, m)| (m - 57.0).abs() < 0.3));
        // Another pass was heard then.
        let other = Practised { pass: (100.0, 105.0), ..practised };
        assert_eq!(other.sung(&[]), []);
    }

    #[test]
    fn a_few_lines_are_kept_as_a_part_of_the_song() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        assert!(!song.score.as_ref().unwrap().of_a_part());
        // Two of the five lines, sung perfectly.
        let raw = song.raw_take.as_ref().unwrap();
        let rate = raw.rate as usize;
        let part = RawTake { samples: raw.samples[rate * 7 / 2..rate * 97 / 10].to_vec().into(), rate: raw.rate, song_start_secs: 3.5, device_latency_secs: 0.0, dropped: 0 };
        let settings = Settings { guide_gain: 0.0, ..settings };
        song.keep_as_previous();
        song.apply_take(part, &settings).unwrap();
        assert!(!song.previous.as_ref().unwrap().part, "the whole take before it");
        let score = song.score.as_ref().unwrap();
        assert!(score.total.unwrap() > 95.0 && score.of_a_part(), "{score:?}");
        song.keep_as_previous();
        let kept: PreviousTake = serde_json::from_str(&serde_json::to_string(&song.previous).unwrap()).unwrap();
        assert!(kept.part && kept.comparable() && kept.line(4.0).is_some());
        let older: PreviousTake = serde_json::from_str(r#"{"version":2,"total":87.0,"lines":[]}"#).unwrap();
        assert!(!older.part);
    }

    #[test]
    fn the_melody_counted_is_that_of_the_song_and_not_of_its_lines() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, _) = song_with_a_take(dir.path());
        // Words for one of the five lines only: the song has 10 s of melody.
        song.set_lyrics(Some(lyrics(&[(4.0, 6.0)]))).unwrap();
        assert!((song.targets.voiced_frames as f64 * song.targets.melody.hop_secs - 2.0).abs() < 0.1);
        assert!((song.targets.song_secs - 10.0).abs() < 0.1, "{}", song.targets.song_secs);
        assert_eq!(crate::sing::melody_warning(&song), None);
    }

    #[test]
    fn a_line_judged_again_with_a_cue_after_it_is_not_said_again() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, _) = song_with_a_take(dir.path());
        song.clear_live_score();
        let whole = song.score.clone().unwrap();
        let part = |lines: usize| Score { lines: whole.lines[..lines].to_vec(), ..whole.clone() };
        song.show_live_score(LiveTake::default(), part(1));
        let shown = song.live_line.as_ref().unwrap().1.score;
        let mut again = part(2);
        again.lines[0].score = Some(41.0);
        again.lines[1].score = None; // [Instrumental]
        song.show_live_score(LiveTake::default(), again);
        assert_eq!(song.live_line.as_ref().map(|(i, l)| (*i, l.score)), Some((0, shown)));
        song.show_live_score(LiveTake::default(), part(3));
        assert_eq!(song.live_line.as_ref().unwrap().0, 2);
    }

    #[test]
    fn in_a_duet_every_line_is_said_once_and_no_note_counts_twice() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        // Lines over each other, two at the same time, and a very short one.
        song.set_lyrics(Some(lyrics(&[(1.0, 6.0), (4.0, 9.0), (7.0, 12.0), (7.0, 9.0), (10.0, 10.3), (10.3, 12.0), (13.0, 15.0)]))).unwrap();
        let whole = song.score.clone().unwrap();
        assert!((whole.compared_secs - 10.0).abs() < 0.1, "{}", whole.compared_secs);
        let judged: Vec<usize> = (0..whole.lines.len()).filter(|i| whole.lines[*i].score.is_some()).collect();
        song.deck.pretend_take(0.0);
        let points = song.take_points.clone();
        let lines: Vec<usize> = said(&mut song, &settings, &points, 0.0, 16.0).iter().map(|(i, _)| *i).collect();
        assert_eq!(lines, judged);
        let so_far = song.live_score.score.as_ref().unwrap();
        assert!((so_far.compared_secs - whole.compared_secs).abs() < 1e-6 && (so_far.total.unwrap() - whole.total.unwrap()).abs() < 2.0);
    }

    #[test]
    fn a_forgiven_delay_is_still_offered_for_alignment() {
        let dir = tempfile::tempdir().unwrap();
        let (mut song, settings) = song_with_a_take(dir.path());
        assert_eq!(song.latency_suggestion(), None);
        let raw = song.raw_take.as_ref().unwrap();
        let late: Vec<f32> = vec![0.0; raw.rate as usize * 3 / 20].into_iter().chain(raw.samples.iter().copied()).collect();
        let raw = RawTake { samples: late.into(), rate: raw.rate, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 };
        song.apply_take(raw, &settings).unwrap();
        let score = song.score.as_ref().unwrap();
        assert!(score.delay_ms.is_some() && score.total.unwrap() > 95.0, "{score:?}");
        assert!((song.latency_suggestion().unwrap() - 150.0).abs() <= 20.0, "{:?}", song.latency_suggestion());
    }

    #[test]
    fn the_recording_is_placed_where_it_was_sung() {
        // The take began at second 10 and arrives 0.2 s late: a note sung
        // at 34 to 36 is 24.2 to 26.2 s into it.
        let (rate, began, delay) = (16_000, 10.0, 0.2);
        let take: Vec<f32> = (0..rate * 27).map(|i| i as f64 / rate as f64).map(|t| {
            let sings = (24.2..26.2).contains(&t);
            if sings { 0.2 * (std::f64::consts::TAU * 220.0 * t).sin() as f32 } else { 0.0 }
        }).collect();
        for (from, now) in [(33.5, 36.5), (11.0, 36.5)] {
            let (since, start) = window(began - delay, from, now);
            assert!(start <= from && now - start >= 19.9, "enough before it");
            let mic = &take[(since * rate as f64).round() as usize..];
            let pitch = hear(mic, &vec![0.0; mic.len()], rate as u32, start).unwrap();
            let sung: Vec<f64> = (0..pitch.midi.len()).filter(|i| pitch.midi[*i] > 0.0).map(|i| pitch.offset_secs + i as f64 * pitch.hop_secs).collect();
            assert!((sung[0] - 34.0).abs() < 0.06 && (sung[sung.len() - 1] - 36.0).abs() < 0.06, "{} to {}", sung[0], sung[sung.len() - 1]);
        }
        assert_eq!(window(9.8, 11.0, 14.0), (0.0, 9.8), "not from before the take");
    }

    #[test]
    fn a_score_of_the_old_system_is_shown_but_not_compared() {
        let old: PreviousTake = serde_json::from_str(r#"{"total":87.0,"lines":[[1.0,80.0]]}"#).unwrap();
        assert_eq!((old.total, old.comparable(), old.line(1.0)), (Some(87.0), false, None));
        let dir = tempfile::tempdir().unwrap();
        let (mut song, _) = song_with_a_take(dir.path());
        song.keep_as_previous();
        let kept: PreviousTake = serde_json::from_str(&serde_json::to_string(&song.previous).unwrap()).unwrap();
        assert!(kept.comparable() && kept.line(1.0).is_some());
    }
}
