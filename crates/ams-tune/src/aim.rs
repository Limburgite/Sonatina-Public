//! Which note was meant, when there is no original singer to follow.
//!
//! One note alone cannot tell: 60 cents under D is nearer to C sharp. But
//! people who sing out of tune mostly do it in one direction: half a
//! semitone flat throughout, or sinking slowly through a line. So the notes
//! are decided together. For every note the singer's own offset at that
//! moment is guessed along with the note, and the guesses are chosen that
//! explain the whole take best (dynamic programming): the notes lie on the
//! grid once the offset is taken out, notes outside the key are unlikely,
//! the offset changes slowly, and no offset is likelier than a large one.
//!
//! What this cannot do: errors that differ from note to note by more than
//! half a semitone stay undecidable, and a take in another key altogether
//! looks right to itself. Only the original singer tells those.

use crate::{Note, Scale};

/// The furthest a singer is believed to be off throughout, in semitones.
/// Further, other keys fit as well as the right one.
pub(crate) const REACH: f32 = 1.5;

/// Offsets are tried this far apart.
const STEP: f32 = 0.1;
/// How far notes may lie from the grid around the singer's offset: tried in
/// turn, from a steady singer to one whose errors are all over the place,
/// for whom single notes say little about the offset.
const SPREADS: [f32; 4] = [0.15, 0.25, 0.4, 0.6];
/// A bigger spread explains anything, so it has to pay for it.
const SPREAD_COST: f32 = 0.6;
/// A note is never worse than this: one wrong note must not move the rest.
const WRONG_NOTE: f32 = 3.0;
/// The offset moves about this much from one note to the next.
const WANDER: f32 = 0.05;
/// After a pause it may start anew at this cost: who had sunk may well begin
/// the next line in tune again.
const NEW_START: f32 = 4.0;
const PAUSE_SECS: f64 = 0.3;
/// But nobody begins a line by more than this further off than the last.
const FURTHER: f32 = 0.7;
/// Offsets are about this large.
const USUAL: f32 = 1.5;
/// Cost of a note outside a key that was only estimated: enough to decide a
/// doubtful one, not enough to move one that was clearly sung.
const OUTSIDE: f32 = 2.0;
/// The most it costs once the take has been heard out, and how many notes
/// of it the key counts as much as.
const OUTSIDE_MOST: f32 = 3.0;
const KEY_COUNTS: f32 = 50.0;
/// How likely a note is anywhere at all, next to those.
const ANYWHERE: f32 = 0.002;
/// Where the search for that begins: with a fairly exact singer.
const EXACT: f32 = 0.4;
/// Nobody is taken to be more exact than this when a note is placed.
const LOOSE: f32 = 0.32;
/// Out of the question.
const NEVER: f32 = 1e6;

/// The notes a voice may be put on.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Grid {
    /// Semitones the whole grid is above A = 440 Hz.
    pub tuning: f32,
    /// The keys, each from its time on; the first also holds before.
    keys: Vec<Costs>,
    /// The key only helps to tell how far off the singer is; then every
    /// note goes to the nearest semitone.
    free: bool,
}

/// One key of a grid.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
struct Costs {
    from: f64,
    root: u8,
    /// What it costs to end on each semitone above the root.
    cost: [f32; 12],
}

impl Costs {
    /// What note `n` costs.
    fn of(&self, n: i32) -> f32 {
        self.cost[(n - self.root as i32).rem_euclid(12) as usize]
    }
}

impl Grid {
    /// Every semitone.
    pub fn chromatic(tuning: f32) -> Grid {
        Grid { tuning, keys: vec![Costs { from: 0.0, root: 0, cost: [0.0; 12] }], free: false }
    }

    /// The notes of these keys, each from its time on, and no others.
    pub fn only(keys: &[(f64, Scale)], tuning: f32) -> Grid {
        Grid::with(keys, tuning, NEVER)
    }

    /// Every semitone, those of the key preferred.
    pub fn leaning(keys: &[(f64, Scale)], tuning: f32) -> Grid {
        Grid::with(keys, tuning, OUTSIDE)
    }

    fn with(keys: &[(f64, Scale)], tuning: f32, outside: f32) -> Grid {
        let cost = |scale: &Scale| std::array::from_fn(|up| if scale.contains(scale.root as i32 + up as i32) { 0.0 } else { outside });
        Grid { tuning, keys: keys.iter().map(|(from, scale)| Costs { from: *from, root: scale.root, cost: cost(scale) }).collect(), free: false }
    }

    /// Put notes on any semitone, whatever this key says of them.
    pub fn freely(self) -> Grid {
        Grid { free: true, ..self }
    }

    /// The same with every time moved by `secs` (onto another timeline).
    pub fn moved_by(mut self, secs: f64) -> Grid {
        self.keys.iter_mut().for_each(|key| key.from += secs);
        self
    }

    /// The note for one voice at `midi`, its offset taken out already, with
    /// nothing else to go by.
    pub(crate) fn note_at(&self, secs: f64, midi: f32) -> f32 {
        self.place(self.at(secs), midi, SPREADS[1])
    }

    /// The key at `secs`.
    fn at(&self, secs: f64) -> &Costs {
        self.keys.iter().rev().find(|key| key.from <= secs).unwrap_or(&self.keys[0])
    }

    /// The same with the notes outside the key as likely as this singer
    /// makes them: a tune full of accidentals is no tune full of mistakes.
    /// `sung` is where the notes lie, the singer's offset taken out, with
    /// their weights, and `spread` how exactly they seem to be hit. Each
    /// counts for the semitones it could be, those again say how likely each
    /// is and how exactly it was hit, and so on (expectation and
    /// maximisation). Also how exactly they were hit in the end.
    fn as_used(&self, sung: &[(&Costs, f32, f32)], mut spread: f32) -> (Grid, f32) {
        let costs = self.keys[0].cost;
        if costs.iter().any(|c| *c >= NEVER) || costs.iter().all(|c| *c == 0.0) || sung.is_empty() {
            return (self.clone(), spread);
        }
        let expected = shares(costs.map(|c| (-c).exp()));
        let all: f32 = sung.iter().map(|(_, _, weight)| weight).sum();
        let mut share = expected;
        // Begun with an exact singer: accidentals look like large mistakes.
        spread = spread.min(EXACT);
        for _ in 0..12 {
            let mut count = expected.map(|e| e * KEY_COUNTS);
            let mut away = 0.0;
            for (key, x, weight) in sung {
                let centre = x.round() as i32;
                let could: [(usize, f32, f32); 5] = std::array::from_fn(|i| {
                    let n = centre - 2 + i as i32;
                    let (up, d) = ((n - key.root as i32).rem_euclid(12) as usize, x - n as f32);
                    (up, d * d, share[up] * (-d * d / (2.0 * spread * spread)).exp() / spread)
                });
                let sum = could.iter().map(|c| c.2).sum::<f32>() + ANYWHERE;
                for (up, d, c) in could {
                    count[up] += weight * c / sum;
                    away += weight * d * c / sum;
                }
            }
            share = shares(count);
            spread = (away / all).sqrt().clamp(SPREADS[0], SPREADS[SPREADS.len() - 1]);
        }
        let inside: Vec<usize> = (0..12).filter(|up| costs[*up] == 0.0).collect();
        let usual = inside.iter().map(|up| share[*up]).sum::<f32>() / inside.len().max(1) as f32;
        let cost = std::array::from_fn(|up| if inside.contains(&up) { 0.0 } else { (usual / share[up].max(1e-6)).ln().clamp(0.0, OUTSIDE_MOST) });
        (Grid { keys: self.keys.iter().map(|key| Costs { cost, ..*key }).collect(), ..self.clone() }, spread.max(LOOSE))
    }

    /// What is wrong with a voice at `midi`, on the best note for it.
    fn doubt(&self, key: &Costs, midi: f32, spread: f32) -> f32 {
        let x = midi - self.tuning;
        let centre = x.round() as i32;
        (centre - 4..=centre + 4)
            .map(|n| {
                let away = x - n as f32;
                (away * away / (2.0 * spread * spread)).min(WRONG_NOTE) + key.of(n)
            })
            .fold(f32::INFINITY, f32::min)
    }

    /// The note a voice at `midi` is on, its own offset taken out. Between
    /// two semitones the key decides, the more the less exactly this singer
    /// hits them; who is clearly on one stays there.
    fn place(&self, key: &Costs, midi: f32, spread: f32) -> f32 {
        let x = midi - self.tuning;
        let low = x.floor() as i32;
        let reach = if key.cost.iter().any(|c| *c >= NEVER) { 4 } else { 0 };
        let price = |n: &i32| {
            let away = x - *n as f32;
            away * away / (2.0 * spread * spread) + if self.free { 0.0 } else { key.of(*n) }
        };
        let note = (low - reach..=low + 1 + reach).min_by(|a, b| price(a).total_cmp(&price(b))).unwrap_or(low);
        note as f32 + self.tuning
    }
}

/// One note as sung.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sung {
    pub start: f64,
    pub end: f64,
    pub midi: f32,
}

impl Sung {
    fn middle(&self) -> f64 {
        (self.start + self.end) / 2.0
    }
}

impl From<&Note> for Sung {
    fn from(note: &Note) -> Sung {
        Sung { start: note.start_secs, end: note.end_secs, midi: note.sung }
    }
}

/// Where a note goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Aim {
    pub midi: f32,
    /// How far off the singer is there in general, in semitones (+ sharp).
    pub offset: f32,
}

/// What a whole take costs on a grid: the lower, the better it suits.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cost {
    pub all: f32,
    /// Without what the offsets themselves cost: how well the notes lie on
    /// the grid once they are taken out.
    pub misfit: f32,
}

/// Decide `notes` together. `reach` is the largest offset considered. With
/// `known` what the singer is off as a whole is taken out already, and the
/// notes are nearly where they were meant from the start.
pub(crate) fn aim(notes: &[Sung], grid: &Grid, reach: f32, known: bool) -> Vec<Aim> {
    let used = |offsets: &[f32], spread: f32| {
        let sung: Vec<(&Costs, f32, f32)> = notes.iter().zip(offsets).map(|(note, off)| (grid.at(note.middle()), note.midi - off - grid.tuning, weight(note))).collect();
        grid.as_used(&sung, spread)
    };
    // Which notes the singer uses can only be told once the offset is known,
    // and with every note allowed there would be no telling the offset.
    let song = if known { used(&vec![0.0; notes.len()], SPREADS[1]).0 } else { grid.clone() };
    let (offsets, spread, _) = offsets(notes, &song, reach);
    let (song, spread) = used(&offsets, spread);
    notes.iter().zip(offsets).map(|(note, offset)| Aim { midi: song.place(song.at(note.middle()), note.midi - offset, spread), offset }).collect()
}

/// How well `notes` suit a grid with the singer's offset that suits it best.
pub(crate) fn suits(notes: &[Sung], grid: &Grid, reach: f32) -> Cost {
    offsets(notes, grid, reach).2
}

/// How far off the singer is at each note, how exactly they hit them
/// otherwise, and what it all costs.
fn offsets(notes: &[Sung], grid: &Grid, reach: f32) -> (Vec<f32>, f32, Cost) {
    // On a grid that is the same in every direction an offset of a whole
    // semitone cannot be told from none.
    let same_everywhere = grid.keys.iter().all(|key| key.cost.iter().all(|c| *c == key.cost[0]));
    let reach = if same_everywhere { reach.min(0.5) } else { reach }.max(0.0);
    let half = (reach / STEP + 1e-3).floor() as i32;
    let offsets: Vec<f32> = (-half..=half).map(|i| i as f32 * STEP).collect();
    let costs: Vec<&Costs> = notes.iter().map(|n| grid.at(n.middle())).collect();
    SPREADS
        .iter()
        .map(|spread| {
            let (offsets, cost) = with_spread(notes, grid, &costs, &offsets, *spread);
            (offsets, *spread, cost)
        })
        .min_by(|a, b| a.2.all.total_cmp(&b.2.all))
        .unwrap_or_default()
}

fn with_spread(notes: &[Sung], grid: &Grid, costs: &[&Costs], offsets: &[f32], spread: f32) -> (Vec<f32>, Cost) {
    if notes.is_empty() {
        return Default::default();
    }
    let width = offsets.len();
    let mut from: Vec<u16> = Vec::with_capacity(notes.len() * width);
    let mut total = vec![0.0f32; width];
    for (i, note) in notes.iter().enumerate() {
        let weight = weight(note);
        let paused = i == 0 || note.start - notes[i - 1].end > PAUSE_SECS;
        let before = std::mem::replace(&mut total, vec![0.0; width]);
        for (j, offset) in offsets.iter().enumerate() {
            let (best, came) = if i == 0 {
                (0.0, j)
            } else {
                before
                    .iter()
                    .enumerate()
                    .map(|(k, b)| {
                        let move_ = (offset - offsets[k]).powi(2) / (2.0 * WANDER * WANDER);
                        let afresh = paused && offset.abs() <= offsets[k].abs() + FURTHER;
                        (b + if afresh { move_.min(NEW_START) } else { move_ }, k)
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .unwrap_or((0.0, j))
            };
            from.push(came as u16);
            total[j] = best + weight * (grid.doubt(costs[i], note.midi - offset, spread) + SPREAD_COST * (spread / SPREADS[0]).ln() + unusual(*offset));
        }
    }
    let (mut j, cost) = total.iter().copied().enumerate().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or((0, 0.0));
    let mut found = vec![0.0; notes.len()];
    for i in (0..notes.len()).rev() {
        found[i] = offsets[j];
        j = from[i * width + j] as usize;
    }
    let unusual: f32 = notes.iter().zip(&found).map(|(note, offset)| weight(note) * unusual(*offset)).sum();
    (found, Cost { all: cost, misfit: cost - unusual })
}

fn shares(count: [f32; 12]) -> [f32; 12] {
    let all: f32 = count.iter().sum();
    count.map(|c| c / all)
}

/// A long note says more, up to a point.
fn weight(note: &Sung) -> f32 {
    ((note.end - note.start) / 0.25).clamp(0.1, 1.6) as f32
}

/// What an offset costs.
fn unusual(offset: f32) -> f32 {
    offset * offset / (2.0 * USUAL * USUAL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScaleKind;

    /// A tune in C major with a line break in the middle.
    const TUNE: [f32; 16] = [60.0, 62.0, 64.0, 65.0, 67.0, 69.0, 67.0, 64.0, 65.0, 71.0, 72.0, 69.0, 67.0, 65.0, 62.0, 60.0];

    fn sing(off: impl Fn(usize) -> f32) -> Vec<Sung> {
        TUNE.iter().enumerate().map(|(i, m)| {
            let start = i as f64 * 0.4 + if i >= 8 { 0.8 } else { 0.0 };
            Sung { start, end: start + 0.38, midi: m + off(i) }
        }).collect()
    }

    fn right(aims: &[Aim]) -> usize {
        aims.iter().zip(TUNE).filter(|(a, m)| (a.midi - m).abs() < 0.01).count()
    }

    const C: [(f64, Scale); 1] = [(0.0, Scale { root: 0, kind: ScaleKind::Major })];

    #[test]
    fn a_take_flat_or_sharp_throughout_is_put_back_as_a_whole() {
        for cents in [-120.0, -80.0, -50.0, 0.0, 30.0, 60.0, 90.0, 120.0] {
            for grid in [Grid::only(&C, 0.0), Grid::leaning(&C, 0.0)] {
                let aims = aim(&sing(|_| cents / 100.0), &grid, REACH, false);
                assert_eq!(right(&aims), 16, "{cents} cents: {aims:?}");
            }
        }
        // The same in a song tuned a quarter tone low.
        let aims = aim(&sing(|_| -0.25 - 0.8), &Grid::only(&C, -0.25), REACH, false);
        assert!(aims.iter().zip(TUNE).all(|(a, m)| (a.midi - (m - 0.25)).abs() < 0.01), "{aims:?}");
    }

    #[test]
    fn a_line_that_sinks_is_followed_down_and_the_next_begins_afresh() {
        let sinking = sing(|i| -0.17 * (i % 8) as f32);
        let aims = aim(&sinking, &Grid::only(&C, 0.0), REACH, false);
        assert!(right(&aims) >= 15, "{aims:?}");
        let nearest = sinking.iter().zip(TUNE).filter(|(s, m)| C[0].1.nearest(s.midi) == *m).count();
        assert!(nearest <= 12, "each on its own: {nearest}");
    }

    #[test]
    fn single_mistakes_do_not_move_the_others() {
        let aims = aim(&sing(|i| if i % 5 == 3 { 0.9 } else { 0.05 }), &Grid::leaning(&C, 0.0), REACH, false);
        assert!(TUNE.iter().enumerate().filter(|(i, _)| i % 5 != 3).all(|(i, m)| aims[i].midi == *m), "{aims:?}");
        // One clearly sung note outside an estimated key stays; in a key
        // that was asked for it does not.
        let mut notes = sing(|_| 0.0);
        notes[5].midi = 66.0;
        assert_eq!(aim(&notes, &Grid::leaning(&C, 0.0), REACH, false)[5].midi, 66.0);
        assert_ne!(aim(&notes, &Grid::only(&C, 0.0), REACH, false)[5].midi, 66.0);
    }

    #[test]
    fn without_a_key_the_intervals_stay_right() {
        // 55 cents flat: a semitone low or not cannot be told, but all the
        // notes go the same way.
        let wavering = [0.0, 0.08, -0.07, 0.05, -0.09, 0.03];
        let aims = aim(&sing(|i| -0.52 + wavering[i % 6]), &Grid::chromatic(0.0), REACH, false);
        let by: Vec<f32> = aims.iter().zip(TUNE).map(|(a, m)| a.midi - m).collect();
        assert!(by.iter().all(|b| *b == by[0]), "{by:?}");
    }

    /// A sung accidental is a note, not a mistake: it stays, also in a take
    /// that is flat throughout.
    #[test]
    fn accidentals_stay_where_they_were_sung() {
        let tune = [60.0, 63.0, 64.0, 66.0, 67.0, 68.0, 67.0, 64.0, 65.0, 71.0, 72.0, 70.0, 69.0, 65.0, 61.0, 60.0];
        for off in [0.0, -0.4, 0.4, -0.7] {
            let sung: Vec<Sung> = sing(|i| off - TUNE[i] + tune[i] + if i % 2 == 0 { 0.06 } else { -0.06 });
            let aims = aim(&sung, &Grid::leaning(&C, 0.0), REACH, false);
            let kept = aims.iter().zip(tune).filter(|(a, t)| (a.midi - t).abs() < 0.01).count();
            assert!(kept >= 15, "{off}: {kept} of 16");
        }
    }

    /// With the key only telling the offset, a flat singer's notes still go
    /// to the nearest semitone from where they would be in tune.
    #[test]
    fn a_free_grid_takes_out_the_offset_and_nothing_else() {
        let sung = sing(|i| -0.8 + if i == 4 { -1.0 } else { 0.0 });
        let aims = aim(&sung, &Grid::leaning(&C, 0.0).freely(), REACH, false);
        assert_eq!(right(&aims), 15, "{aims:?}");
        assert!((aims[4].midi - 66.0).abs() < 0.01, "{:?}", aims[4]);
        // The plain chromatic grid cannot tell this offset from its mirror.
        assert!(right(&aim(&sung, &Grid::chromatic(0.0), REACH, false)) < 3);
    }

    /// A last chorus a semitone up is not out of tune, and mistakes in it
    /// are put right in its own key.
    #[test]
    fn a_section_in_another_key_keeps_it() {
        let d_flat = Scale { root: 1, kind: ScaleKind::Major };
        let keys = [C[0], (3.6, d_flat)];
        let up = |i: usize| if i >= 8 { 1.0 } else { 0.0 };
        let slip = |i: usize| [0.1, -0.2, 0.05, 0.3, -0.1][i % 5];
        for grid in [Grid::only(&keys, 0.0), Grid::leaning(&keys, 0.0)] {
            let aims = aim(&sing(|i| up(i) + slip(i)), &grid, REACH, false);
            assert!(aims.iter().enumerate().all(|(i, a)| (a.midi - TUNE[i] - up(i)).abs() < 0.01), "{aims:?}");
        }
        // On a timeline that begins with the second section.
        let later = Grid::only(&keys, 0.0).moved_by(-3.6);
        assert_eq!(later.note_at(0.1, 61.2), 61.0);
        assert_eq!(Grid::only(&keys, 0.0).note_at(0.1, 61.2), 62.0);
    }

    /// A tune full of accidentals, sung a quarter of a semitone off here and
    /// there: they are part of the tune.
    #[test]
    fn many_accidentals_sung_inexactly_stay_too() {
        let tune = [60.0, 63.0, 64.0, 66.0, 67.0, 68.0, 67.0, 64.0, 65.0, 71.0, 72.0, 70.0, 69.0, 65.0, 61.0, 60.0];
        let sung: Vec<Sung> = (0..64).map(|i| {
            let start = i as f64 * 0.4 + (i / 8) as f64 * 0.8;
            Sung { start, end: start + 0.38, midi: tune[i % 16] + [0.2, -0.24, 0.1, 0.25, -0.18, -0.05, 0.22][i % 7] }
        }).collect();
        let aims = aim(&sung, &Grid::leaning(&C, 0.0), REACH, false);
        let kept = aims.iter().enumerate().filter(|(i, a)| (a.midi - tune[i % 16]).abs() < 0.01).count();
        assert!(kept >= 62, "{kept} of 64: {aims:?}");
    }
}
