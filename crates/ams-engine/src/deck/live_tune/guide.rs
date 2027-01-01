//! The original singer's notes, and how this singer sings them: how late,
//! how far off, and whether it is this melody at all. The finished
//! correction asks the same of a whole line (`ams_tune::guide`); here only
//! what has been sung so far is known, so older evidence fades instead.
//! Runs on the microphone's worker thread.
use ams_dsp::pitch::{PitchTrack, VOICED_CONFIDENCE};

/// Built on the control thread, indexed in original song time: the note
/// sung at each moment, on the original's own tuning. Glides and vibrato
/// belong to the note around them; missing or weak pitch stays unvoiced.
pub struct Guide {
    hop: f64,
    start: f64,
    notes: Vec<f32>,
    /// Semitones the original is above A = 440 Hz.
    pub(super) tuning: f32,
    /// Share of each of the twelve notes, from C, and how far each of
    /// `STEPS` lies from it.
    shares: [f32; 12],
    thirds: Thirds,
}

impl Guide {
    pub fn from_track(track: &PitchTrack, key: i32) -> Self {
        let sung: Vec<f32> = track.midi.iter().enumerate().map(|(i, m)| {
            let sure = track.confidence.get(i).is_some_and(|q| (VOICED_CONFIDENCE..=1.0).contains(q));
            if sure && (12.0..=124.0).contains(m) { *m } else { 0.0 }
        }).collect();
        let tuning = tuning(&sung);
        let mut notes = vec![0.0; sung.len()];
        let mut i = 0;
        while i < sung.len() {
            let from = i;
            while i < sung.len() && sung[i] > 0.0 { i += 1; }
            settle(&sung[from..i], tuning, &mut notes[from..i]);
            i = i.max(from + 1);
        }
        // A note has company: three of five frames near it.
        let near = |i: usize| (i.saturating_sub(2)..(i + 3).min(sung.len())).filter(|k| sung[*k] > 0.0 && (sung[*k] - notes[i]).abs() < 0.65).count();
        let alone: Vec<usize> = (0..notes.len()).filter(|i| notes[*i] > 0.0 && near(*i) < 3).collect();
        for i in alone { notes[i] = 0.0; }
        let key = key.clamp(-24, 24) as f32;
        notes.iter_mut().filter(|n| **n > 0.0).for_each(|n| *n += key);
        let mut shares = [0.0f32; 12];
        for note in notes.iter().filter(|n| **n > 0.0) {
            shares[((note - tuning).round() as i32).rem_euclid(12) as usize] += 1.0;
        }
        let all = shares.iter().sum::<f32>().max(1.0);
        shares.iter_mut().for_each(|s| *s /= all);
        Guide { hop: track.hop_secs, start: track.offset_secs, notes, tuning, thirds: thirds(&shares), shares }
    }

    /// Whether the original may be in this key (bit 0 for C). An estimate can
    /// be wrong, and a good singer would then seem to be off all the time.
    pub fn agrees(&self, mask: u16) -> bool {
        let least = (0..12).map(|root| outside(&self.shares, major(root))).fold(1.0, f32::min);
        outside(&self.shares, mask) <= least + FITTING
    }

    pub fn at(&self, secs: f64) -> Option<f32> {
        if self.hop <= 0.0 || !self.hop.is_finite() || !secs.is_finite() || !self.start.is_finite() || secs < self.start || secs < 0.0 {
            return None;
        }
        self.notes.get(((secs - self.start) / self.hop).round() as usize).copied().filter(|n| *n > 0.0)
    }
}

/// How far a voice is above A = 440 Hz, if its notes agree on it.
fn tuning(sung: &[f32]) -> f32 {
    let (mut sin, mut cos, mut n) = (0.0f32, 0.0f32, 0.0f32);
    for m in sung.iter().filter(|m| **m > 0.0) {
        let turn = std::f32::consts::TAU * m.fract();
        (sin, cos, n) = (sin + turn.sin(), cos + turn.cos(), n + 1.0);
    }
    let off = sin.atan2(cos) / std::f32::consts::TAU;
    if n >= 200.0 && (sin * sin + cos * cos).sqrt() >= 0.3 * n && off.abs() >= 0.04 { off } else { 0.0 }
}

/// The likeliest notes of one voiced stretch: near what was sung, and no
/// more changes than needed.
fn settle(sung: &[f32], tuning: f32, notes: &mut [f32]) {
    const CHANGE: f32 = 2.4;
    let Some(low) = sung.iter().copied().reduce(f32::min) else { return };
    let high = sung.iter().copied().fold(low, f32::max);
    let first = (low - tuning).round() - 1.0;
    let states = ((high - tuning).round() + 2.0 - first) as usize;
    let mut total = vec![0.0f32; states];
    let mut from = vec![0u8; states * sung.len()];
    for (i, m) in sung.iter().enumerate() {
        let best = (0..states).min_by(|a, b| total[*a].total_cmp(&total[*b])).unwrap_or(0);
        let change = total[best] + CHANGE;
        for s in 0..states {
            let stays = total[s] <= change;
            from[i * states + s] = if stays { s } else { best } as u8;
            total[s] = total[s].min(change) + (m - tuning - first - s as f32).abs().min(1.5).powf(1.5);
        }
    }
    let mut s = (0..states).min_by(|a, b| total[*a].total_cmp(&total[*b])).unwrap_or(0);
    for i in (0..sung.len()).rev() {
        notes[i] = first + s as f32 + tuning;
        s = from[i * states + s] as usize;
    }
}

/// Delays tried, in steps of 20 ms: early to late. Later than early: what
/// the devices add unreported comes on top of the singer's own delay.
const LAG_SECS: f64 = 0.02;
const EARLIEST: i32 = -16;
const LAGS: usize = 45;
/// Offsets per semitone, and all of them (an octave does not matter).
const FINE: usize = 10;
const TURNS: usize = 12 * FINE;
/// Half the width of what counts as lying on the guide, in steps.
const NEAR: i32 = 8;
/// What a second of delay and a semitone of offset cost: of equally good
/// readings the plainest.
const LAG_COST: f32 = 0.12;
const LEAN_COST: f32 = 0.03;
/// Another reading has to be this much better than the one in use.
const SWITCH: f32 = 0.03;
/// Singing remembered, and what is taken as heard before any was.
const MEMORY_SECS: f32 = 6.0;
const DOUBT_SECS: f32 = 0.4;
/// Up to here a singer is believed to be off from the first note on. More
/// has to show for a while: a second voice or another tune is as likely.
const NEARBY: f32 = 1.3;
const FAR_SECS: f32 = 1.5;
const FAR_SHARE: f32 = 0.5;
/// A singer's offset is taken over from the search at once when this share
/// of the singing agrees on it.
const STEADY: f32 = 0.5;
/// So far off a singer may be and still mean the melody as it is.
const FURTHEST: f32 = 2.3;
/// Beyond that the singer chose a second voice: a third above or below, or a
/// fourth, which are also the sixths and the fifths of the other octave.
/// Such a voice may be out of tune as well, up to `VOICE_OFF` semitones.
const VOICES: [i32; 4] = [3, -3, 5, -5];
const VOICE_OFF: f32 = 0.5;
const VOICE_COST: f32 = 0.1;
/// The whole song may also be sung in another key, up to so many semitones
/// from the original: that distance stays the same where a second voice has
/// three semitones here and four there. It takes this long to show, and is
/// true of the whole song: it is asked over half a minute. Few notes may lie
/// a semitone nearer or further, and no voice in the key may explain more
/// than this share of what the other key does; once it is believed, less is
/// enough. In a minor key most thirds are three semitones: there the
/// difference is smaller, and has to last this long.
const KEYS: f32 = 4.6;
const KEY_SECS: f32 = 2.0;
const KEY_MEMORY_SECS: f32 = 30.0;
const KEY_COST: f32 = 0.05;
const BESIDE: [f32; 2] = [0.25, 0.4];
const UNLIKE: [f32; 2] = [0.7, 0.9];
const UNLIKE_SECS: f32 = 1.5;
/// The thirds of the key, in steps of it; a sixth is the same in another
/// octave. Where the keys the original's notes fit do not agree on one,
/// either of two notes is right. Whoever sings a third may be out of tune
/// too, 0.8 semitones either way.
const STEPS: [i32; 2] = [2, -2];
const THIRD_OFFS: usize = 17;
type Thirds = [[[f32; 2]; 12]; STEPS.len()];
/// A key fits when only so many more of the notes are outside it than of the
/// best one.
const FITTING: f32 = 0.04;
/// A note further than this from where it was expected is another note and
/// tells nothing of how far off the singer is.
const ANOTHER: f32 = 1.5;
/// Notes count in part up to this many semitones off when it is asked
/// whether this is the melody at all, and this share has to.
const ROUGHLY: f32 = 2.0;
const FITS: f32 = 0.35;
/// How far around the expected place a note of the guide is looked for,
/// what being that far off in time costs, and by how much a note in use is
/// preferred; pitch costs as many times what this singer's notes scatter by.
const AROUND_SECS: f64 = 0.16;
const APART: f32 = 1.6;
const STAY: f32 = 0.4;
/// How quickly a note tells of the singer's offset, and for how long: a
/// long one says no more about the next than a short one.
const LEARN_SECS: f32 = 0.6;
const LEARNT_SECS: f32 = 0.4;
const SCATTER: std::ops::Range<f32> = 0.2..0.8;

/// Semitones apart, an octave either way left out.
fn fold(d: f32) -> f32 {
    d - 12.0 * (d / 12.0).round()
}

/// One way to explain what has been sung: this much late, so many tenths of a
/// semitone off, and the melody itself (0) or a voice about so many
/// semitones from it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reading {
    lag: usize,
    offset: i32,
    voice: i32,
}

impl Reading {
    /// Semitones the singer is off.
    fn away(self) -> f32 {
        self.offset as f32 / FINE as f32
    }

    /// The melody, but in another key.
    fn other_key(self) -> bool {
        self.voice == 0 && self.away().abs() > FURTHEST + 0.01
    }
}

/// The notes of a major key, bit 0 for C; its relative minor has the same.
fn major(root: u32) -> u16 {
    (0xab5 << root | 0xab5 >> (12 - root)) & 4095
}

/// The share of the notes that are not in the key `mask`.
fn outside(shares: &[f32; 12], mask: u16) -> f32 {
    shares.iter().enumerate().filter(|(n, _)| mask >> n & 1 == 0).map(|(_, s)| s).sum()
}

/// How far each of `STEPS` lies from each of the twelve notes, in the keys
/// the original's notes fit. The key estimated for the song is not asked: if
/// that is wrong, a good second voice looks like a singer in another key.
fn thirds(shares: &[f32; 12]) -> Thirds {
    let least = (0..12).map(|root| outside(shares, major(root))).fold(1.0, f32::min);
    let mut thirds = [[[f32::MAX, f32::MIN]; 12]; STEPS.len()];
    for key in (0..12).map(major).filter(|key| outside(shares, *key) <= least + FITTING) {
        let next = |from: i32, by: i32| (1..12).map(|d| from + d * by).find(|n| key >> n.rem_euclid(12) & 1 == 1).unwrap_or(from);
        for (steps, thirds) in STEPS.iter().zip(&mut thirds) {
            for (note, [lowest, highest]) in thirds.iter_mut().enumerate() {
                // A note outside the key goes with the one below.
                let on = next(note as i32 + 1, -1);
                let apart = ((0..steps.abs()).fold(on, |at, _| next(at, steps.signum())) - on) as f32;
                (*lowest, *highest) = (lowest.min(apart), highest.max(apart));
            }
        }
    }
    thirds
}

/// How the guide is being sung.
pub(super) struct Follower {
    /// Seconds of singing at each delay and offset, fading, and the
    /// seconds in which either voice sang at each delay.
    hits: Vec<[f32; TURNS]>,
    either: [f32; LAGS],
    /// The hits of the last half minute, and those of each of `STEPS` by how
    /// far it is out of tune.
    long: Vec<[f32; TURNS]>,
    thirds: Vec<[[f32; THIRD_OFFS]; STEPS.len()]>,
    heard: f32,
    reading: Reading,
    fit: f32,
    since_search: u32,
    /// How far off the singer has been lately, in semitones.
    pub lean: f32,
    /// How far single notes lie from that.
    scatter: f32,
    note: Option<f32>,
    /// `lean` when this note began, and the seconds learnt from it.
    before: f32,
    learnt: f32,
}

impl Follower {
    pub fn new() -> Self {
        Follower { hits: vec![[0.0; TURNS]; LAGS], either: [0.0; LAGS], long: vec![[0.0; TURNS]; LAGS], thirds: vec![[[0.0; THIRD_OFFS]; STEPS.len()]; LAGS], heard: 0.0, reading: Reading { lag: -EARLIEST as usize, offset: 0, voice: 0 }, fit: 0.6, since_search: 0, lean: 0.0, scatter: 0.3, note: None, before: 0.0, learnt: 0.0 }
    }

    fn lag(l: usize) -> f64 {
        (l as i32 + EARLIEST) as f64 * LAG_SECS
    }

    /// One moment, `dt` seconds after the last: what is sung (`None`
    /// between notes) at `secs` of the song.
    pub fn hear(&mut self, guide: &Guide, secs: f64, sung: Option<f32>, dt: f32) {
        let (fade, slow) = ((-dt / MEMORY_SECS).exp(), (-dt / KEY_MEMORY_SECS).exp());
        let mut both = false;
        for l in 0..LAGS {
            let note = guide.at(secs - Self::lag(l));
            if sung.is_none() && note.is_none() { continue; }
            // A rest says less: the singer may have stopped altogether.
            let weight = if sung.is_some() { dt } else { 0.3 * dt };
            self.either[l] = self.either[l] * fade + weight;
            let hits = &mut self.hits[l];
            hits.iter_mut().for_each(|h| *h *= fade);
            let long = &mut self.long[l];
            long.iter_mut().chain(self.thirds[l].iter_mut().flatten()).for_each(|h| *h *= slow);
            let (Some(sung), Some(note)) = (sung, note) else { continue };
            both = true;
            let turn = (fold(sung - note) * FINE as f32).round() as i32;
            for d in 1 - NEAR..NEAR {
                let (at, more) = ((turn + d).rem_euclid(TURNS as i32) as usize, dt * (1.0 - d.abs() as f32 / NEAR as f32));
                hits[at] += more;
                long[at] += more;
            }
            let name = ((note - guide.tuning).round() as i32).rem_euclid(12) as usize;
            for (hits, thirds) in self.thirds[l].iter_mut().zip(&guide.thirds) {
                let turns = thirds[name].map(|apart| (fold(sung - note - apart) * FINE as f32).round() as i32 + THIRD_OFFS as i32 / 2);
                for (o, h) in hits.iter_mut().enumerate() {
                    let away = turns.map(|turn| (o as i32 - turn).abs());
                    *h += dt * (1.0 - away[0].min(away[1]) as f32 / NEAR as f32).max(0.0);
                }
            }
        }
        if let Some(sung) = sung {
            let note = guide.at(secs - Self::lag(self.reading.lag));
            let close = note.map_or(0.0, |n| (1.0 - fold(sung - n - self.reading.away()).abs() / ROUGHLY).max(0.0));
            self.fit += (close - self.fit) * (dt / 2.5).min(1.0);
        }
        if both {
            self.heard = (self.heard + dt).min(MEMORY_SECS);
            self.since_search += 1;
            if self.since_search >= 4 {
                self.since_search = 0;
                self.search();
            }
        }
    }

    /// The share of the singing `reading` explains.
    fn share(&self, reading: Reading) -> f32 {
        let hits = &self.hits[reading.lag];
        let at = |semitones: i32| hits[(reading.offset + semitones * FINE as i32).rem_euclid(TURNS as i32) as usize];
        let explained = match reading.voice.abs() {
            0 => at(0),
            // Three semitones here and four there, as the key has it.
            3 => at(reading.voice) + at(reading.voice + reading.voice.signum()),
            _ => at(reading.voice),
        };
        explained / (self.either[reading.lag] + DOUBT_SECS)
    }

    /// How good an explanation it is: of equally good ones the plainest.
    fn worth(&self, reading: Reading) -> f32 {
        let unusual = match reading {
            r if r.voice != 0 => VOICE_COST + LEAN_COST * r.away().abs(),
            r if r.other_key() => KEY_COST,
            r => LEAN_COST * r.away().abs(),
        };
        self.share(reading) - LAG_COST * Self::lag(reading.lag).abs() as f32 - unusual
    }

    /// The melody in another key, if the last half minute says so.
    fn other_key(&self) -> Option<Reading> {
        let believed = self.reading.other_key() as usize;
        let (nearest, furthest, fine) = ((FURTHEST * FINE as f32) as i32 + 1, (KEYS * FINE as f32) as i32, FINE as i32);
        let mut best = (0.0, None);
        for (lag, long) in self.long.iter().enumerate() {
            let at = |offset: i32| long[offset.rem_euclid(TURNS as i32) as usize];
            for offset in (nearest..=furthest).flat_map(|o| [o, -o]) {
                let secs = at(offset);
                let worth = secs * (1.0 - LAG_COST * Self::lag(lag).abs() as f32);
                if secs < KEY_SECS || worth <= best.0 { continue; }
                let beside = at(offset + fine).max(at(offset - fine));
                // A fourth is so near the furthest key that it counts as it is.
                let fourth = (-4..=4).map(|o| at(5 * fine * offset.signum() + o));
                let voice = self.thirds[lag].iter().flatten().copied().chain(fourth).fold(0.0, f32::max);
                if beside <= BESIDE[believed] * secs && voice <= (UNLIKE[believed] * secs).max((0.85 * secs).min(secs - UNLIKE_SECS)) {
                    best = (worth, Some(Reading { lag, offset, voice: 0 }));
                }
            }
        }
        best.1
    }

    fn search(&mut self) {
        let fine = FINE as f32;
        let (near, far, voice) = ((NEARBY * fine) as i32, (FURTHEST * fine) as i32, (VOICE_OFF * fine) as i32);
        let far = if self.heard >= FAR_SECS { far } else { near };
        // What another key explains is no second voice, and the other way.
        let key = self.other_key();
        let now = if self.reading.other_key() { key } else { Some(self.reading).filter(|r| key.is_none() || r.voice == 0) };
        let mut best = now.map_or((f32::MIN, self.reading), |now| (self.worth(now) + SWITCH, now));
        for lag in 0..LAGS {
            let melody = (-far..=far).map(|offset| Reading { lag, offset, voice: 0 });
            let voices = VOICES.iter().filter(|_| key.is_none()).flat_map(|v| (-voice..=voice).map(move |offset| Reading { lag, offset, voice: *v }));
            for reading in melody.chain(voices).chain(key) {
                let worth = self.worth(reading);
                if worth > best.0 && (reading.voice != 0 || reading.offset.abs() <= near || reading.other_key() || self.share(reading) >= FAR_SHARE) {
                    best = (worth, reading);
                }
            }
        }
        if best.1 == self.reading { return; }
        self.reading = best.1;
        // A small step is the slow drift `lean` follows by itself, and of
        // notes missed at random none tells of the rest.
        let now = self.reading.away();
        if !self.reading.other_key() && self.lean.abs() > FURTHEST { self.lean = 0.0; }
        if self.reading.voice == 0 && (self.lean - now).abs() > 0.5 && (self.reading.other_key() || self.share(self.reading) >= STEADY) {
            self.lean = now;
            self.scatter = self.scatter.min(0.3);
            self.fit = self.fit.max(FITS + 0.1);
        }
    }

    /// Whether it is the guide's melody that is being sung.
    pub fn follows(&self) -> bool {
        self.reading.voice == 0 && self.fit >= FITS
    }

    /// Whether most of the singing lies as a second voice does, not more
    /// than `VOICE_OFF` out of tune.
    pub fn second_voice(&self) -> bool {
        self.reading.voice != 0 && self.heard >= FAR_SECS && self.share(self.reading) >= FAR_SHARE
    }

    /// Whether enough has been sung to say how far off the singer is.
    pub fn knows(&self) -> bool {
        self.follows() && self.heard >= 0.6
    }

    /// The note of the guide a voice at `midi` is on, in the singer's
    /// octave. Notes begin and end when the singer says so: the one that
    /// suits both the moment and the pitch.
    pub fn choose(&mut self, guide: &Guide, secs: f64, midi: f32) -> Option<f32> {
        if !self.follows() {
            self.note = None;
            return None;
        }
        let x = midi - self.lean;
        let here = secs - Self::lag(self.reading.lag);
        let steps = (AROUND_SECS / 0.01) as i32;
        let mut best: Option<(f32, f32)> = None;
        let mut last = None;
        for i in 0..=2 * steps {
            // From the middle outwards, so that the nearest moment counts.
            let d = if i % 2 == 0 { i / 2 } else { -(i / 2 + 1) };
            let Some(note) = guide.at(here + d as f64 * 0.01) else { continue };
            if last == Some(note) { continue; }
            last = Some(note);
            let note = note + 12.0 * ((x - note) / 12.0).round();
            let stay = if self.note == Some(note) { STAY } else { 0.0 };
            let cost = (x - note).abs().min(3.0) / self.scatter.clamp(SCATTER.start, SCATTER.end) + APART * d.abs() as f32 / steps as f32 - stay;
            if best.is_none_or(|b| cost < b.0) { best = Some((cost, note)); }
        }
        // The singer may hold a note longer than the original did.
        let note = best.map(|b| b.1).or_else(|| self.note.filter(|n| (x - n).abs() < 0.6));
        if note != self.note {
            self.note = note;
            self.before = self.lean;
            self.learnt = 0.0;
        }
        note
    }

    /// A note was held at `midi` for `dt` more seconds: how far off it was
    /// tells how far off the next will be.
    pub fn learn(&mut self, guide: &Guide, secs: f64, midi: f32, dt: f32) {
        if self.learnt >= LEARNT_SECS { return; }
        self.learnt += dt;
        if let Some(off) = self.note.map(|note| midi - note).filter(|off| (off - self.lean).abs() < ANOTHER) {
            let off = off.clamp(self.lean - 1.0, self.lean + 1.0);
            let most = if self.reading.other_key() { KEYS } else { FURTHEST };
            self.lean = (self.lean + (off - self.lean) * (dt / LEARN_SECS).min(1.0)).clamp(-most, most);
        }
        // Of the note at this very moment, not of the nearest one.
        let here = secs - Self::lag(self.reading.lag);
        let Some(note) = guide.at(here).filter(|n| guide.at(here - 0.05) == Some(*n) && guide.at(here + 0.05) == Some(*n)) else { return };
        let away = fold(midi - note - self.before).abs().min(1.5);
        self.scatter += (away - self.scatter) * (dt / 1.5).min(1.0);
    }

    /// The part of `lean` that can be counted on for the next note.
    pub fn known(&self) -> f32 {
        if self.follows() { self.lean * super::listen::counts(self.lean, self.scatter) } else { 0.0 }
    }

    pub fn pause(&mut self) {
        self.note = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TUNE: [f32; 12] = [60.0, 62.0, 64.0, 65.0, 67.0, 65.0, 64.0, 60.0, 57.0, 59.0, 60.0, 67.0];

    /// Notes of 0.4 s with a short rest after each, from the start of the
    /// song, `sharp` semitones above A = 440 Hz.
    fn original(tune: &[f32], sharp: f32) -> PitchTrack {
        let midi: Vec<f32> = (0..tune.len() * 45).map(|i| if i % 45 < 40 { tune[i / 45] + sharp } else { 0.0 }).collect();
        PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: midi.iter().map(|m| (*m > 0.0) as u8 as f32).collect(), midi }
    }

    /// Sings the tune `late` seconds late with note `i` off by `off(i)`:
    /// the share of the second half in which the right note was chosen,
    /// and the follower at the end.
    fn sing(sharp: f32, late: f64, off: impl Fn(usize) -> f32) -> (f32, Follower) {
        sing_tune(&TUNE, sharp, late, off)
    }

    fn sing_tune(tune: &[f32], sharp: f32, late: f64, off: impl Fn(usize) -> f32) -> (f32, Follower) {
        let guide = Guide::from_track(&original(tune, sharp), 0);
        let mut f = Follower::new();
        let (mut right, mut all) = (0, 0);
        for step in 0..tune.len() * 45 {
            let secs = step as f64 * 0.01 + late;
            let i = step / 45;
            if step % 45 >= 40 {
                f.pause();
                f.hear(&guide, secs, None, 0.01);
                continue;
            }
            let sung = tune[i] + sharp + off(i);
            f.hear(&guide, secs, Some(sung), 0.01);
            let note = f.choose(&guide, secs, sung);
            if step % 45 > 5 { f.learn(&guide, secs, sung, 0.01); }
            if i >= tune.len() / 2 {
                all += 1;
                right += note.is_some_and(|n| fold(n - tune[i] - sharp).abs() < 0.05) as i32;
            }
        }
        (right as f32 / all as f32, f)
    }

    #[test]
    fn a_steadily_wrong_or_late_singer_is_still_followed() {
        for off in [-0.6, 0.9, -1.8, 2.0, -12.4] {
            let (right, f) = sing(0.0, 0.0, |_| off);
            assert!(right > 0.95, "{off}: {right}");
            assert!((fold(f.lean - off)).abs() < 0.15, "{off}: {}", f.lean);
            // As good as known: held through glides and note changes.
            assert!((fold(f.known() - off)).abs() < 0.25, "{off}: {}", f.known());
        }
        for late in [-0.25, 0.15, 0.3] {
            let (right, _) = sing(0.0, late, |_| -0.4);
            assert!(right > 0.9, "{late} s: {right}");
        }
    }

    /// `TUNE`'s note `i` moved `steps` notes of C major up.
    fn second_voice(i: usize, steps: i32) -> f32 {
        const NOTES: [i32; 7] = [0, 2, 4, 5, 7, 9, 11];
        let note = TUNE[i] as i32;
        let place = NOTES.iter().position(|n| *n == note % 12).unwrap() as i32 + steps;
        (note / 12 * 12 + 12 * place.div_euclid(7) + NOTES[place.rem_euclid(7) as usize]) as f32
    }

    #[test]
    fn a_second_voice_is_never_taken_for_a_singer_who_is_off() {
        // Thirds, fourths, fifths and sixths of the key, either way, and a
        // third in another octave; in tune and not quite.
        for steps in [2, -2, 3, -3, 4, -4, 5, -5, 9, -9] {
            for off in [0.0, -0.4, 0.4] {
                let (_, f) = sing_tune(&[TUNE, TUNE, TUNE].concat(), 0.0, 0.0, |i| second_voice(i % TUNE.len(), steps) - TUNE[i % TUNE.len()] + off);
                assert!(!f.follows() && f.known() == 0.0, "{steps} steps, {off}: {:?} off by {}", f.reading, f.lean);
                assert!(f.lean.abs() < 1.0, "{steps} steps, {off}: {}", f.lean);
            }
        }
    }

    #[test]
    fn another_key_is_followed_and_thirds_that_could_be_one_are_not() {
        for off in [3.0, -3.0, 4.0, -4.0, 2.8, -4.3] {
            let (right, f) = sing_tune(&[TUNE, TUNE].concat(), 0.0, 0.0, |_| off);
            assert!(right > 0.95 && (f.known() - off).abs() < 0.4, "{off}: {right}, {:?} off by {}", f.reading, f.lean);
        }
        // A third above, where the key has minor ones all the time: the notes
        // are three semitones away, one like the other.
        const NOTES: [f32; 12] = [62.0, 64.0, 69.0, 71.0, 69.0, 64.0, 62.0, 64.0, 57.0, 59.0, 57.0, 64.0];
        let (_, f) = sing_tune(&[TUNE, NOTES, NOTES].concat(), 0.0, 0.0, |i| if i < TUNE.len() { 0.0 } else { 3.0 });
        assert!(!f.follows(), "{:?}", f.reading);
    }

    #[test]
    fn notes_missed_at_random_go_to_the_note_of_the_moment() {
        const OFF: [f32; 12] = [0.3, -0.7, 0.6, -0.2, 0.7, -0.6, 0.1, -0.8, 0.5, -0.4, 0.7, -0.6];
        let (right, f) = sing(0.0, 0.0, |i| OFF[i]);
        assert!(right > 0.9, "{right}");
        // Nothing to hold on to between the notes.
        assert!(f.known().abs() < 0.3, "{} of {}", f.known(), f.lean);
    }

    #[test]
    fn another_tune_is_not_pulled_into_this_one() {
        const OTHER: [f32; 12] = [50.0, 57.0, 53.0, 61.0, 55.0, 48.0, 58.0, 54.0, 63.0, 51.0, 54.0, 58.0];
        let (_, f) = sing(0.0, 0.0, |i| OTHER[i] - TUNE[i]);
        assert!(!f.follows(), "{}", f.fit);
    }

    #[test]
    fn a_key_the_original_is_not_in_is_found_out() {
        for sharp in [0.0, 0.3] {
            let guide = Guide::from_track(&original(&TUNE, sharp), 2);
            // D major, and its neighbour whose C natural the tune has not.
            assert!(guide.agrees(major(2)) && guide.agrees(4095));
            for wrong in [0, 1, 3, 5, 8, 9, 10] { assert!(!guide.agrees(major(wrong)), "{wrong}"); }
        }
    }

    #[test]
    fn the_original_keeps_its_own_tuning() {
        let guide = Guide::from_track(&original(&TUNE, 0.3), 2);
        assert!((guide.tuning - 0.3).abs() < 0.02 && (guide.at(0.2).unwrap() - 62.3).abs() < 0.02, "{:?}", guide.at(0.2));
        assert_eq!(Guide::from_track(&original(&TUNE, 0.02), 0).at(0.2), Some(60.0));
        assert!(sing(0.45, 0.0, |_| -0.6).0 > 0.95);
    }
}
