//! What the singer means, worked out on the microphone's worker thread for
//! every new pitch: the note aimed at and how far off the singer is in
//! general. The output callback only carries it out.
//!
//! One note alone cannot tell: 60 cents under D is nearer to C sharp. But
//! people are off by much the same amount from note to note, so that amount
//! is followed: against the original singer where there is one, else
//! against the notes of the song's key (`ams_tune::aim` decides the same for
//! a finished take, all notes together).
use super::ear::Ear;
use super::guide::{Follower, Guide};
use super::{MonitorOptions, MonitorStyle};
use ams_dsp::pitch::{hz_to_midi, FreshPitch, PitchFrame, VOICED_CONFIDENCE};

/// The key and tuning of what is playing, known before the singing starts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorKey {
    /// Notes of the key, bit 0 for C; all twelve when it is not known.
    pub mask: u16,
    /// Semitones the instruments are above A = 440 Hz.
    pub tuning: f32,
}

impl Default for MonitorKey {
    fn default() -> Self {
        MonitorKey { mask: 4095, tuning: 0.0 }
    }
}

/// The keys a song goes through: a last chorus a semitone higher is common.
pub struct MonitorKeys {
    /// The one most of it is in, for when nothing plays.
    main: MonitorKey,
    /// Where each begins (song seconds), in order.
    parts: Box<[(f64, MonitorKey)]>,
}

impl MonitorKeys {
    pub fn new(main: MonitorKey, parts: Vec<(f64, MonitorKey)>) -> Self {
        MonitorKeys { main, parts: parts.into() }
    }

    /// The key at `secs` of the song; before the first begins, the first.
    pub fn at(&self, secs: Option<f64>) -> MonitorKey {
        let Some(secs) = secs else { return self.main };
        self.parts.iter().rev().find(|(from, _)| *from <= secs).or(self.parts.first()).map_or(self.main, |(_, key)| *key)
    }
}

impl MonitorKeys {
    /// The same, unless the original singer is not in the song's key as it
    /// was estimated: then nobody knows it. The original's notes are those of
    /// the whole song, so it is the key of most of it they are held against:
    /// a last chorus in another key would never fit them.
    fn beside(&self, guide: Option<&Guide>, secs: Option<f64>) -> MonitorKey {
        let key = self.at(secs);
        if guide.is_none_or(|guide| guide.agrees(self.main.mask)) { key } else { MonitorKey { mask: 4095, ..key } }
    }
}

impl From<MonitorKey> for MonitorKeys {
    fn from(key: MonitorKey) -> Self {
        MonitorKeys::new(key, Vec::new())
    }
}

/// Where the voice is to go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aim {
    /// The note meant; `None`: nobody can say.
    pub note: Option<f32>,
    /// Semitones the singer is above the notes in general.
    pub lean: f32,
    /// How much of the correction to make, 0 to 1: a doubtful one can only
    /// be left out.
    pub sure: f32,
}

impl Default for Aim {
    fn default() -> Self {
        Aim { note: None, lean: 0.0, sure: 1.0 }
    }
}

impl From<Option<f32>> for Aim {
    fn from(note: Option<f32>) -> Self {
        Aim { note, ..Aim::default() }
    }
}

/// Steps per semitone the offset is stored in, and of its certainty.
const FINE: f32 = 1000.0;

impl Aim {
    /// For one atomic: the output callback must never wait.
    pub fn pack(self) -> u64 {
        let lean = (self.lean * FINE).round() as i16;
        let sure = (self.sure * FINE).round() as u16;
        (u64::from(self.note.unwrap_or(0.0).to_bits()) << 32) | (u64::from(lean as u16) << 16) | u64::from(sure)
    }

    pub fn unpack(bits: u64) -> Self {
        let note = f32::from_bits((bits >> 32) as u32);
        Aim { note: (note > 0.0).then_some(note), lean: f32::from((bits >> 16) as u16 as i16) / FINE, sure: f32::from(bits as u16) / FINE }
    }
}

/// Offsets tried without a guide, either way in tenths of a semitone.
/// Further, other keys fit as well as the right one.
const STEP: f32 = 0.1;
const HALF: i32 = 12;
const OFFSETS: usize = 2 * HALF as usize + 1;
/// How far notes may lie from the grid around the singer's offset, from a
/// steady singer to one whose single notes say little, and what explaining
/// more costs.
const SPREADS: [f32; 4] = [0.15, 0.25, 0.4, 0.6];
const SPREAD_COST: f32 = 0.6;
/// A note is never worse than this: one wrong note must not move the rest.
/// But who is off by more than `FAR` semitones and still in the song's key
/// has to be so with every note: a tune in another key fits all but a few.
const WRONG_NOTE: f32 = 3.0;
const FAR: f32 = 0.65;
const WRONG_NOTE_FAR: f32 = 6.0;
/// Offsets are about this large, for one who sings in the song's key and
/// for one who does not: with every semitone alike 60 cents flat looks like
/// 40 sharp, and only this tells which is likelier. What one note alone is
/// off by is an accident, and those are smaller.
const USUAL: [f32; 2] = [0.8, 0.35];
const USUAL_ONCE: [f32; 2] = [0.4, 0.25];
/// Cost of a note outside the song's key, and of every note of a singer
/// who keeps to a key of his own.
const OUTSIDE: f32 = 4.0;
const OWN_KEY: f32 = 0.35;
/// What it costs the offset to move by one step.
const WANDER: f32 = 2.0;
/// Evidence counts up to this much, so that a changed singer is noticed.
const CERTAIN: f32 = 9.0;
/// A note of this length counts fully, a longer one a little more.
const FULL_SECS: f32 = 0.25;
const MOST: f32 = 1.6;
/// Below the first share of the votes a note is left alone, from the second
/// it is corrected in full: with a key to go by, and without.
const DOUBT: [std::ops::Range<f32>; 2] = [0.5..0.6, 0.55..0.7];

/// How far an offset is to be counted on for the next note, when single
/// notes scatter by `spread` around it.
pub(super) fn counts(offset: f32, spread: f32) -> f32 {
    offset * offset / (offset * offset + spread * spread).max(1e-6)
}

/// The singer's offset from the notes of the song's key, or else from any
/// semitones (`IN_KEY`, `OWN`).
struct Offsets {
    cost: [[[f32; OFFSETS]; SPREADS.len()]; 2],
    note: Option<f32>,
    /// The first note heard, and whether there have been others.
    first: Option<f32>,
    others: bool,
}
/// A second voice beside the original is off by no more than this.
const BESIDE: f32 = 0.6;
const IN_KEY: usize = 0;
const OWN: usize = 1;

/// The notes a voice at `x` may be on, for a singer whose notes scatter by
/// `spread`, and how badly it lies on each. The steadier the singer, the
/// less it takes to believe in a note outside the key.
fn places(x: f32, mask: u16, outside: f32, spread: f32) -> [(f32, f32); 5] {
    let centre = x.round() as i32;
    std::array::from_fn(|i| {
        let n = centre - 2 + i as i32;
        let away = x - n as f32;
        (n as f32, away * away / (2.0 * spread * spread) + if mask >> n.rem_euclid(12) & 1 == 0 { outside } else { 0.0 })
    })
}

impl Offsets {
    fn new() -> Self {
        Offsets { cost: [[[0.0; OFFSETS]; SPREADS.len()]; 2], note: None, first: None, others: false }
    }

    fn offset(j: usize) -> f32 {
        (j as i32 - HALF) as f32 * STEP
    }

    /// Which of the two are open: without a key there is only the second,
    /// and a scale the user chose is not to be doubted.
    fn open(key: MonitorKey, chosen: bool) -> std::ops::Range<usize> {
        if key.mask == 4095 { OWN..2 } else if chosen { IN_KEY..OWN } else { IN_KEY..2 }
    }

    /// A note held at `midi` counts `weight` more.
    fn learn(&mut self, midi: f32, key: MonitorKey, weight: f32) {
        self.others |= (midi - *self.first.get_or_insert(midi)).abs() > 0.7;
        for (own, costs) in self.cost.iter_mut().enumerate() {
            let (mask, more) = if own == OWN { (4095, OWN_KEY) } else { (key.mask, 0.0) };
            for (cost, spread) in costs.iter_mut().zip(SPREADS) {
                let before = *cost;
                let more = more + SPREAD_COST * (spread / SPREADS[0]).ln();
                for (j, c) in cost.iter_mut().enumerate() {
                    let beside = before[j.saturating_sub(1)].min(before[(j + 1).min(OFFSETS - 1)]) + WANDER;
                    let o = Self::offset(j);
                    let (outside, wrong) = if own == IN_KEY && o.abs() > FAR { (WRONG_NOTE_FAR, WRONG_NOTE_FAR) } else { (OUTSIDE, WRONG_NOTE) };
                    let least = places(midi - key.tuning - o, mask, outside, spread).iter().fold(wrong, |least, p| least.min(p.1));
                    *c = before[j].min(beside) + weight * (least + more);
                }
            }
        }
        let least = self.cost.iter().flatten().flatten().copied().fold(f32::MAX, f32::min);
        self.cost.iter_mut().flatten().flatten().for_each(|c| *c = (*c - least).min(CERTAIN));
    }

    /// The note a voice at `midi` is meant to be on, and the offset taken
    /// out for it: every offset has its say, by how likely it is, or only
    /// those `near` one that is known.
    fn choose(&mut self, midi: f32, key: MonitorKey, options: MonitorOptions, near: Option<f32>) -> Aim {
        let chosen = options.mask != 4095;
        let usual = if self.others { USUAL } else { USUAL_ONCE };
        if key.mask == 4095 && !self.others {
            // With nothing to compare it with, the nearest semitone.
            let note = self.note.filter(|n| (midi - n).abs() < 0.6).unwrap_or((midi - key.tuning).round() + key.tuning);
            self.note = Some(note);
            return Aim { note: self.note, ..Aim::default() };
        }
        let mut votes = [(0.0f32, 0.0f32, 0.0f32); 8];
        let mut all = 0.0;
        for own in Self::open(key, chosen) {
            for (cost, spread) in self.cost[own].iter().zip(SPREADS) {
                for (j, c) in cost.iter().enumerate() {
                    let o = Self::offset(j);
                    if near.is_some_and(|near| (o - near).abs() > BESIDE) { continue; }
                    let x = midi - key.tuning - o;
                    let weight = (-c - o * o / (2.0 * usual[own] * usual[own])).exp();
                    let mut open = places(x, if own == OWN { 4095 } else { key.mask }, OUTSIDE, spread).map(|(n, c)| (n, (-c).exp()));
                    // The notes a user chose are the only ones.
                    if chosen { open = [(options.nearest(x), 0.2); 5]; }
                    let sum = open.iter().map(|p| p.1).sum::<f32>().max(1e-9);
                    all += weight;
                    for (note, share) in open {
                        let Some(v) = votes.iter_mut().find(|v| v.1 == 0.0 || v.0 == note) else { continue };
                        // What single notes are off by besides says how far
                        // to count on the general offset.
                        let weight = weight * share / sum;
                        *v = (note, v.1 + weight, v.2 + weight * o * counts(o, spread));
                    }
                }
            }
        }
        let kept = self.note.map(|n| n - key.tuning);
        let favour = |v: &(f32, f32, f32)| v.1 + if kept.is_some_and(|k| (k - v.0).abs() < 0.01) { 0.15 * all } else { 0.0 };
        let best = votes.iter().max_by(|a, b| favour(a).total_cmp(&favour(b))).copied().unwrap_or_default();
        self.note = Some(best.0 + key.tuning);
        let doubt = &DOUBT[if key.mask == 4095 { OWN } else { IN_KEY }];
        let sure = ((best.1 / all.max(1e-9) - doubt.start) / (doubt.end - doubt.start)).clamp(0.0, 1.0);
        Aim { note: self.note, lean: best.2 / best.1.max(1e-9), sure }
    }
}

/// Whether this is singing: a sung note keeps still, a spoken syllable
/// slides all the way through. How steeply the pitch runs, in semitones a
/// second over a tenth of a second, averaged over half a second of voice.
struct Unrest {
    /// The last pitches, newest last; emptied by a pause.
    run: [f32; 20],
    len: usize,
    steep: f32,
}

/// Steeper than any single glide counts the same.
const STEEPEST: f32 = 12.0;
const UNREST_SECS: f32 = 0.5;
/// Singing up to here, speech from here on; and what is assumed at first.
const SPOKEN: std::ops::Range<f32> = 6.6..7.8;
const SUNG: f32 = 3.0;

impl Unrest {
    fn new() -> Self {
        Unrest { run: [0.0; 20], len: 0, steep: SUNG }
    }

    /// One pitch every `FreshPitch::HOP_SECS`. A vibrato is singing.
    fn hear(&mut self, midi: Option<f32>, vibrato: bool) {
        let Some(midi) = midi else { self.len = 0; return };
        self.run.copy_within(1.., 0);
        self.run[19] = midi;
        self.len = (self.len + 1).min(20);
        if self.len < 20 { return; }
        // The slope of the line through them.
        let slope = self.run.iter().enumerate().map(|(i, m)| (i as f32 - 9.5) * m).sum::<f32>() / 665.0 / FreshPitch::HOP_SECS as f32;
        let steep = if vibrato { SUNG } else { slope.abs().min(STEEPEST) };
        self.steep += (steep - self.steep) * FreshPitch::HOP_SECS as f32 / UNREST_SECS;
    }

    /// 1: sung, 0: spoken.
    fn sung(&self) -> f32 {
        ((SPOKEN.end - self.steep) / (SPOKEN.end - SPOKEN.start)).clamp(0.0, 1.0)
    }
}

/// Everything the worker knows about the singer. Survives pauses and seeks:
/// it is the same voice.
pub struct Listener {
    rate: f32,
    pitch: FreshPitch,
    frames: Vec<PitchFrame>,
    ear: Ear,
    follower: Follower,
    offsets: Offsets,
    /// Frames of audio heard, the last pitch used, seconds without a voice.
    clock: u64,
    used: u64,
    quiet: f32,
    /// How much the note being held has counted so far.
    counted: f32,
    unrest: Unrest,
}

/// In the free styles a voice this far from the original's note may still
/// mean it.
const MEANT: f32 = 0.85;
/// Decisions are made this often.
const EVERY_SECS: f32 = 0.0095;

impl Listener {
    pub fn new(rate: u32) -> ams_core::Result<Self> {
        Ok(Listener { rate: rate as f32, pitch: FreshPitch::new(rate)?, frames: Vec::new(), ear: Ear::new(rate as f32), follower: Follower::new(), offsets: Offsets::new(), clock: 0, used: 0, quiet: 1.0, counted: 0.0, unrest: Unrest::new() })
    }

    /// What the microphone just delivered. `song` is the song second the
    /// last of it was sung at, while the song is playing, and how fast it
    /// plays. The fundamental now (0: no voice) and where it is to go.
    pub fn hear(&mut self, block: &[f32], song: Option<(f64, f64)>, guide: Option<&Guide>, keys: Option<&MonitorKeys>, options: MonitorOptions, style: MonitorStyle) -> Option<(f32, Aim)> {
        // A scale the user chose is the key of the song.
        let mut key = keys.map_or_else(MonitorKey::default, |keys| keys.beside(guide, song.map(|(secs, _)| secs)));
        if options.mask != 4095 { key.mask = options.mask; }
        self.clock += block.len() as u64;
        let mut frames = std::mem::take(&mut self.frames);
        frames.clear();
        self.pitch.push(block, &mut frames);
        let mut result = None;
        for (i, frame) in frames.iter().enumerate() {
            let late = (frames.len() - 1 - i) as f64 * FreshPitch::HOP_SECS;
            let now = self.clock.saturating_sub((late * self.rate as f64) as u64).max(1);
            let song = song.map(|(secs, speed)| secs - (late + FreshPitch::AGE_SECS) * speed);
            let (hz, mut aim) = self.frame(now, frame, song.zip(guide), key, options, style);
            self.unrest.hear((hz > 0.0).then(|| hz_to_midi(hz)), self.ear.vibrato(now));
            aim.sure *= self.unrest.sung();
            result = Some((hz, aim));
        }
        self.frames = frames;
        result
    }

    fn frame(&mut self, now: u64, frame: &PitchFrame, song: Option<(f64, &Guide)>, key: MonitorKey, options: MonitorOptions, style: MonitorStyle) -> (f32, Aim) {
        let sung = frame.confidence >= VOICED_CONFIDENCE && frame.rms >= super::QUIETEST && (72.0..=1250.0).contains(&frame.f0);
        let dt = (now.saturating_sub(self.used) as f32 / self.rate).min(0.05);
        let due = dt >= EVERY_SECS;
        if due { self.used = now; }
        if !sung {
            self.quiet += if due { dt } else { 0.0 };
            if self.quiet > 0.04 {
                self.ear.forget();
                self.follower.pause();
                self.offsets.note = None;
                self.counted = 0.0;
            }
            if let (true, Some((secs, guide))) = (due && self.quiet < 1.0, song) {
                self.follower.hear(guide, secs, None, dt);
            }
            return (0.0, Aim::default());
        }
        self.quiet = 0.0;
        let midi = hz_to_midi(frame.f0);
        self.ear.hear(now, midi, 0.75);
        let settled = !self.ear.moving(now);
        let centre = self.ear.centre().unwrap_or(midi);
        if let (true, Some((secs, guide))) = (due, song) {
            self.follower.hear(guide, secs, Some(centre), dt);
        }
        let led = song.is_some() && self.follower.knows();
        if style == MonitorStyle::Guide {
            let Some((secs, guide)) = song else { return (frame.f0, Aim::default()) };
            let note = self.follower.choose(guide, secs, centre);
            if due && settled && self.ear.held(now) > 0.05 { self.follower.learn(guide, secs, centre, dt); }
            return (frame.f0, Aim { note, lean: self.follower.known(), sure: 1.0 });
        }
        if settled && due && self.ear.held(now) > 0.05 {
            // The same note does not become truer by being held for long.
            let weight = (dt / FULL_SECS).min(MOST - self.counted).max(0.0);
            self.counted += weight;
            if weight > 0.0 { self.offsets.learn(centre, key, weight); }
        } else if !settled {
            self.counted = 0.0;
        }
        if led {
            let (secs, guide) = song.unwrap();
            let original = self.follower.choose(guide, secs, centre);
            if due && settled && self.ear.held(now) > 0.05 { self.follower.learn(guide, secs, centre, dt); }
            // The original only settles which of two notes is meant: whoever
            // sings another tune or a second voice keeps to it.
            let own = centre - self.follower.lean;
            let note = original.filter(|n| (own - n).abs() <= MEANT && options.nearest(n - guide.tuning) == n - guide.tuning)
                .unwrap_or_else(|| options.nearest(own - guide.tuning) + guide.tuning);
            return (frame.f0, Aim { note: Some(note), lean: self.follower.known(), sure: 1.0 });
        }
        // Who sings in another key than the song's would else be taken for
        // one who is far off, although the original's notes say otherwise.
        let near = song.filter(|_| self.follower.second_voice()).map(|(_, guide)| guide.tuning - key.tuning).map(|d| d - d.round());
        (frame.f0, self.offsets.choose(centre, key, options, near))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const C_MAJOR: MonitorKey = MonitorKey { mask: 0xab5, tuning: 0.0 };
    #[test]
    fn a_song_is_in_the_key_of_the_part_that_plays() {
        let up = MonitorKey { mask: 0xf5a, tuning: 0.0 };
        let keys = MonitorKeys::new(C_MAJOR, vec![(12.0, C_MAJOR), (90.0, up)]);
        for (at, key) in [(None, C_MAJOR), (Some(-1.0), C_MAJOR), (Some(0.0), C_MAJOR), (Some(89.9), C_MAJOR), (Some(90.0), up), (Some(500.0), up)] {
            assert_eq!(keys.at(at), key, "{at:?}");
        }
        assert_eq!(MonitorKeys::from(up).at(Some(3.0)), up);
        // Also beside an original singer who sings two thirds of it in C and
        // the rest a semitone higher.
        let midi: Vec<f32> = (0..3).flat_map(|n| TUNE.iter().flat_map(move |note| [note + (n / 2) as f32; 45])).collect();
        let guide = Guide::from_track(&ams_dsp::pitch::PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }, 0);
        assert_eq!([10.0, 100.0].map(|at| keys.beside(Some(&guide), Some(at))), [C_MAJOR, up]);
        // A key the original is not in is no key at all.
        let wrong = MonitorKeys::new(MonitorKey { mask: 0x56b, tuning: 0.1 }, vec![(0.0, C_MAJOR)]);
        assert_eq!(wrong.beside(Some(&guide), Some(10.0)), MonitorKey { mask: 4095, tuning: 0.0 });
    }

    const TUNE: [f32; 14] = [60.0, 62.0, 64.0, 65.0, 67.0, 65.0, 64.0, 60.0, 57.0, 59.0, 60.0, 67.0, 69.0, 64.0];

    /// The notes decided for the tune sung with note `i` off by `off(i)`,
    /// as known half way through each.
    fn decided(key: MonitorKey, options: MonitorOptions, tune: &[f32], off: impl Fn(usize) -> f32) -> Vec<Aim> {
        let mut o = Offsets::new();
        tune.iter().enumerate().map(|(i, note)| {
            let sung = note + key.tuning + off(i);
            o.note = None;
            o.learn(sung, key, 0.8);
            let aim = o.choose(sung, key, options, None);
            o.learn(sung, key, 0.8);
            aim
        }).collect()
    }

    #[test]
    fn a_steady_offset_is_taken_out_before_the_note_is_named() {
        let free = MonitorOptions::default();
        for tuning in [0.0, 0.35] {
            let key = MonitorKey { tuning, ..C_MAJOR };
            for off in [-0.7, -0.6, 0.6, 0.7] {
                // The nearest semitone would be a wrong note every time.
                for (note, aim) in TUNE.iter().zip(decided(key, free, &TUNE, |_| off)).skip(6) {
                    assert_eq!(aim.note, Some(note + tuning), "{off}");
                    assert!((aim.lean - off).abs() < 0.2 && aim.sure > 0.9, "{off}: {aim:?}");
                }
            }
        }
    }

    #[test]
    fn a_steady_singer_may_leave_the_key_and_a_chosen_scale_may_not_be_left() {
        let mut tune = TUNE;
        tune[10] = 66.0;
        let at = |options: MonitorOptions| decided(C_MAJOR, options, &tune, |i| if i % 2 == 0 { 0.08 } else { -0.05 })[10];
        let free = at(MonitorOptions::default());
        assert!(free.note == Some(66.0) && free.sure > 0.9, "{free:?}");
        let note = at(MonitorOptions { mask: C_MAJOR.mask, ..Default::default() }).note.unwrap();
        assert!(note == 65.0 || note == 67.0, "{note}");
    }

    #[test]
    fn doubt_leaves_the_voice_alone() {
        // A quarter tone between two notes of the key, before anything is
        // known of the singer.
        let first = decided(C_MAJOR, MonitorOptions::default(), &[64.0], |_| 0.5)[0];
        assert!(first.sure < 0.1, "{first:?}");
        let near = decided(C_MAJOR, MonitorOptions::default(), &[64.0], |_| -0.1)[0];
        assert!(near.note == Some(64.0) && near.sure > 0.9, "{near:?}");
    }

    #[test]
    fn who_sings_in_another_key_is_not_dragged_into_this_one() {
        // The tune three semitones up: a semitone lower it would fit the key
        // but for one or two notes of the scale.
        for (note, aim) in TUNE.iter().zip(decided(C_MAJOR, MonitorOptions::default(), &TUNE, |i| if i % 2 == 0 { 2.95 } else { 3.05 })).skip(7) {
            let moved = (aim.note.unwrap() - (note + 3.0)).abs() * aim.sure;
            assert!(moved < 0.2, "{note}: {aim:?}");
        }
    }

    #[test]
    fn half_a_semitone_off_with_nothing_to_go_by_is_left_alone() {
        let free = MonitorOptions::default();
        for off in [0.5, -0.5] {
            for aim in decided(MonitorKey::default(), free, &TUNE, |_| off).iter().skip(3) {
                assert!(aim.sure < 0.2, "{off}: {aim:?}");
            }
        }
        // Of one note alone the nearest semitone is the best guess, and a
        // little off is no question.
        assert_eq!(decided(MonitorKey::default(), free, &[69.43], |_| 0.0)[0], Aim { note: Some(69.0), ..Aim::default() });
        for (note, aim) in TUNE.iter().zip(decided(MonitorKey::default(), free, &TUNE, |_| -0.25)) {
            assert!(aim.note == Some(*note) && aim.sure > 0.9, "{aim:?}");
        }
    }

    #[test]
    fn an_aim_survives_the_atomic() {
        for aim in [Aim::default(), Aim { note: Some(57.35), lean: -2.125, sure: 0.5 }, Aim { note: None, lean: 4.6, sure: 0.0 }] {
            assert_eq!(Aim::unpack(aim.pack()), aim);
        }
    }

    /// A voice at `midi(t)` (0: silent), rich in harmonics.
    fn voice(secs: f32, midi: impl Fn(f32) -> f32) -> Vec<f32> {
        let mut turn = 0.0f32;
        (0..(secs * 48_000.0) as usize).map(|i| {
            let m = midi(i as f32 / 48_000.0);
            if m <= 0.0 { return 0.0; }
            turn = (turn + ams_dsp::pitch::midi_to_hz(m) / 48_000.0) % 1.0;
            0.15 * (1..=6).map(|h| (std::f32::consts::TAU * turn * h as f32).sin() / h as f32).sum::<f32>()
        }).collect()
    }

    #[test]
    fn a_second_voice_keeps_its_notes_in_every_style_and_a_flat_one_does_not() {
        // The original's notes, and the singer's: a third of C major above
        // and below, and the original's own a semitone flat.
        let above = [64.0, 65.0, 67.0, 69.0, 71.0, 69.0, 67.0, 64.0, 60.0, 62.0, 64.0, 71.0, 72.0, 67.0];
        let below = [57.0, 59.0, 60.0, 62.0, 64.0, 62.0, 60.0, 57.0, 53.0, 55.0, 57.0, 64.0, 65.0, 60.0];
        for style in [MonitorStyle::Natural, MonitorStyle::Tight, MonitorStyle::Guide] {
            for (goal, off) in [(above, 0.0), (below, 0.0), (TUNE, -1.0)] {
                let (right, all) = beside_the_original(&TUNE, 0.0, C_MAJOR, style, &goal, off);
                assert!(all > 100 && right as f32 > 0.95 * all as f32, "{style:?} {off} {}: {right} of {all}", goal[0]);
            }
        }
    }

    #[test]
    fn a_tune_four_semitones_up_is_not_taken_for_one_a_semitone_flat() {
        // Most notes have their third there: it may be a second voice. In the
        // key of the song it would fit a semitone higher.
        let original = [60.0, 67.0, 60.0, 67.0, 62.0, 60.0, 67.0, 60.0, 64.0, 67.0, 60.0, 67.0, 69.0, 67.0];
        // Original and singer may both be tuned higher than the key says.
        for sharp in [0.0, 0.3] {
            let (right, all) = beside_the_original(&original, sharp, C_MAJOR, MonitorStyle::Natural, &original.map(|n| n + 4.0), sharp);
            assert!(all > 100 && right as f32 > 0.95 * all as f32, "{sharp}: {right} of {all}");
        }
    }

    /// Sings the notes `goal`, `off` by so much, while the original sings
    /// `tune`, `sharp` semitones above A = 440 Hz: how often they are aimed at
    /// from the third second on, in the middle of the notes, and of how many
    /// times.
    fn beside_the_original(tune: &[f32; 14], sharp: f32, key: MonitorKey, style: MonitorStyle, goal: &[f32; 14], off: f32) -> (i32, i32) {
        let note = |t: f32| (t / 0.45) as usize;
        let midi: Vec<f32> = (0..tune.len() * 45).map(|i| if i % 45 < 40 { tune[i / 45] + sharp } else { 0.0 }).collect();
        let guide = Guide::from_track(&ams_dsp::pitch::PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: midi.iter().map(|m| (*m > 0.0) as u8 as f32).collect(), midi }, 0);
        let (mut listener, key) = (Listener::new(48_000).unwrap(), MonitorKeys::from(key));
        let sound = voice(goal.len() as f32 * 0.45, |t| if t % 0.45 < 0.4 { goal[note(t)] + off } else { 0.0 });
        let (mut right, mut all) = (0, 0);
        for (i, block) in sound.chunks_exact(480).enumerate() {
            let t = (i + 1) as f32 * 0.01;
            let Some((hz, aim)) = listener.hear(block, Some((t as f64, 1.0)), Some(&guide), Some(&key), MonitorOptions::default(), style) else { continue };
            if t < 2.7 || !(0.15..0.35).contains(&(t % 0.45)) || hz <= 0.0 { continue; }
            all += 1;
            right += ((aim.note.unwrap_or(hz_to_midi(hz)) - goal[note(t)]).abs() < 0.2) as i32;
        }
        (right, all)
    }

    #[test]
    fn a_wrong_key_of_the_song_does_not_move_a_second_voice() {
        // The third of C major above the original, the song taken for one a
        // semitone or a fifth higher.
        let above = [64.0, 65.0, 67.0, 69.0, 71.0, 69.0, 67.0, 64.0, 60.0, 62.0, 64.0, 71.0, 72.0, 67.0];
        for mask in [0xab5 << 1 & 4095 | 0xab5 >> 11, 0xab5 << 7 & 4095 | 0xab5 >> 5] {
            let (right, all) = beside_the_original(&TUNE, 0.0, MonitorKey { mask, tuning: 0.0 }, MonitorStyle::Natural, &above, 0.0);
            assert!(all > 100 && right as f32 > 0.95 * all as f32, "{mask:x}: {right} of {all}");
        }
    }

    #[test]
    fn a_voice_that_never_rests_is_speech() {
        let mut listener = Listener::new(48_000).unwrap();
        // Two notes held, then speech: always on the move.
        let sound = voice(5.0, |t| if t < 2.0 { if t < 1.0 { 59.9 } else { 63.9 } } else if t < 2.1 { 0.0 } else { 55.0 + 5.0 * (std::f32::consts::TAU * 1.9 * t).sin() + 2.0 * (std::f32::consts::TAU * 0.7 * t).sin() });
        let mut sure = Vec::new();
        for block in sound.chunks_exact(480) {
            if let Some((_, aim)) = listener.hear(block, None, None, Some(&C_MAJOR.into()), MonitorOptions::default(), MonitorStyle::Natural) { sure.push(aim.sure); }
        }
        let share = |from: usize, to: usize, f: &dyn Fn(f32) -> bool| sure[from..to].iter().filter(|s| f(**s)).count() as f32 / (to - from) as f32;
        assert!(share(20, 190, &|s| s > 0.9) > 0.9, "{:?}", &sure[20..190]);
        assert!(share(380, 490, &|s| s < 0.1) > 0.8, "{:?}", &sure[380..]);
    }

    #[test]
    fn a_wide_vibrato_is_not_taken_for_speech() {
        let mut listener = Listener::new(48_000).unwrap();
        let sound = voice(4.0, |t| 60.0 + (t / 0.2).min(1.0) * 0.9 * (std::f32::consts::TAU * 5.5 * t).sin());
        for (i, block) in sound.chunks_exact(480).enumerate() {
            let aim = listener.hear(block, None, None, Some(&C_MAJOR.into()), MonitorOptions::default(), MonitorStyle::Natural);
            if let (100.., Some((_, aim))) = (i, aim) { assert!(aim.note == Some(60.0) && aim.sure > 0.9, "{i}: {aim:?}"); }
        }
    }
}
