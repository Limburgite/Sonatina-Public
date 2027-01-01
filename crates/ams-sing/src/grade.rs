//! Letter grades (SSS, SS, S, A, B, C) for a sung line or a whole take,
//! from the 0..100 score.
//!
//! The floors follow what the score is made of (see `score.rs`: pitch is
//! half of it, with full credit within 25 cents falling to none at 150;
//! timing 18 %, full credit within 60 ms falling to none at 350 ms;
//! stability, breath and completeness the rest):
//!
//! * **SSS, 95 and up**: nothing measurably wrong; at most one small slip
//!   (a line sung whole and in tune but some 100 ms late is about 96).
//! * **SS, 90**: one clear flaw, such as coming in about 200 ms late (91)
//!   with everything else right.
//! * **S, 80**: a good line. The line list already shows scores from 80 in
//!   the normal colour; S is the same boundary. Coming in 350 ms late or
//!   more with every note right lands here (82).
//! * **A, 70**: sung, mostly right, with a real fault: the whole line a
//!   semitone off earns 40% pitch credit and scores about 70.
//! * **B, 55**: large parts missed or out of tune, e.g. only half the line
//!   sung (about 60-65). 55 is where the line list turns from amber to red.
//! * **C, below 55**: mostly wrong notes (three semitones off scores about
//!   50), hardly sung, or not following the melody: one note hummed through
//!   the song scores about 25.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Grade {
    C,
    B,
    A,
    S,
    Ss,
    Sss,
}

/// The lowest score of each grade, best first.
pub const GRADE_FLOORS: [(Grade, f32); 5] = [(Grade::Sss, 95.0), (Grade::Ss, 90.0), (Grade::S, 80.0), (Grade::A, 70.0), (Grade::B, 55.0)];

impl Grade {
    /// The grade of a 0..100 score. Scores are compared after rounding to
    /// a whole number the way they are shown (`{:.0}` rounds a half to the
    /// even neighbour: 94.5 shows as 94): a line shown as 95 is SSS, one
    /// shown as 94 is not.
    pub fn of(score: f32) -> Grade {
        let shown = score.round_ties_even();
        GRADE_FLOORS.iter().find(|(_, floor)| shown >= *floor).map_or(Grade::C, |(grade, _)| *grade)
    }

    /// The letters, the same in every language.
    pub fn label(self) -> &'static str {
        match self {
            Grade::Sss => "SSS",
            Grade::Ss => "SS",
            Grade::S => "S",
            Grade::A => "A",
            Grade::B => "B",
            Grade::C => "C",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::score::{score_take, ScoreOptions};
    use ams_dsp::PitchTrack;

    #[test]
    fn floors() {
        let cases = [(100.0, Grade::Sss), (95.0, Grade::Sss), (94.6, Grade::Sss), (94.4, Grade::Ss), (90.0, Grade::Ss), (89.9, Grade::Ss), (89.4, Grade::S), (80.0, Grade::S), (79.0, Grade::A), (70.0, Grade::A), (69.0, Grade::B), (55.0, Grade::B), (54.4, Grade::C), (0.0, Grade::C)];
        for (score, grade) in cases {
            assert_eq!(Grade::of(score), grade, "{score}");
        }
        assert!(Grade::Sss > Grade::Ss && Grade::S > Grade::A && Grade::B > Grade::C);
        // The grade always goes with the number shown, halves included.
        assert_eq!(Grade::of(94.5), Grade::Ss);
        assert_eq!(Grade::of(54.5), Grade::C);
        assert_eq!(Grade::of(95.5), Grade::Sss);
        for tenths in 0..=1000 {
            let score = tenths as f32 / 10.0;
            let shown: f32 = format!("{score:.0}").parse().unwrap();
            assert_eq!(Grade::of(score), Grade::of(shown), "{score} shown as {shown}");
        }
        assert_eq!(Grade::Ss.label(), "SS");
    }

    /// One phrase: a 4-second line of 1-second notes, on a 10 ms grid.
    fn line() -> PitchTrack {
        let mut midi = vec![0.0; 50];
        for n in [60.0, 62.0, 64.0, 65.0] {
            midi.extend(vec![n; 100]);
        }
        midi.extend(vec![0.0; 50]);
        PitchTrack { hop_secs: 0.01, offset_secs: 0.0, confidence: vec![1.0; midi.len()], midi }
    }

    fn grade(reference: &PitchTrack, sung: &PitchTrack) -> (f32, Grade) {
        let score = score_take(reference, sung, None, ScoreOptions::default()).lines[0].score.unwrap();
        (score, Grade::of(score))
    }

    fn changed(track: &PitchTrack, f: impl Fn(usize, f32) -> f32) -> PitchTrack {
        let mut t = track.clone();
        t.midi = track.midi.iter().enumerate().map(|(i, m)| if *m > 0.0 { f(i, *m) } else { 0.0 }).collect();
        t
    }

    fn late(track: &PitchTrack, frames: usize) -> PitchTrack {
        let mut t = track.clone();
        let mut midi = vec![0.0; frames];
        midi.extend_from_slice(&track.midi[..track.midi.len() - frames]);
        t.midi = midi;
        t
    }

    /// The examples the floors were chosen by, measured.
    #[test]
    fn typical_lines_get_the_grades_the_floors_promise() {
        let reference = line();
        assert_eq!(grade(&reference, &reference).1, Grade::Sss);
        assert_eq!(grade(&reference, &late(&reference, 10)).1, Grade::Sss, "100 ms late");
        assert_eq!(grade(&reference, &late(&reference, 20)).1, Grade::Ss, "200 ms late");
        let (score, g) = grade(&reference, &late(&reference, 36));
        assert!(g == Grade::S, "360 ms late: {score}");
        let (score, g) = grade(&reference, &changed(&reference, |_, m| m + 1.0));
        assert!(g == Grade::A, "a semitone sharp: {score}");
        let (score, g) = grade(&reference, &changed(&reference, |i, m| if i < 250 { m } else { 0.0 }));
        assert!(g == Grade::B, "half sung: {score}");
        let (score, g) = grade(&reference, &changed(&reference, |_, m| m + 2.0));
        assert!(g == Grade::C, "two semitones off: {score}");
        assert_eq!(grade(&reference, &changed(&reference, |_, _| 0.0)).1, Grade::C);
    }
}
