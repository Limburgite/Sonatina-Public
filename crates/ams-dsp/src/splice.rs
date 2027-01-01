//! Putting a new performance of one line into a recording (punch-in): the
//! new audio replaces the old between two cut points, and nothing outside
//! them changes. At each cut the two cross over with a short equal-power
//! fade (two takes of a voice are unrelated signals, so equal power keeps
//! the level steady through the fade).
//!
//! The cut points are chosen where both recordings are quietest near the
//! line's boundaries: in the breath before the line and after it, so that
//! no note of either take is cut in half.

/// The frame near `near` (within `before` frames ahead of it and `after`
/// frames past it) where `a`, and `b` when given, are together quietest,
/// measured over blocks of `block` frames. Between equally quiet places the
/// one closest to `near` wins. `b` is indexed like `a`.
pub fn quiet_point(a: &[f32], b: Option<&[f32]>, near: usize, before: usize, after: usize, block: usize) -> usize {
    let block = block.max(1);
    // Mean square of the block centred on `centre`.
    let energy = |x: &[f32], centre: i64| -> f32 {
        let from = (centre - (block / 2) as i64).max(0) as usize;
        x.get(from.min(x.len())..(from + block).min(x.len())).map_or(0.0, |s| s.iter().map(|v| v * v).sum::<f32>() / block as f32)
    };
    let both = |centre: i64| energy(a, centre) + b.map_or(0.0, |b| energy(b, centre));
    let steps = -((before / block) as i64)..=(after / block) as i64;
    let centres = steps.map(|m| near as i64 + m * block as i64).filter(|c| *c >= 0);
    let loudest = centres.clone().map(both).fold(0.0f32, f32::max);
    let mut best = (near, f32::MAX);
    for centre in centres {
        // A tiny preference for the line's own boundary: in silence every
        // block is as quiet as the next.
        let distance = (centre - near as i64).unsigned_abs() as f32 / (before + after).max(1) as f32;
        let cost = both(centre) + (loudest + 1e-9) * 0.02 * distance;
        if cost < best.1 {
            best = (centre as usize, cost);
        }
    }
    best.0
}

/// `old` with frames `from..to` taken from `new`, crossing over in `fade`
/// frames centred on each cut. `new[j]` belongs at frame `j + offset` of
/// `old`. Returns `None` when `new` does not cover the span and its fades,
/// or the span is empty; the result always has the length of `old`.
pub fn splice(old: &[f32], new: &[f32], offset: i64, from: usize, to: usize, fade: usize) -> Option<Vec<f32>> {
    let half = fade / 2;
    let (start, end) = (from.checked_sub(half)?, to + (fade - half));
    if to <= from || end > old.len() || start as i64 - offset < 0 || end as i64 - offset > new.len() as i64 || to - from < fade {
        return None;
    }
    let mut out = old.to_vec();
    let at_new = |i: usize| new[(i as i64 - offset) as usize];
    for (k, i) in (start..end).enumerate() {
        let n = at_new(i);
        out[i] = if i < start + fade {
            let t = (k as f32 + 0.5) / fade as f32 * std::f32::consts::FRAC_PI_2;
            old[i] * t.cos() + n * t.sin()
        } else if i >= end - fade {
            let t = ((i - (end - fade)) as f32 + 0.5) / fade as f32 * std::f32::consts::FRAC_PI_2;
            n * t.cos() + old[i] * t.sin()
        } else {
            n
        };
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_span_changes_and_the_cuts_cross_over() {
        let old: Vec<f32> = (0..10_000).map(|i| (i as f32 * 0.01).sin()).collect();
        // The new take starts 1,000 frames into the old one's timeline.
        let new: Vec<f32> = (0..6_000).map(|i| 0.5 + (i as f32 * 0.003).cos() * 0.1).collect();
        let out = splice(&old, &new, 1_000, 3_000, 5_000, 200).unwrap();
        assert_eq!(out.len(), old.len());
        assert_eq!(out[..2_900], old[..2_900], "before the first fade: untouched");
        assert_eq!(out[5_100..], old[5_100..], "after the second fade: untouched");
        for i in 3_100..4_900 {
            assert_eq!(out[i], new[i - 1_000], "inside: the new take, in its place");
        }
        // The fades: each mixes the two at equal power and runs smoothly.
        for i in 2_900..3_100 {
            let t = ((i - 2_900) as f32 + 0.5) / 200.0 * std::f32::consts::FRAC_PI_2;
            assert!((out[i] - (old[i] * t.cos() + new[i - 1_000] * t.sin())).abs() < 1e-6);
        }
        assert!(out.windows(2).all(|w| (w[1] - w[0]).abs() < 0.05), "no step anywhere");
        // A new take that does not cover the span is refused.
        assert!(splice(&old, &new, 1_000, 3_000, 7_100, 200).is_none());
        assert!(splice(&old, &new, 3_000, 3_000, 5_000, 200).is_none());
        assert!(splice(&old, &new, 1_000, 5_000, 3_000, 200).is_none());
    }

    #[test]
    fn cuts_go_into_the_breath_between_lines() {
        // Two notes with a gap between frames 4,000 and 4,600.
        let take: Vec<f32> = (0..10_000).map(|i| if (4_000..4_600).contains(&i) { 0.001 } else { 0.5 * (i as f32 * 0.05).sin() }).collect();
        let at = quiet_point(&take, None, 4_900, 1_200, 300, 100);
        assert!((4_000..4_600).contains(&at), "cut at {at}");
        // Where both takes are silent the boundary itself is kept.
        let silent = vec![0.0f32; 10_000];
        assert_eq!(quiet_point(&silent, Some(&silent), 5_000, 1_000, 1_000, 100), 5_000);
        // The second take counts too: its gap is elsewhere.
        let other: Vec<f32> = (0..10_000).map(|i| if (5_000..5_400).contains(&i) { 0.0 } else { 0.5 * (i as f32 * 0.07).sin() }).collect();
        let both: Vec<f32> = (0..10_000).map(|i| if (5_000..5_400).contains(&i) || (4_000..4_600).contains(&i) { 0.0 } else { 0.5 }).collect();
        let at = quiet_point(&both, Some(&other), 4_700, 1_000, 1_000, 100);
        assert!((5_000..5_400).contains(&at), "quiet in both: {at}");
    }
}
