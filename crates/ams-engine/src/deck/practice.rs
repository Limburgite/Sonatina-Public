//! Practice on the deck: going round one part of the song (a loop), the
//! tempo the tracks were stretched to, recordings laid over the tracks (the
//! take a line is being sung again into, and the new version of that line
//! to compare it with), and a log of every jump of the playback position.
//!
//! The log is what lets the pitch heard by the microphone be placed on the
//! song's timeline when playback went round a loop: the output callback
//! counts every frame it plays (the clock) and notes the clock and the new
//! position whenever the position jumps (a seek, or the end of the loop).
//! The input callback notes the clock when a take begins. Microphone time
//! is then clock time, and clock time maps to a song position through the
//! jumps logged since.
//!
//! The loop's seam is an equal-power crossfade of 20 ms from the loop's
//! end into the audio just before its start, so going round never clicks,
//! and what plays after the seam is exactly the loop's start.

use super::{Deck, Shared, MAX_TRACKS, NONE};
use ams_core::{Error, Result};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::Arc;

/// Most recordings a deck lays over its tracks.
pub const MAX_CLIPS: usize = 4;
/// Jumps remembered (each loop pass is one).
const LOG: usize = 1024;
/// Length of the crossfade where a loop goes round.
const SEAM_SECS: f64 = 0.02;
/// How quickly a recording fades in or out when it is switched or gated.
const RAMP_SECS: f64 = 0.015;
/// The shortest loop accepted.
pub const MIN_LOOP_SECS: f64 = 0.5;

/// A mono recording laid over the deck's tracks, heard in both ears, for
/// example the take a line is being sung again into.
#[derive(Clone)]
pub struct DeckClip {
    /// Deck frame of its first sample (negative: it begins before the song).
    pub start_frame: i64,
    /// Mono, at the deck's rate.
    pub samples: Arc<Vec<f32>>,
    pub gain: f32,
}

impl DeckClip {
    fn at(&self, pos: i64) -> f32 {
        let j = pos - self.start_frame;
        if j >= 0 && (j as usize) < self.samples.len() {
            self.samples[j as usize] * self.gain
        } else {
            0.0
        }
    }
}

/// Two frame positions packed into one atomic, so the output callback never
/// sees half of a change; `NONE` when unset.
fn pack(span: Option<(u64, u64)>) -> u64 {
    span.map_or(NONE, |(a, b)| (a.min(u32::MAX as u64 - 1) << 32) | b.min(u32::MAX as u64 - 1))
}

fn unpack(bits: u64) -> Option<(u64, u64)> {
    (bits != NONE).then(|| (bits >> 32, bits & u32::MAX as u64))
}

pub(crate) struct Practice {
    rate: u32,
    /// The loop (first frame, frame after the last), packed.
    cycle: AtomicU64,
    /// Song seconds per deck second (as f64 bits): 0.8 when the tracks were
    /// stretched to play at 80 %.
    tempo: AtomicU64,
    clips: Vec<DeckClip>,
    /// The clip heard (`u32::MAX`: none).
    chosen: AtomicU32,
    /// Frames in which no clip is heard (the line being sung again), packed.
    gate: AtomicU64,
    /// Each clip's level as the output callback last left it.
    levels: [AtomicU32; MAX_CLIPS],
    /// Frames played since the deck opened.
    pub(super) clock: AtomicU64,
    /// The clock when the take in progress began.
    pub(super) take_clock: AtomicU64,
    /// Whether the take in progress keeps its audio.
    pub(super) keep: AtomicBool,
    log_clock: Box<[AtomicU64]>,
    log_pos: Box<[AtomicU64]>,
    logged: AtomicU64,
}

/// What the output callback works with during one block.
pub(crate) struct Cycle {
    span: Option<(u64, u64)>,
    seam: u64,
    gate: Option<(u64, u64)>,
    chosen: usize,
    levels: [f32; MAX_CLIPS],
    step: f32,
    clock: u64,
}

impl Practice {
    pub(super) fn new(rate: u32) -> Self {
        Practice {
            rate,
            cycle: AtomicU64::new(NONE),
            tempo: AtomicU64::new(1.0f64.to_bits()),
            clips: Vec::new(),
            chosen: AtomicU32::new(0),
            gate: AtomicU64::new(NONE),
            levels: Default::default(),
            clock: AtomicU64::new(0),
            take_clock: AtomicU64::new(0),
            keep: AtomicBool::new(true),
            log_clock: (0..LOG).map(|_| AtomicU64::new(0)).collect(),
            log_pos: (0..LOG).map(|_| AtomicU64::new(0)).collect(),
            logged: AtomicU64::new(0),
        }
    }

    pub(super) fn set_clips(&mut self, clips: Vec<DeckClip>) -> Result<()> {
        if clips.len() > MAX_CLIPS {
            return Err(Error::Invalid(format!("a deck lays at most {MAX_CLIPS} recordings over its tracks")));
        }
        self.clips = clips;
        Ok(())
    }

    pub(super) fn tempo(&self) -> f64 {
        f64::from_bits(self.tempo.load(Relaxed))
    }

    /// Deck frame of a song position, and back.
    fn frame_of(&self, secs: f64) -> u64 {
        (secs.max(0.0) / self.tempo() * self.rate as f64).round() as u64
    }

    fn secs_of(&self, frame: f64) -> f64 {
        frame / self.rate as f64 * self.tempo()
    }

    /// Output callback: playback jumped to `pos` before the frame the clock
    /// is at now.
    pub(super) fn jumped(&self, pos: u64) {
        self.log(self.clock.load(Relaxed), pos);
    }

    fn log(&self, clock: u64, pos: u64) {
        let n = self.logged.load(Relaxed);
        let slot = (n % LOG as u64) as usize;
        self.log_clock[slot].store(clock, Relaxed);
        self.log_pos[slot].store(pos, Relaxed);
        self.logged.store(n + 1, Release);
    }

    pub(super) fn begin(&self) -> Cycle {
        let mut levels = [0.0; MAX_CLIPS];
        for (level, stored) in levels.iter_mut().zip(&self.levels) {
            *level = f32::from_bits(stored.load(Relaxed));
        }
        let span = unpack(self.cycle.load(Relaxed));
        let seam = span.map_or(0, |(from, to)| ((SEAM_SECS * self.rate as f64) as u64).min((to - from) / 4));
        Cycle {
            span,
            seam,
            gate: unpack(self.gate.load(Relaxed)),
            chosen: self.chosen.load(Relaxed) as usize,
            levels,
            step: 1.0 / (RAMP_SECS * self.rate as f64).max(1.0) as f32,
            clock: self.clock.load(Relaxed),
        }
    }

    pub(super) fn end(&self, cycle: Cycle) {
        for (stored, level) in self.levels.iter().zip(cycle.levels) {
            stored.store(level.to_bits(), Relaxed);
        }
        self.clock.store(cycle.clock, Relaxed);
    }

    /// The clips at `pos`, each at its current level.
    fn clips_at(&self, cycle: &Cycle, pos: i64) -> f32 {
        self.clips.iter().zip(&cycle.levels).filter(|(_, l)| **l > 0.0).map(|(clip, l)| clip.at(pos) * l).sum()
    }

    /// Where the microphone heard something: `take_secs` into the take in
    /// progress, sung `delay_secs` before it was heard. Returns how many
    /// jumps playback had made by then since the take began (a new loop
    /// pass, or a seek) and the song position, in seconds.
    fn locate(&self, anchor_pos: u64, take_secs: f64, delay_secs: f64) -> (u64, f64) {
        let anchor = self.take_clock.load(Relaxed);
        let clock = anchor as f64 + (take_secs - delay_secs) * self.rate as f64;
        let (mut jumps, mut base_clock, mut base_pos) = (0u64, anchor as f64, anchor_pos as f64);
        let logged = self.logged.load(Acquire);
        for n in logged.saturating_sub(LOG as u64)..logged {
            let slot = (n % LOG as u64) as usize;
            let at = self.log_clock[slot].load(Relaxed);
            if at < anchor {
                continue;
            }
            if at as f64 > clock {
                break;
            }
            jumps += 1;
            base_clock = at as f64;
            base_pos = self.log_pos[slot].load(Relaxed) as f64;
        }
        (jumps, self.secs_of(base_pos + (clock - base_clock)))
    }
}

impl Shared {
    /// The tracks at `pos` (silence outside them).
    fn music_at(&self, pos: i64, gains: &[f32; MAX_TRACKS]) -> (f32, f32) {
        let (mut l, mut r) = (0.0, 0.0);
        if pos < 0 {
            return (l, r);
        }
        let i = pos as usize * 2;
        for ((samples, _), gain) in self.tracks.iter().zip(gains) {
            if i + 1 < samples.len() {
                let (a, b) = samples.pair(i);
                l += a * gain;
                r += b * gain;
            }
        }
        (l, r)
    }

    /// One frame of playback at `pos`, given the tracks' mix there: adds the
    /// clips, crosses the loop's seam, and returns the frame and the next
    /// position.
    pub(super) fn practice_frame(&self, cycle: &mut Cycle, pos: u64, gains: &[f32; MAX_TRACKS], l: f32, r: f32, player:Option<&super::preview::Player>) -> (f32, f32, u64) {
        let practice = &self.practice;
        cycle.clock += 1;
        if !practice.clips.is_empty() {
            let gated = cycle.gate.is_some_and(|(from, to)| pos + (RAMP_SECS * self.rate as f64) as u64 >= from && pos < to);
            for (i, level) in cycle.levels.iter_mut().enumerate().take(practice.clips.len()) {
                let target = if i == cycle.chosen && !gated { 1.0 } else { 0.0 };
                *level = if target > *level { (*level + cycle.step).min(target) } else { (*level - cycle.step).max(target) };
            }
        }
        let voice = practice.clips_at(cycle, pos as i64);
        let (mut l, mut r) = (l + voice, r + voice);
        let Some((from, to)) = cycle.span else { return (l, r, pos + 1) };
        if pos < to && pos + cycle.seam >= to {
            // The seam: the loop's end fades out while what leads into its
            // start fades in, at equal power (two unrelated sounds).
            let left = to - pos;
            let t = ((cycle.seam - left) as f32 + 0.5) / cycle.seam as f32 * std::f32::consts::FRAC_PI_2;
            let (fade_out, fade_in) = (t.cos(), t.sin());
            let other = from as i64 - left as i64;
            let (ml, mr) = player.map_or_else(||self.music_at(other, gains),|p|p.at(other));
            let voice = practice.clips_at(cycle, other);
            l = l * fade_out + (ml + voice) * fade_in;
            r = r * fade_out + (mr + voice) * fade_in;
        }
        if pos + 1 == to {
            practice.log(cycle.clock, from);
            return (l, r, from);
        }
        (l, r, pos + 1)
    }
}

impl Deck {
    /// Song seconds per second of playback: below 1 when the tracks were
    /// stretched to play slower (see [`Deck::set_tempo`]).
    pub fn tempo(&self) -> f64 {
        self.shared.practice.tempo()
    }

    /// Tell the deck that its tracks were stretched to play at `tempo` times
    /// the song's speed, so that positions, seeking, the loop and takes are
    /// all in song seconds. Set it right after opening.
    pub fn set_tempo(&self, tempo: f64) {
        let position = self.position_secs();
        let span = self.loop_span();
        self.shared.practice.tempo.store(tempo.clamp(0.25, 4.0).to_bits(), Relaxed);
        self.seek(position);
        let _ = self.set_loop(span);
    }

    /// Go round `from..to` (song seconds) from when playback reaches `to`.
    /// `None` stops looping; playback then carries on past the end.
    pub fn set_loop(&self, span: Option<(f64, f64)>) -> Result<()> {
        let practice = &self.shared.practice;
        let Some((from, to)) = span else {
            practice.cycle.store(NONE, Relaxed);
            return Ok(());
        };
        if !(to - from >= MIN_LOOP_SECS) {
            return Err(Error::Invalid(format!("a loop must last at least {MIN_LOOP_SECS} s")));
        }
        let (from, to) = (practice.frame_of(from).min(self.shared.len_frames()), practice.frame_of(to).min(self.shared.len_frames()));
        if to <= from {
            return Err(Error::Invalid("the loop lies past the end of the song".into()));
        }
        practice.cycle.store(pack(Some((from, to))), Relaxed);
        Ok(())
    }

    /// The loop in song seconds, if any.
    pub fn loop_span(&self) -> Option<(f64, f64)> {
        let practice = &self.shared.practice;
        unpack(practice.cycle.load(Relaxed)).map(|(a, b)| (practice.secs_of(a as f64), practice.secs_of(b as f64)))
    }

    /// Hear clip `index` (see [`Deck::open_with_clips`]), or none; the
    /// switch is a short crossfade.
    pub fn choose_clip(&self, index: Option<usize>) {
        self.shared.practice.chosen.store(index.map_or(u32::MAX, |i| i as u32), Relaxed);
    }

    /// Silence the clips from `from` to `to` (song seconds): the old take
    /// is not heard while the line is sung again. They fade out just
    /// before `from` and back in just after `to`.
    pub fn set_gate(&self, span: Option<(f64, f64)>) {
        let practice = &self.shared.practice;
        practice.gate.store(pack(span.map(|(a, b)| (practice.frame_of(a), practice.frame_of(b)))), Relaxed);
    }

    /// Follow the pitch of the singing like a take, but keep no audio: for
    /// practising round a loop or at another tempo, where the singing does
    /// not belong on the song's timeline. Only the last seconds stay in
    /// memory to judge the lines by, until practice ends (see
    /// [`Deck::heard_lately`]). Requires [`Deck::open_input`].
    pub fn start_practice(&mut self) -> Result<()> {
        self.begin_take(false)
    }

    /// Where the microphone heard something during the take in progress,
    /// `take_secs` into it, sung `delay_secs` before it was heard: how many
    /// times playback had jumped since the take began (a new pass of the
    /// loop, or a seek), and the song position in seconds.
    pub fn locate(&self, take_secs: f64, delay_secs: f64) -> Option<(u64, f64)> {
        let anchor = self.shared.take_start_frame.load(Relaxed);
        (anchor != NONE).then(|| self.shared.practice.locate(anchor, take_secs, delay_secs))
    }

    /// For pictures of the interface only: act as if a take had begun at
    /// song second `from`, without a microphone. Nothing is recorded;
    /// [`Deck::stop_take`] ends it.
    pub fn pretend_take(&self, from: f64) {
        self.shared.take_start_frame.store(self.shared.practice.frame_of(from).min(self.shared.len_frames()), Relaxed);
        self.shared.practice.take_clock.store(self.shared.practice.clock.load(Relaxed), Relaxed);
        self.shared.recording.store(true, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Capture, DeckTrack, LivePitch, MonitorOut};
    use super::*;
    use rtrb::{Producer, RingBuffer};
    use std::sync::mpsc::channel;
    use std::sync::Mutex;

    /// Left channel counts the frames 0, 1, 2...; right counts down.
    fn ramp(frames: usize) -> DeckTrack {
        DeckTrack { name: String::new(), samples: Arc::new((0..frames).flat_map(|i| [i as f32, -(i as f32)]).collect()), gain: 1.0 }
    }

    fn silent(frames: usize) -> DeckTrack {
        DeckTrack { name: String::new(), samples: Arc::new(vec![0.0; frames * 2]), gain: 1.0 }
    }

    fn sine(rate: u32, hz: f32, amp: f32, from: usize, n: usize) -> Vec<f32> {
        (from..from + n).map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin()).collect()
    }

    fn unheard() -> Producer<f32> {
        RingBuffer::<f32>::new(16).0
    }

    /// Play `frames` frames in blocks of `block`, returning the left channel.
    fn play(shared: &Shared, frames: usize, block: usize) -> Vec<f32> {
        let mut monitor = MonitorOut::new(shared.rate);
        let mut left = Vec::with_capacity(frames);
        let mut out = vec![0.0f32; block * 2];
        for _ in 0..frames / block {
            shared.render(&mut out, 2, &mut monitor);
            left.extend(out.chunks(2).map(|f| f[0]));
        }
        left
    }

    fn set_loop(shared: &Shared, from: u64, to: u64) {
        shared.practice.cycle.store(pack(Some((from, to))), Relaxed);
    }

    #[test]
    fn the_loop_goes_round_through_a_crossfade_and_logs_each_pass() {
        // 1 kHz keeps the numbers small: the seam is 20 frames.
        let shared = Shared::new(vec![ramp(1_000)], 1_000);
        set_loop(&shared, 100, 300);
        shared.position.store(250, Relaxed);
        shared.playing.store(true, Relaxed);
        let left = play(&shared, 500, 10);
        // Up to the seam: the song as it is.
        for (k, s) in left[..30].iter().enumerate() {
            assert_eq!(*s, (250 + k) as f32);
        }
        // The seam: frames 280..300 fade into frames 80..100.
        for k in 0..20 {
            let t = (k as f32 + 0.5) / 20.0 * std::f32::consts::FRAC_PI_2;
            let expected = (280 + k) as f32 * t.cos() + (80 + k) as f32 * t.sin();
            assert!((left[30 + k] - expected).abs() < 1e-3, "seam frame {k}: {} against {expected}", left[30 + k]);
        }
        // Then the loop's start, exactly, and round again.
        for k in 0..180 {
            assert_eq!(left[50 + k], (100 + k) as f32);
        }
        assert_eq!(left[250], 100.0);
        assert_eq!(left[270], 120.0);
        assert!(shared.playing.load(Relaxed), "a loop never runs off the end");
        let p = &shared.practice;
        assert_eq!(p.logged.load(Relaxed), 3, "three times round in 500 frames");
        assert_eq!((p.log_clock[0].load(Relaxed), p.log_pos[0].load(Relaxed)), (50, 100));
        assert_eq!((p.log_clock[1].load(Relaxed), p.log_pos[1].load(Relaxed)), (250, 100));
        assert_eq!(p.clock.load(Relaxed), 500);
        // Off: playback carries on past the old end.
        p.cycle.store(NONE, Relaxed);
        let left = play(&shared, 300, 10);
        assert_eq!(left[299], left[0] + 299.0);
        assert_eq!(p.logged.load(Relaxed), 3);
    }

    #[test]
    fn a_loop_starting_at_the_beginning_fades_in_from_silence_and_starting_after_it_plays_on() {
        let shared = Shared::new(vec![ramp(1_000)], 1_000);
        set_loop(&shared, 0, 200);
        shared.position.store(150, Relaxed);
        shared.playing.store(true, Relaxed);
        let left = play(&shared, 100, 10);
        // Nothing comes before the song: the seam fades into silence.
        let t = 19.5f32 / 20.0 * std::f32::consts::FRAC_PI_2;
        assert!((left[49] - 199.0 * t.cos()).abs() < 1e-3);
        assert_eq!(left[50], 0.0);
        assert_eq!(left[60], 10.0);
        // Seeking past the loop's end plays on, as in any audio editor.
        shared.seek_to.store(500, Relaxed);
        let left = play(&shared, 100, 10);
        assert_eq!(left[99], 599.0);
    }

    #[test]
    fn microphone_time_is_placed_on_the_song_through_every_pass() {
        let shared = Shared::new(vec![ramp(2_000)], 1_000);
        set_loop(&shared, 100, 300);
        shared.position.store(150, Relaxed);
        shared.playing.store(true, Relaxed);
        let mut ring = RingBuffer::<f32>::new(10_000).0;
        let mut monitor = MonitorOut::new(1_000);
        let mut out = [0.0f32; 20];
        // Some playing before the take, so the clock is not at zero.
        for _ in 0..7 {
            shared.render(&mut out, 2, &mut monitor);
        }
        assert_eq!(shared.position.load(Relaxed), 220);
        shared.recording.store(true, Relaxed);
        for _ in 0..100 {
            shared.capture(&[0.0f32; 10], 1, &mut ring, &mut unheard());
            shared.render(&mut out, 2, &mut monitor);
        }
        assert_eq!(shared.take_start_frame.load(Relaxed), 220);
        let p = &shared.practice;
        let at = |secs: f64, delay: f64, jumps: u64, song: f64| {
            let (j, s) = p.locate(shared.take_start_frame.load(Relaxed), secs, delay);
            assert!(j == jumps && (s - song).abs() < 1e-9, "{secs} s into the take: {j} jumps, {s} s; expected {jumps}, {song}");
        };
        at(0.0, 0.0, 0, 0.22);
        at(0.0795, 0.0, 0, 0.2995);
        // The first pass ends 80 frames in; the second starts at the loop's
        // start and lasts 200 frames.
        at(0.0805, 0.0, 1, 0.1005);
        at(0.2795, 0.0, 1, 0.2995);
        at(0.2805, 0.0, 2, 0.1005);
        // What was heard 30 ms late was sung 30 ms earlier.
        at(0.1105, 0.030, 1, 0.1005);
        at(0.1095, 0.030, 0, 0.2995);
        // A seek in the middle of the take counts as a jump too.
        shared.seek_to.store(1_000, Relaxed);
        shared.render(&mut out, 2, &mut monitor);
        at(1.0055, 0.0, 6, 1.0055);
        // At another tempo, deck time is song time scaled: at 80 % a second
        // of playback is 0.8 s of the song.
        p.tempo.store(0.8f64.to_bits(), Relaxed);
        at(0.0, 0.0, 0, 0.22 * 0.8);
        at(0.1805, 0.0, 1, 0.2005 * 0.8);
    }

    #[test]
    fn live_tuning_reference_uses_original_time_and_waits_for_seeks() {
        let shared = Shared::new(Vec::new(), 48_000);
        let reference = ams_dsp::pitch::PitchTrack {
            hop_secs: 0.01, offset_secs: 0.79, midi: vec![60.;3], confidence: vec![1.;3],
        };
        shared.monitor_guide.get_or_init(||super::super::live_tune::Guide::from_track(&reference, -1));
        shared.position.store(52_800, Relaxed);
        shared.out_latency_us.store(20_000, Relaxed);
        shared.in_latency_us.store(15_000, Relaxed);
        shared.monitor_trim_ms.store(40f32.to_bits(), Relaxed);
        assert_eq!(shared.guide_pitch(), None);
        shared.practice.tempo.store(0.8f64.to_bits(), Relaxed);
        assert_eq!(shared.guide_pitch(), Some(59.));
        shared.seek_to.store(1000, Relaxed);
        assert_eq!(shared.guide_pitch(), None);
    }

    #[test]
    fn a_take_asked_for_during_a_seek_starts_where_the_seek_lands() {
        // A line sung again starts with a seek to its lead-in and the take
        // at once: the microphone may come first. Nothing may be kept from
        // before the seek, or the take would be placed at the old position.
        let shared = Shared::new(vec![ramp(2_000)], 1_000);
        shared.position.store(900, Relaxed);
        shared.playing.store(true, Relaxed);
        let mut ring = RingBuffer::<f32>::new(10_000).0;
        let mut monitor = MonitorOut::new(1_000);
        let mut out = [0.0f32; 20];
        shared.render(&mut out, 2, &mut monitor);
        shared.seek_to.store(300, Relaxed);
        shared.recording.store(true, Relaxed);
        shared.capture(&[0.25f32; 10], 1, &mut ring, &mut unheard());
        assert_eq!(shared.take_start_frame.load(Relaxed), NONE, "the take waits for the seek");
        assert_eq!(ring.slots(), 10_000, "nothing is kept from before the seek");
        shared.render(&mut out, 2, &mut monitor);
        shared.capture(&[0.25f32; 10], 1, &mut ring, &mut unheard());
        assert_eq!(shared.take_start_frame.load(Relaxed), 310);
        let (jumps, secs) = shared.practice.locate(310, 0.0, 0.0);
        assert!(jumps == 0 && (secs - 0.31).abs() < 1e-9, "{jumps} jumps, {secs} s");
    }

    #[test]
    fn a_practice_take_follows_the_pitch_and_keeps_no_audio() {
        let rate = 16_000;
        let shared = Arc::new(Shared::new(vec![silent(rate as usize * 2)], rate));
        let (mut producer, consumer) = RingBuffer::<f32>::new(rate as usize * 4);
        let take = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = channel::<LivePitch>();
        let mut capture = Capture::new(shared.clone(), consumer, rate, take.clone(), tx).unwrap();
        shared.practice.keep.store(false, Relaxed);
        shared.take_generation.fetch_add(1, Relaxed);
        shared.recording.store(true, Relaxed);
        let tone = sine(rate, 330.0, 0.3, 0, rate as usize / 2);
        for block in tone.chunks(160) {
            shared.capture(block, 1, &mut producer, &mut unheard());
            while capture.step() {}
        }
        assert!(take.lock().unwrap().is_empty(), "nothing kept");
        let pitches: Vec<LivePitch> = rx.try_iter().collect();
        assert!(pitches.len() > 30, "{} estimates", pitches.len());
        let mid = pitches[pitches.len() / 2].frame;
        assert!((ams_dsp::pitch::hz_to_midi(mid.f0) - ams_dsp::pitch::hz_to_midi(330.0)).abs() < 0.05);
    }

    /// Practice is a minute long, played at 80 % and leaking into the
    /// microphone. The last seconds are there, with what was played beside
    /// what was heard, and no more than that.
    #[test]
    fn practice_remembers_its_last_seconds_and_what_was_played_then() {
        let rate = 8_000u32;
        let mut seed = 7u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            0.3 * (seed as i32 as f32 / i32::MAX as f32)
        };
        let song: Vec<f32> = (0..rate as usize * 61).flat_map(|_| { let x = noise(); [x, x] }).collect();
        let shared = Arc::new(Shared::new(vec![DeckTrack { name: String::new(), samples: Arc::new(song), gain: 1.0 }], rate));
        let (mut producer, consumer) = RingBuffer::<f32>::new(rate as usize);
        let take = Arc::new(Mutex::new(Vec::new()));
        let (tx, _rx) = channel::<LivePitch>();
        let mut capture = Capture::new(shared.clone(), consumer, rate, take.clone(), tx).unwrap();
        shared.practice.tempo.store(0.8f64.to_bits(), Relaxed);
        shared.practice.keep.store(false, Relaxed);
        shared.take_generation.fetch_add(1, Relaxed);
        shared.recording.store(true, Relaxed);
        shared.playing.store(true, Relaxed);
        let mut monitor = MonitorOut::new(rate);
        let (mut heard, mut late) = (Vec::new(), vec![0.0f32; 240]);
        let mut out = vec![0.0f32; 160];
        for _ in 0..60 * 100 {
            shared.render(&mut out, 2, &mut monitor);
            late.extend(out.chunks(2).map(|f| f[0] * 0.5));
            let block: Vec<f32> = late.drain(..80).collect();
            shared.capture(&block, 1, &mut producer, &mut unheard());
            while capture.step() {}
            heard.extend(block);
        }
        assert!(take.lock().unwrap().is_empty() && capture.reference.lock().unwrap().is_empty(), "there is no recording");
        let lately = capture.lately.lock().unwrap();
        let (kept, most) = (lately.mic.len(), super::super::LATELY_SECS * rate as usize);
        assert!((most..=most * 5 / 4).contains(&kept) && lately.gone + kept == heard.len(), "{kept} kept, {} gone", lately.gone);
        let last = lately.last(25.0, rate).unwrap();
        assert_eq!((last.mic.len(), last.from_secs), (25 * rate as usize, 35.0));
        assert_eq!(last.mic, heard[35 * rate as usize..]);
        // What was played, 30 ms before it was heard.
        let far = (240..last.mic.len()).map(|i| (last.mic[i] - 0.5 * last.played[i - 240]).abs()).fold(0.0f32, f32::max);
        assert!(far < 1e-3, "{far}");
        assert_eq!(lately.last(500.0, rate).unwrap().mic.len(), kept);
    }

    fn choose(shared: &Shared, index: Option<usize>) {
        shared.practice.chosen.store(index.map_or(u32::MAX, |i| i as u32), Relaxed);
    }

    #[test]
    fn the_old_take_is_silent_while_the_line_is_sung_again_and_a_b_switches_smoothly() {
        let rate = 1_000;
        let mut shared = Shared::new(vec![silent(2_000)], rate);
        let old = DeckClip { start_frame: 100, samples: Arc::new(vec![0.5; 1_500]), gain: 1.0 };
        let new = DeckClip { start_frame: 0, samples: Arc::new(vec![0.2; 2_000]), gain: 2.0 };
        shared.practice.set_clips(vec![old, new]).unwrap();
        shared.practice.gate.store(pack(Some((600, 900))), Relaxed);
        shared.playing.store(true, Relaxed);
        let left = play(&shared, 2_000, 10);
        let near = |a: f32, b: f32| (a - b).abs() < 1e-6;
        assert_eq!(left[99], 0.0);
        assert!(near(left[400], 0.5));
        // Gone, smoothly (15 frames), by the line's start; back, smoothly,
        // after its end.
        assert!(near(left[585], 0.5 / 15.0 * 14.0), "{}", left[585]);
        assert!(near(left[599], 0.0));
        assert!(left[600..900].iter().all(|s| *s == 0.0));
        assert!(near(left[900], 0.5 / 15.0));
        assert!(near(left[914], 0.5));
        assert!(near(left[1_599], 0.5));
        assert_eq!(left[1_600], 0.0, "the clip ended");
        assert!(left[400..1_100].windows(2).all(|w| (w[1] - w[0]).abs() <= 0.5 / 15.0 + 1e-6), "no steps");

        // A and B: the switch is a crossfade with no step either.
        shared.practice.gate.store(NONE, Relaxed);
        shared.seek_to.store(200, Relaxed);
        shared.playing.store(true, Relaxed);
        let a = play(&shared, 100, 10);
        assert!(near(a[99], 0.5));
        choose(&shared, Some(1));
        let b = play(&shared, 100, 10);
        assert!(b.windows(2).all(|w| (w[1] - w[0]).abs() <= 0.1 / 15.0 + 1e-6));
        assert!(near(b[7], 0.5 * 7.0 / 15.0 + 0.4 * 8.0 / 15.0), "halfway: some of each, {}", b[7]);
        assert!(near(b[99], 0.4), "B is 0.2 at a gain of 2");
        choose(&shared, None);
        assert_eq!(play(&shared, 100, 10)[99], 0.0);
    }

    /// The whole punch-in through both callbacks: the old take is heard up
    /// to the line, silent while it is sung again, and heard after; the
    /// microphone's audio is kept with the position it began at; put into
    /// the old take, it replaces exactly the line and fades in and out.
    #[test]
    fn punch_in_replaces_only_the_line_through_the_deck() {
        let rate = 8_000u32;
        let secs = |s: f64| (s * rate as f64) as usize;
        let old_take = sine(rate, 220.0, 0.3, 0, secs(4.0));
        let mut shared = Shared::new(vec![silent(secs(5.0))], rate);
        shared.practice.set_clips(vec![DeckClip { start_frame: 0, samples: Arc::new(old_take.clone()), gain: 1.0 }]).unwrap();
        // The line: 1.5 s to 2.5 s. Playback starts a second before it.
        let (line_from, line_to) = (secs(1.5), secs(2.5));
        shared.practice.gate.store(pack(Some((line_from as u64, line_to as u64))), Relaxed);
        shared.position.store(secs(0.5) as u64, Relaxed);
        shared.playing.store(true, Relaxed);
        let shared = Arc::new(shared);
        let (mut producer, consumer) = RingBuffer::<f32>::new(rate as usize * 4);
        let take = Arc::new(Mutex::new(Vec::new()));
        let (tx, _rx) = channel::<LivePitch>();
        let mut capture = Capture::new(shared.clone(), consumer, rate, take.clone(), tx).unwrap();
        shared.practice.keep.store(true, Relaxed);
        shared.take_generation.fetch_add(1, Relaxed);
        shared.recording.store(true, Relaxed);
        let singer = sine(rate, 330.0, 0.2, 0, secs(2.5));
        let mut monitor = MonitorOut::new(rate);
        let mut heard = Vec::new();
        let mut out = vec![0.0f32; 160];
        for block in singer.chunks(80) {
            shared.capture(block, 1, &mut producer, &mut unheard());
            while capture.step() {}
            shared.render(&mut out, 2, &mut monitor);
            heard.extend(out.chunks(2).map(|f| f[0]));
        }
        // Heard: the old take before the line (after its first fade-in) and
        // after it, nothing of it during the line.
        let at = |song: usize| heard[song - secs(0.5)];
        let ramp = secs(RAMP_SECS);
        for song in secs(0.6)..line_from - ramp {
            assert!((at(song) - old_take[song]).abs() < 1e-6);
        }
        assert!((line_from..line_to).all(|song| at(song) == 0.0));
        for song in line_to + ramp..secs(2.9) {
            assert!((at(song) - old_take[song]).abs() < 1e-6);
        }
        // Kept: everything sung, starting where playback was.
        let recorded = take.lock().unwrap().clone();
        assert_eq!(recorded, singer);
        let offset = shared.take_start_frame.load(Relaxed) as i64;
        assert_eq!(offset, secs(0.5) as i64);
        // Put into the old take with 20 ms fades: only the line changes.
        let fade = secs(0.02);
        let spliced = ams_dsp::splice::splice(&old_take, &recorded, offset, line_from, line_to, fade).unwrap();
        assert_eq!(spliced[..line_from - fade / 2], old_take[..line_from - fade / 2]);
        assert_eq!(spliced[line_to + fade / 2..], old_take[line_to + fade / 2..]);
        for song in line_from + fade / 2..line_to - fade / 2 {
            assert_eq!(spliced[song], singer[song - secs(0.5)]);
        }
        let worst = spliced.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(worst < 0.15, "the fades leave no click: largest step {worst}");
    }
}
