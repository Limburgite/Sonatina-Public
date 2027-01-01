//! What a line was meant to be: the original's melody, a second voice to
//! it, other notes of the song, or no singing at all.
//!
//! The distance from the melody alone does not tell. A poor singer is a
//! semitone off from note to note and still sings the melody; a good one in
//! thirds is three and four semitones off and right on every note. So each
//! reading is asked how well it explains the notes that were sung, as a
//! likelihood, with errors as large as suit it best:
//! - the melody, the whole line off by one amount: another key, or flat;
//! - a second voice, so many steps of the key from the melody: three
//!   semitones here and four there, as the key has it;
//! - notes of the song's key in any order: right on them, but not the
//!   melody's;
//! - anything at all: speech.
//!
//! Octaves are left out throughout.

use crate::guide::fold;
use crate::key::Key;

/// A note of the take and what the original sings there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pair {
    pub secs: f64,
    pub sung: f32,
    /// With the key change.
    pub guide: f32,
    /// A long note says more, up to a point.
    pub weight: f32,
}

/// How far the notes of one line lie from where they were meant.
const SPREADS: [f32; 5] = [0.15, 0.25, 0.45, 0.75, 1.15];
/// How often a note is somewhere else altogether: seldom, or, with a singer
/// who takes many for others, every third or so.
const ASTRAY: [f32; 2] = [0.06, 0.3];
/// Semitones in an octave: all there is room for.
const ROOM: f32 = 12.0;
/// How often a note of the singer's own is outside the key.
const OUTSIDE: f32 = 0.08;
/// Steps of the key a second voice is above the melody: thirds, fourths,
/// fifths and sixths, up or down.
const VOICES: [i32; 4] = [2, 3, 4, 5];
/// Offsets are tried this far apart.
const STEP: f32 = 0.1;
/// How far one line's offset may be from the take's, and a second voice
/// from the notes it means, in such steps.
const LINE_APART: usize = 3;
const VOICE_OFF: i32 = 7;

/// What notes that are right in the song's key as they are have in favour:
/// it takes about eight of them the same distance from the melody to call
/// that another key.
const RIGHT_AS_SUNG: f32 = 12.0;
/// How much less likely another key than the song's is to the singer.
const OTHER_KEY: f32 = 3.0;
/// Semitones a held note moves in 50 ms at most, and the share of the time
/// it does: 0.6 for most sung lines, 0.4 with slides into every note, 0.13
/// for speech.
const STILL: f32 = 0.25;
const HALF_STILL: f32 = 0.28;

fn bell(away: f32, spread: f32) -> f32 {
    (-away * away / (2.0 * spread * spread)).exp() / (spread * (std::f32::consts::TAU).sqrt())
}

/// `score` with the spread and the share of stray notes that suit it best,
/// and that spread.
fn best(score: impl Fn(f32, f32) -> f32) -> (f32, f32) {
    SPREADS.iter().flat_map(|spread| ASTRAY.map(|astray| (score(*spread, astray), *spread))).fold((f32::NEG_INFINITY, SPREADS[0]), |best, this| if this.0 > best.0 { this } else { best })
}

/// Logarithm of how likely notes `away` from where they were meant are, and
/// how far from there they typically are.
fn on_target(away: &[(f32, f32)], off: f32) -> (f32, f32) {
    best(|spread, astray| away.iter().map(|(d, w)| w * ((1.0 - astray) * bell(fold(d - off), spread) + astray / ROOM).ln()).sum())
}

/// The melody, off by `lean` or a little more or less; also how far single
/// notes are from there.
pub(crate) fn melody(pairs: &[Pair], lean: f32) -> (f32, f32) {
    let away: Vec<(f32, f32)> = pairs.iter().map(|p| (fold(p.sung - p.guide), p.weight)).collect();
    (-5..=5).map(|i| on_target(&away, lean + i as f32 * STEP)).max_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or_default()
}

/// Any note at all.
pub(crate) fn nothing(pairs: &[Pair]) -> f32 {
    pairs.iter().map(|p| p.weight).sum::<f32>() * (1.0 / ROOM).ln()
}

/// Notes of the singer's own, `off` from the key's; from any semitone with
/// no key to go by. Also the offset that suits them best.
pub(crate) fn own(pairs: &[Pair], key: Option<&Key>, off: f32) -> (f32, f32) {
    let tuning = key.map_or(0.0, |key| key.tuning);
    let in_key = |scale: crate::Scale, pc: i32| if scale.contains(pc) { (1.0 - OUTSIDE) / scale.kind.steps().len() as f32 } else { OUTSIDE / (12 - scale.kind.steps().len()) as f32 };
    [0, 1, -1, 2, -2].into_iter().map(|i| {
        let off = off + i as f32 * STEP;
        let heard = best(|spread, astray| pairs.iter().map(|p| {
            let (x, scale) = (p.sung - tuning - off, key.map(|key| key.at(p.secs)));
            let near = x.round() as i32;
            let heard: f32 = (near - 2..=near + 2).map(|n| scale.map_or(1.0 / ROOM, |scale| in_key(scale, n)) * bell(x - n as f32, spread)).sum();
            p.weight * ((1.0 - astray) * heard + astray / ROOM).ln()
        }).sum()).0;
        (heard, off)
    }).fold((f32::NEG_INFINITY, off), |best, this| if this.0 > best.0 { this } else { best })
}

/// The note `steps` of the key above `note`; one between two notes of the
/// key keeps its distance from the nearer.
fn above(note: f32, scale: crate::Scale, tuning: f32, steps: i32) -> f32 {
    let on = scale.nearest(note - tuning) as i32;
    let kinds = scale.kind.steps();
    let at = (on - scale.root as i32).rem_euclid(12);
    let degree = kinds.iter().position(|s| *s as i32 == at).unwrap_or(0) as i32 + steps;
    let up = kinds[degree.rem_euclid(kinds.len() as i32) as usize] as i32 + 12 * degree.div_euclid(kinds.len() as i32) - at;
    note + up as f32
}

/// What lines away from the melody are.
pub(crate) struct Voice {
    /// How much likelier they are the singer's own notes than the melody in
    /// another key.
    pub gain: f32,
    /// How far each of them is from the notes of the song then.
    pub offsets: Vec<f32>,
}

/// Lines away from the melody by more than being out of tune explains: a
/// second voice in the song's key, or notes of the singer's own, `off` from
/// it, or the melody in another key? All of them are asked together:
/// whoever sings in another key is the same distance off in every one.
pub(crate) fn second_voice(lines: &[(&[Pair], f32)], key: &Key, off: f32) -> Voice {
    // The best offset for the take, each line a little apart from it.
    let together = |tables: &[Vec<f32>]| -> (f32, Vec<usize>) {
        let width = tables.first().map_or(0, Vec::len);
        let line = |t: &Vec<f32>, c: usize| {
            (c.saturating_sub(LINE_APART)..(c + LINE_APART + 1).min(width)).map(|i| (t[i], i)).max_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((0.0, c))
        };
        let sum = |c: usize| tables.iter().map(|t| line(t, c).0).sum::<f32>();
        let best = (0..width).map(|c| (sum(c), c)).max_by(|a, b| a.0.total_cmp(&b.0)).unwrap_or((0.0, 0));
        (best.0, tables.iter().map(|t| line(t, best.1).1).collect())
    };
    let table = |away: &[(f32, f32)], around: f32, reach: i32| -> Vec<f32> { (-reach..=reach).map(|i| on_target(away, around + i as f32 * STEP).0).collect() };
    let mut leans: Vec<f32> = lines.iter().map(|l| l.1).collect();
    leans.sort_by(f32::total_cmp);
    let lean = leans.get(leans.len() / 2).copied().unwrap_or(0.0);
    let constant: Vec<Vec<f32>> = lines.iter().map(|(pairs, _)| table(&pairs.iter().map(|p| (fold(p.sung - p.guide), p.weight)).collect::<Vec<_>>(), lean, 12)).collect();
    // A few notes are the same distance from the melody by chance too.
    let ours: Vec<(f32, f32)> = lines.iter().map(|(pairs, _)| own(pairs, Some(key), off)).collect();
    let mut voice = Voice { gain: RIGHT_AS_SUNG + ours.iter().map(|o| o.0).sum::<f32>(), offsets: ours.iter().map(|o| o.1).collect() };
    // In the key of the song, or in the one the singer hears in the melody.
    for (up, steps) in (0..12).flat_map(|up| VOICES.map(|steps| (up, steps))) {
        let key = key.transposed(up);
        let tables: Vec<Vec<f32>> = lines.iter().map(|(pairs, _)| {
            let away: Vec<(f32, f32)> = pairs.iter().map(|p| (fold(p.sung - above(p.guide, key.at(p.secs), key.tuning, steps)), p.weight)).collect();
            table(&away, 0.0, VOICE_OFF)
        }).collect();
        let (heard, offsets) = together(&tables);
        let gain = heard - if up == 0 { 0.0 } else { OTHER_KEY };
        if gain > voice.gain {
            voice = Voice { gain, offsets: offsets.into_iter().map(|i| (i as i32 - VOICE_OFF) as f32 * STEP).collect() };
        }
    }
    voice.gain -= together(&constant).0;
    voice
}

/// How much likelier (natural logarithm) a pitch line is sung than spoken:
/// notes stand still, speech never does. `midi` in frames of `hop` seconds.
pub(crate) fn steady(midi: &[f32], hop: f64) -> f32 {
    let step = (0.05 / hop).round().max(1.0) as usize;
    let moves: Vec<f32> = midi.iter().zip(midi.iter().skip(step)).filter(|(a, b)| **a > 0.0 && **b > 0.0).map(|(a, b)| (a - b).abs()).collect();
    if moves.is_empty() {
        return 0.0;
    }
    let still = moves.iter().filter(|m| **m < STILL).count() as f32 / moves.len() as f32;
    let secs = moves.len() as f64 * hop;
    ((still - HALF_STILL) * 16.0).clamp(-3.0, 0.5) * (secs / 0.6).min(1.0) as f32
}
