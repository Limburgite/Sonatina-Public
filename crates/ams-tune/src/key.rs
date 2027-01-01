//! What the accompaniment says about where the notes are: the key of the
//! song and how far its tuning is from A = 440 Hz.
//!
//! The singer who has to be corrected is the worst witness for the key: a
//! voice half a semitone flat throughout sounds like the key below. The
//! instruments are in tune with each other, so without an original singer
//! to follow they are asked first (see [`estimate_key`]).
//!
//! A song can change its key: a last chorus a semitone higher is common.
//! The key is therefore heard in sections, each with its own notes.

use crate::aim::{suits, Cost, Grid, Sung, REACH};
use crate::{key_fit, Note, Scale, ScaleKind};
use ams_dsp::pitch::{midi_to_hz, PitchTrack};
use serde::{Deserialize, Serialize};

/// The range listened to: C2 to C6, where chords and bass lines lie.
const LOWEST: usize = 36;
const NOTES: usize = 48;
/// Steps per semitone.
const FINE: usize = 5;
/// Moments looked at; a longer song is sampled evenly.
const MOMENTS: usize = 420;

/// Pitch classes and tuning of an accompaniment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tonality {
    /// Share of each pitch class (0 = C), counted on the song's own tuning.
    pub chroma: [f32; 12],
    /// Semitones the instruments are above A = 440 Hz (−0.5 to 0.5).
    pub tuning: f32,
    /// How well their notes agree on that tuning, 0 to 1. Drums, noise and
    /// deep vibrato agree on none.
    pub agreement: f32,
    /// The same pitch classes moment by moment.
    pub moments: Vec<Moment>,
}

/// What sounds around one moment of an accompaniment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    pub secs: f64,
    /// Share of each pitch class; all zero when nothing is heard.
    pub chroma: [f32; 12],
}

impl Tonality {
    /// Tonality of an accompaniment (mono). `None` when there is nothing to
    /// hear in it.
    pub fn of(mono: &[f32], rate: u32) -> Option<Tonality> {
        let step = ((rate as f32 / 5_500.0).floor() as usize).max(1);
        let slow = decimate(mono, step);
        let rate = rate as f32 / step as f32;
        // About three quarters of a second: neighbouring semitones apart
        // down to the bass.
        let window = (rate * 0.74) as usize;
        if window < 64 || slow.len() < window {
            return None;
        }
        let hann: Vec<f32> = (0..window).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * (i as f32 + 0.5) / window as f32).cos()).collect();
        let hop = (window / 2).max((slow.len() - window) / MOMENTS + 1);
        let bins = NOTES * FINE;
        let turn: Vec<f32> = (0..bins).map(|b| 2.0 * (std::f32::consts::TAU * midi_to_hz(LOWEST as f32 + b as f32 / FINE as f32) / rate).cos()).collect();
        // Each partial that stands out, with its place between the semitones.
        let mut heard: Vec<(f32, f32)> = Vec::new();
        // How many of them each moment adds, and when it is.
        let mut ends: Vec<(f64, usize)> = Vec::new();
        let mut frame = vec![0.0f32; window];
        let mut loud = vec![0.0f32; bins];
        for start in (0..=slow.len() - window).step_by(hop) {
            for ((f, s), h) in frame.iter_mut().zip(&slow[start..]).zip(&hann) {
                *f = s * h;
            }
            // One Goertzel filter per bin.
            for (level, c) in loud.iter_mut().zip(&turn) {
                let (mut a, mut b) = (0.0f32, 0.0f32);
                for s in &frame {
                    let next = s + c * a - b;
                    b = a;
                    a = next;
                }
                *level = (a * a + b * b - c * a * b).max(0.0).sqrt();
            }
            let all = loud.iter().map(|l| l * l).sum::<f32>().sqrt();
            if all < 1e-3 {
                continue;
            }
            ends.push(((start + window / 2) as f64 / rate as f64, heard.len()));
            for b in 1..bins - 1 {
                let (l, m, r) = (loud[b - 1], loud[b], loud[b + 1]);
                if m > l && m >= r && m > 0.05 * all {
                    let bend = l - 2.0 * m + r;
                    let aside = if bend < 0.0 { (0.5 * (l - r) / bend).clamp(-0.5, 0.5) } else { 0.0 };
                    heard.push((LOWEST as f32 + (b as f32 + aside) / FINE as f32, m / all));
                }
            }
        }
        let total: f32 = heard.iter().map(|(_, w)| w).sum();
        if total <= 0.0 {
            return None;
        }
        let (sin, cos) = heard.iter().fold((0.0f32, 0.0f32), |(s, c), (m, w)| {
            let turn = std::f32::consts::TAU * m.fract();
            (s + w * turn.sin(), c + w * turn.cos())
        });
        let agreement = (sin * sin + cos * cos).sqrt() / total;
        let tuning = sin.atan2(cos) / std::f32::consts::TAU;
        let chroma_of = |heard: &[(f32, f32)]| {
            let mut chroma = [0.0f32; 12];
            for (m, w) in heard {
                let on_grid = m - tuning;
                if (on_grid - on_grid.round()).abs() < 0.3 {
                    chroma[(on_grid.round() as i32).rem_euclid(12) as usize] += w;
                }
            }
            shares(chroma)
        };
        let chroma = chroma_of(&heard);
        if chroma.iter().sum::<f32>() <= 0.0 {
            return None;
        }
        let moments = ends.iter().enumerate().map(|(i, &(secs, from))| {
            let to = ends.get(i + 1).map_or(heard.len(), |next| next.1);
            Moment { secs, chroma: chroma_of(&heard[from..to]) }
        }).collect();
        Some(Tonality { chroma, tuning, agreement, moments })
    }

    /// The same accompaniment moved by `semitones` (the karaoke key change).
    pub fn shifted(&self, semitones: f32) -> Tonality {
        let whole = (self.tuning + semitones).round();
        let up = |chroma: &[f32; 12]| turned(chroma, whole as i32);
        Tonality {
            chroma: up(&self.chroma),
            tuning: self.tuning + semitones - whole,
            agreement: self.agreement,
            moments: self.moments.iter().map(|m| Moment { secs: m.secs, chroma: up(&m.chroma) }).collect(),
        }
    }

    /// The tuning to put notes on: A = 440 Hz unless the instruments
    /// clearly agree on another.
    pub fn trusted_tuning(&self) -> f32 {
        if self.agreement >= 0.35 && self.tuning.abs() >= 0.04 { self.tuning } else { 0.0 }
    }
}

/// Pitch classes `by` semitones higher.
fn turned(chroma: &[f32; 12], by: i32) -> [f32; 12] {
    std::array::from_fn(|i| chroma[(i as i32 - by).rem_euclid(12) as usize])
}

fn shares(mut chroma: [f32; 12]) -> [f32; 12] {
    let sum: f32 = chroma.iter().sum();
    if sum > 0.0 {
        chroma.iter_mut().for_each(|c| *c /= sum);
    }
    chroma
}

/// How much an accompaniment says about the key, 0 to 1: a drone or a
/// single bass note belongs to many.
fn says(chroma: &[f32; 12]) -> f32 {
    let different = 1.0 / chroma.iter().map(|c| c * c).sum::<f32>().max(1e-6);
    ((different - 2.0) / 3.0).clamp(0.0, 1.0)
}

/// `mono` at a `step`th of its rate, low-passed first.
fn decimate(mono: &[f32], step: usize) -> Vec<f32> {
    if step == 1 {
        return mono.to_vec();
    }
    let half = 4 * step as isize;
    let taps: Vec<f32> = (-half..=half)
        .map(|i| {
            let x = i as f32 * 0.9 / step as f32;
            let sinc = if i == 0 { 1.0 } else { (std::f32::consts::PI * x).sin() / (std::f32::consts::PI * x) };
            sinc * (0.5 + 0.5 * (std::f32::consts::PI * i as f32 / (half + 1) as f32).cos())
        })
        .collect();
    let sum: f32 = taps.iter().sum();
    (0..mono.len() / step)
        .map(|k| {
            let centre = (k * step) as isize;
            taps.iter().enumerate().map(|(i, t)| t * mono.get((centre + i as isize - half) as usize).copied().unwrap_or(0.0)).sum::<f32>() / sum
        })
        .collect()
}

/// How much likelier a pitch class of the key is than one outside it
/// (natural logarithm), for the notes and overtones of instruments.
const IN_KEY: f32 = 2.0;
/// What a change of key has to be worth, in the same measure for a second
/// of music: about ten seconds in which a quarter of what sounds is outside
/// the old key (a chorus two semitones up), or five with half of it. A
/// borrowed chord is not.
const CHANGE: f32 = 5.0;

/// The keys an accompaniment goes through: where each begins and its major
/// root (a minor key counts as its relative major).
fn sections(moments: &[Moment]) -> Vec<(f64, u8)> {
    let Some(first) = moments.first() else { return vec![(0.0, 0)] };
    let major = |root: usize| Scale { root: root as u8, kind: ScaleKind::Major };
    let mut total = [0.0f32; 12];
    let mut from: Vec<[u8; 12]> = Vec::with_capacity(moments.len());
    let mut before = first.secs;
    for moment in moments {
        let secs = ((moment.secs - before) as f32).clamp(0.05, 2.0);
        before = moment.secs;
        let best = (0..12).max_by(|a, b| total[*a].total_cmp(&total[*b])).unwrap_or(0);
        let mut came = [0u8; 12];
        let held = total;
        for (root, total) in total.iter_mut().enumerate() {
            let stays = held[root] >= held[best] - CHANGE;
            came[root] = if stays { root } else { best } as u8;
            let inside: f32 = moment.chroma.iter().enumerate().filter(|(pc, _)| major(root).contains(*pc as i32)).map(|(_, c)| c).sum();
            *total = if stays { held[root] } else { held[best] - CHANGE } + IN_KEY * secs * inside;
        }
        from.push(came);
    }
    let mut root = (0..12).max_by(|a, b| total[*a].total_cmp(&total[*b])).unwrap_or(0);
    let mut found: Vec<(f64, u8)> = Vec::new();
    for (moment, came) in moments.iter().zip(&from).rev() {
        match found.last_mut() {
            Some(section) if section.1 == root as u8 => section.0 = moment.secs,
            _ => found.push((moment.secs, root as u8)),
        }
        root = came[root] as usize;
    }
    found.reverse();
    found
}

/// The key of a song.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    /// The key most of it is in.
    pub scale: Scale,
    /// Semitones the song is above A = 440 Hz.
    pub tuning: f32,
    /// Where each key begins (song time), the first being there from the
    /// start. One for most songs.
    pub sections: Vec<(f64, Scale)>,
    /// The take fits another key clearly better than the song's: how many
    /// semitones that one is above it (−4 to 6), an octave either way not
    /// counted. The key here is the song's.
    pub own: Option<i32>,
    /// Heard in the song, not only guessed from the take.
    pub heard: bool,
}

impl Key {
    /// The key at `secs` of the song.
    pub fn at(&self, secs: f64) -> Scale {
        self.sections.iter().rev().find(|(from, _)| *from <= secs).or(self.sections.first()).map_or(self.scale, |(_, scale)| *scale)
    }

    /// The key moved as a whole, its changes along with it.
    pub fn transposed(&self, semitones: i32) -> Key {
        Key { scale: self.scale.shifted(semitones), sections: self.sections.iter().map(|(at, s)| (*at, s.shifted(semitones))).collect(), ..self.clone() }
    }
}

/// Correlations this far apart are clearly different.
const CLEAR: f32 = 0.06;
/// What the take counts for next to them, by the cost of its average note:
/// its notes are many, but one singer's mistakes are all of a kind, and a
/// long take must not outvote the instruments.
const TAKE_COUNTS: f32 = 4.0;
/// A singer in a key of their own is not half a semitone off it as well.
const OWN_REACH: f32 = 0.45;
/// How much better that key has to fit, their offsets aside: about three
/// notes that are right in the one and cannot be in the other.
const OWN_CLEAR: f32 = 6.0;
/// The same for keys a fifth from being a semitone flat, which many are.
const OWN_CLEARER: f32 = 12.0;
/// And from being a semitone sharp, which few are: a take in tune in its own
/// key would be moved as a whole.
const OWN_BELOW: f32 = 2.0;
/// Notes it takes to tell.
const OWN_NOTES: usize = 12;

/// The key a take has to be in: from the original melody and the
/// accompaniment (both as heard, with any key change), else from the notes
/// that were sung, each key being given the singer's own offset that suits
/// it best (see `aim`). `None` with too little of everything.
pub fn estimate_key(melody: Option<&PitchTrack>, backing: Option<&Tonality>, sung: &[Note]) -> Option<Key> {
    let tuning = backing.map_or(0.0, Tonality::trusted_tuning);
    let mut points = [0.0f32; 12];
    let mut minor = [0.0f32; 12];
    let mut known = false;
    let mut hear = |weight: &[f32; 12], trust: f32| {
        for root in 0..12 {
            let (major, relative) = (key_fit(weight, Scale { root: root as u8, kind: ScaleKind::Major }), key_fit(weight, Scale { root: ((root + 9) % 12) as u8, kind: ScaleKind::Minor }));
            points[root] += trust * major.max(relative) / CLEAR;
            minor[root] += trust * (relative - major);
        }
        known = true;
    };
    // The song as if it stayed in the key it is in longest.
    let parts = backing.map_or_else(|| vec![(0.0, 0)], |b| sections(&b.moments));
    let part_at = |secs: f64| parts.iter().rposition(|(from, _)| *from <= secs).unwrap_or(0);
    let mut lasting = vec![0usize; parts.len()];
    let mut chromas = vec![[0.0f32; 12]; parts.len()];
    for moment in backing.iter().flat_map(|b| &b.moments) {
        let part = part_at(moment.secs);
        lasting[part] += 1;
        chromas[part].iter_mut().zip(&moment.chroma).for_each(|(sum, c)| *sum += c);
    }
    let of_root = |root: u8| parts.iter().zip(&lasting).filter(|((_, r), _)| *r == root).map(|(_, n)| n).sum::<usize>();
    let main = parts.iter().map(|(_, root)| *root).max_by_key(|root| of_root(*root)).unwrap_or(0);
    let up = |part: usize| parts[part].1 as i32 - main as i32;
    let from_melody = melody.and_then(|m| {
        let mut level = m.clone();
        for i in 0..level.midi.len() {
            if level.midi[i] > 0.0 {
                level.midi[i] -= up(part_at(m.time(i))) as f32;
            }
        }
        crate::pitch_classes(&level, tuning)
    });
    if let Some(weight) = &from_melody {
        hear(weight, 0.6);
    }
    if let Some(backing) = backing {
        let mut chroma = [0.0f32; 12];
        for (part, heard) in chromas.iter().enumerate() {
            chroma.iter_mut().zip(turned(heard, -up(part))).for_each(|(sum, c)| *sum += c);
        }
        let chroma = if backing.moments.is_empty() { backing.chroma } else { shares(chroma) };
        if says(&chroma) > 0.0 {
            hear(&chroma, says(&chroma));
        }
    }
    let grid = |root: i32| {
        let keys: Vec<(f64, Scale)> = (0..parts.len()).map(|p| (parts[p].0, Scale { root: (root + up(p)).rem_euclid(12) as u8, kind: ScaleKind::Major })).collect();
        Grid::leaning(&keys, tuning)
    };
    let secs: f64 = sung.iter().map(|n| n.end_secs - n.start_secs).sum();
    let notes: Vec<Sung> = if secs >= 3.0 { sung.iter().map(Sung::from).collect() } else { Vec::new() };
    let mut costs = [Cost::default(); 12];
    if from_melody.is_none() && !notes.is_empty() {
        for root in 0..12 {
            costs[root] = suits(&notes, &grid(root as i32), REACH);
            points[root] -= TAKE_COUNTS * costs[root].all / notes.len() as f32;
        }
    }
    let heard = known;
    if !heard && notes.is_empty() {
        return None;
    }
    let root = (0..12).max_by(|a, b| points[*a].total_cmp(&points[*b])).unwrap_or(0);
    // Does the take suit another key, as it is, clearly better than the
    // song's with any offset? A fifth away the two differ in one note, which
    // says more about the hearing than about the singer. A semitone away the
    // singer is out of tune, rather than in another key.
    let own = (heard && from_melody.is_none() && notes.len() >= OWN_NOTES).then(|| {
        (-4..=6).filter(|by| ![0, 1, -1, 5].contains(by)).map(|by| (suits(&notes, &grid(root as i32 + by), OWN_REACH).misfit, by)).min_by(|a, b| a.0.total_cmp(&b.0))
    }).flatten().filter(|(cost, by)| cost + match by { -4 => OWN_BELOW, 4 | 6 => OWN_CLEARER, _ => OWN_CLEAR } < costs[root].misfit).map(|(_, by)| by);
    let kind = |major: i32| match minor[root] > 0.0 {
        true => Scale { root: (major + 9).rem_euclid(12) as u8, kind: ScaleKind::Minor },
        false => Scale { root: major.rem_euclid(12) as u8, kind: ScaleKind::Major },
    };
    Some(Key { scale: kind(root as i32), tuning, sections: (0..parts.len()).map(|p| (parts[p].0, kind(root as i32 + up(p)))).collect(), own, heard })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 22_050;

    /// Chords (MIDI notes), each two seconds, `tuning` semitones sharp.
    fn chords(chords: &[&[f32]], tuning: f32) -> Vec<f32> {
        let mut out = Vec::new();
        for chord in chords {
            for i in 0..RATE as usize * 2 {
                let t = i as f32 / RATE as f32;
                out.push(chord.iter().map(|m| {
                    let turn = std::f32::consts::TAU * (midi_to_hz(m + tuning) * t % 1.0);
                    0.1 * (turn.sin() + 0.4 * (2.0 * turn).sin() + 0.2 * (3.0 * turn).sin())
                }).sum());
            }
        }
        out
    }

    #[test]
    fn the_accompaniment_gives_the_key_and_its_tuning() {
        // I IV V I in E flat, tuned 30 cents sharp.
        let x = chords(&[&[39.0, 63.0, 67.0, 70.0], &[44.0, 63.0, 68.0, 72.0], &[46.0, 62.0, 65.0, 70.0], &[39.0, 63.0, 67.0, 70.0]], 0.3);
        let heard = Tonality::of(&x, RATE).unwrap();
        assert!((heard.tuning - 0.3).abs() < 0.05 && heard.agreement > 0.6, "{heard:?}");
        let key = estimate_key(None, Some(&heard), &[]).unwrap();
        assert_eq!(key.scale, Scale { root: 3, kind: ScaleKind::Major });
        // Two semitones up with the karaoke key change; nearly a quarter
        // tone more and the tuning wraps to the next semitone.
        assert_eq!(estimate_key(None, Some(&heard.shifted(2.0)), &[]).unwrap().scale.root, 5);
        let wrapped = heard.shifted(0.4);
        assert!((wrapped.tuning + 0.3).abs() < 0.05);
        assert_eq!(estimate_key(None, Some(&wrapped), &[]).unwrap().scale.root, 4);
        assert!(Tonality::of(&vec![0.0; RATE as usize * 4], RATE).is_none());
        // One note held throughout is no key, though it has a tuning.
        let drone = Tonality::of(&chords(&[&[43.0], &[43.0]], -0.2), RATE).unwrap();
        assert!(estimate_key(None, Some(&drone), &[]).is_none() && (drone.trusted_tuning() + 0.2).abs() < 0.05, "{drone:?}");
    }

    #[test]
    fn a_take_half_a_semitone_flat_does_not_change_the_key() {
        let x = chords(&[&[48.0, 60.0, 64.0, 67.0], &[41.0, 60.0, 65.0, 69.0], &[43.0, 59.0, 62.0, 67.0]], 0.0);
        let backing = Tonality::of(&x, RATE).unwrap();
        let sung: Vec<Note> = [60.0, 62.0, 64.0, 65.0, 67.0, 69.0, 71.0, 67.0, 64.0, 60.0].iter().enumerate().map(|(i, m)| Note {
            start_secs: i as f64 * 0.5, end_secs: i as f64 * 0.5 + 0.45, sung: m - 0.55, placed: m - 0.55, edited: false, glide_ms: None, drift: 0.0,
            heard_start_secs: 0.0, heard_end_secs: 0.0,
        }).collect();
        assert_eq!(estimate_key(None, Some(&backing), &sung).unwrap().scale.root, 0);
        // On its own the take could as well be the key below: either way its
        // notes are given one key they all fit.
        let alone = estimate_key(None, None, &sung).unwrap().scale;
        assert!([0, 9, 11, 8].contains(&alone.root), "{alone:?}");
        assert!(estimate_key(None, None, &sung[..3]).is_none());
    }

    fn notes(tune: &[f32], at: f64, by: f32) -> Vec<Note> {
        tune.iter().enumerate().map(|(i, m)| Note {
            start_secs: at + i as f64 * 0.5, end_secs: at + i as f64 * 0.5 + 0.45, sung: m + by, placed: m + by, edited: false, glide_ms: None, drift: 0.0,
            heard_start_secs: 0.0, heard_end_secs: 0.0,
        }).collect()
    }

    const CHORUS: [&[f32]; 4] = [&[48.0, 60.0, 64.0, 67.0], &[41.0, 60.0, 65.0, 69.0], &[43.0, 59.0, 62.0, 67.0], &[48.0, 60.0, 64.0, 67.0]];

    #[test]
    fn a_last_chorus_in_another_key_is_heard_as_one() {
        for up in [1.0, 2.0, 3.0] {
            let higher: Vec<Vec<f32>> = CHORUS.iter().map(|c| c.iter().map(|m| m + up).collect()).collect();
            let song: Vec<&[f32]> = CHORUS.iter().chain(&CHORUS).copied().chain(higher.iter().chain(&higher).map(Vec::as_slice)).collect();
            let key = estimate_key(None, Tonality::of(&chords(&song, 0.0), RATE).as_ref(), &[]).unwrap();
            assert_eq!((key.at(2.0).root, key.at(14.0).root, key.at(20.0).root), (0, 0, up as u8), "{up}: {key:?}");
            assert!(key.sections.len() == 2 && (key.sections[1].0 - 16.0).abs() < 2.1 && key.heard, "{up}: {key:?}");
        }
        // One key throughout is one section.
        let song: Vec<&[f32]> = CHORUS.iter().chain(&CHORUS).chain(&CHORUS).copied().collect();
        assert_eq!(estimate_key(None, Tonality::of(&chords(&song, 0.0), RATE).as_ref(), &[]).unwrap().sections.len(), 1);
    }

    #[test]
    fn a_take_in_a_key_of_its_own_is_known_from_one_out_of_tune() {
        let tune = [60.0, 62.0, 64.0, 65.0, 67.0, 69.0, 71.0, 72.0, 71.0, 67.0, 69.0, 65.0, 64.0, 62.0, 59.0, 60.0, 65.0, 64.0, 71.0, 72.0];
        let song: Vec<&[f32]> = CHORUS.iter().chain(&CHORUS).copied().collect();
        let backing = Tonality::of(&chords(&song, 0.0), RATE);
        for (by, own) in [(0.0, None), (-0.8, None), (0.9, None), (-2.0, Some(-2)), (3.0, Some(3)), (15.0, Some(3))] {
            let key = estimate_key(None, backing.as_ref(), &notes(&tune, 0.0, by)).unwrap();
            assert_eq!((key.scale.root, key.own), (0, own), "{by}");
        }
        // Four semitones below is all but a semitone sharp: one note of the
        // key tells them apart, and it is not sung often.
        let few = [60.0, 62.0, 64.0, 65.0, 67.0, 69.0, 67.0, 65.0, 64.0, 62.0, 60.0, 71.0, 72.0, 69.0, 65.0, 64.0, 62.0, 60.0];
        for (by, own) in [(0.0, None), (0.9, None), (1.1, None), (-0.9, None), (-4.0, Some(-4))] {
            assert_eq!(estimate_key(None, backing.as_ref(), &notes(&few, 0.0, by)).unwrap().own, own, "{by}");
        }
        let key = estimate_key(None, backing.as_ref(), &notes(&tune, 0.0, 3.0)).unwrap();
        assert_eq!(key.transposed(3).at(1.0).root, 3);
        assert!(!estimate_key(None, None, &notes(&tune, 0.0, 0.0)).unwrap().heard);
    }
}
