//! The shape of the pitch line inside a note and between notes: taking
//! the slow drift out of a note while its vibrato and its attack stay, and
//! the glide from one note into the next.
//!
//! Everything here works on pitch lines (a MIDI number per analysis frame,
//! 0 where unvoiced), not on sound.

/// Width (standard deviation) of the Gaussian that tells drift from
/// vibrato. At 100 ms it passes slow wander almost whole (95 % of a 0.5 Hz
/// drift) and lets through under 5 % of vibrato at 4 Hz and above; sung
/// vibrato lies between about 4.5 and 7 Hz.
pub const DRIFT_SMOOTH_SECS: f64 = 0.1;
/// The start of a sung stretch (the scoop into the note) is left as it was
/// for this long, and the end (the release) for [`RELEASE_SECS`]; drift
/// correction fades in and out over [`FADE_SECS`] in between.
pub const ATTACK_SECS: f64 = 0.08;
pub const RELEASE_SECS: f64 = 0.05;
pub const FADE_SECS: f64 = 0.06;
/// The longest glide from one note into the next.
pub const MAX_GLIDE_SECS: f64 = 0.3;

/// The way through a glide, for `x` from 0 (it leaves the first note) to 1
/// (it arrives on the second): a raised cosine, so it sets off and settles
/// without a kink. Outside 0..1 it stays at the ends.
pub fn glide_curve(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    0.5 - 0.5 * (std::f32::consts::PI * x).cos()
}

/// The slow line of a pitch line: a Gaussian average over its voiced
/// frames only. Unvoiced frames stay 0.
pub fn slow_line(pitch: &[f32], hop_secs: f64) -> Vec<f32> {
    let sigma = (DRIFT_SMOOTH_SECS / hop_secs) as f32;
    let reach = (3.0 * sigma).ceil() as usize;
    let weights: Vec<f32> = (0..=reach).map(|d| (-(d as f32).powi(2) / (2.0 * sigma * sigma)).exp()).collect();
    (0..pitch.len())
        .map(|k| {
            if pitch[k] <= 0.0 {
                return 0.0;
            }
            let (mut sum, mut total) = (0.0f32, 0.0f32);
            for j in k.saturating_sub(reach)..(k + reach + 1).min(pitch.len()) {
                if pitch[j] > 0.0 {
                    let w = weights[k.abs_diff(j)];
                    sum += w * pitch[j];
                    total += w;
                }
            }
            sum / total
        })
        .collect()
}

/// How much drift correction applies at each frame: none in the attack and
/// the release of each sung stretch, all of it between, with raised-cosine
/// fades. A stretch too short for both never gets all of it.
pub fn drift_envelope(pitch: &[f32], hop_secs: f64) -> Vec<f32> {
    let fade = |secs: f64| glide_curve((secs / FADE_SECS) as f32);
    let mut envelope = vec![0.0f32; pitch.len()];
    let mut i = 0;
    while i < pitch.len() {
        if pitch[i] <= 0.0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < pitch.len() && pitch[i] > 0.0 {
            i += 1;
        }
        for (k, e) in envelope.iter_mut().enumerate().take(i).skip(start) {
            let after_attack = (k - start) as f64 * hop_secs - ATTACK_SECS;
            let before_release = (i - 1 - k) as f64 * hop_secs - RELEASE_SECS;
            *e = fade(after_attack).min(fade(before_release));
        }
    }
    envelope
}

/// The middle of a note's slow line: its median where drift correction
/// applies, or over all of it when no frame is clear of the attack and
/// release.
fn middle(slow: &[f32], envelope: &[f32]) -> Option<f32> {
    let mut values: Vec<f32> = slow.iter().zip(envelope).filter(|(s, e)| **s > 0.0 && **e >= 0.5).map(|(s, _)| *s).collect();
    if values.is_empty() {
        values = slow.iter().copied().filter(|s| *s > 0.0).collect();
    }
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    Some(values[values.len() / 2])
}

/// The shift (semitones per frame) that takes `amount` (0 to 1) of the
/// slow wander out of one note's pitch line: its slow line is pulled
/// towards its middle, so the note sits level where it sat on average.
/// Vibrato and anything else faster than about 1 Hz stays, and so do the
/// attack and the release.
pub fn drift_shift(pitch: &[f32], hop_secs: f64, amount: f32) -> Vec<f32> {
    let amount = amount.clamp(0.0, 1.0);
    let mut shift = vec![0.0f32; pitch.len()];
    if amount <= 0.0 {
        return shift;
    }
    let slow = slow_line(pitch, hop_secs);
    let envelope = drift_envelope(pitch, hop_secs);
    let Some(centre) = middle(&slow, &envelope) else { return shift };
    for k in 0..pitch.len() {
        if pitch[k] > 0.0 {
            shift[k] = -amount * envelope[k] * (slow[k] - centre);
        }
    }
    shift
}

/// How far a note's slow line strays from its middle where drift
/// correction would apply: the largest distance, in semitones.
pub fn wander(pitch: &[f32], hop_secs: f64) -> f32 {
    let slow = slow_line(pitch, hop_secs);
    let envelope = drift_envelope(pitch, hop_secs);
    let Some(centre) = middle(&slow, &envelope) else { return 0.0 };
    slow.iter().zip(&envelope).filter(|(s, e)| **s > 0.0 && **e >= 0.5).map(|(s, _)| (s - centre).abs()).fold(0.0, f32::max)
}

/// How the pitch gets from one note into the next.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Glide {
    /// As sung: the singer's own movement from the one note to the other,
    /// fitted between where the two are put now. `keep` (0 to 1) is how much
    /// of it stays (it follows the note's vibrato setting: flattening the
    /// movement within notes flattens this too); the rest is a glide `secs`
    /// long. With no movement to follow (the notes were sung at the same
    /// pitch) the correction itself glides over `secs`, under the pitch as
    /// sung.
    AsSung { keep: f32, secs: f64 },
    /// A glide exactly this long, whatever was sung; 0 jumps.
    Timed(f64),
}

/// The singer's movement from one note into the next, found on the sung
/// pitch near `boundary` (the first frame of the second note), between the
/// notes' middles `from` and `to`, searching only frames `limits.0` up to
/// (not including) `limits.1`. Returns where it passes halfway (a
/// fractional frame) and how long it takes (seconds), from the time between
/// 20 % and 80 % of the way. `None` when the notes are less than half a
/// semitone apart: there is no movement to follow.
pub fn sung_glide(sung: &[f32], boundary: usize, from: f32, to: f32, limits: (usize, usize), hop_secs: f64) -> Option<(f32, f64)> {
    let delta = to - from;
    let (lo, hi) = (limits.0, limits.1.min(sung.len()));
    if delta.abs() < 0.5 || hi < lo + 2 || boundary <= lo || boundary >= hi {
        return None;
    }
    let way = |k: usize| (sung[k] - from) / delta;
    // Where it passes halfway, nearest the boundary.
    let crossing = |k: usize| (k > lo && k < hi && way(k - 1) < 0.5 && way(k) >= 0.5).then(|| (k - 1) as f32 + (0.5 - way(k - 1)) / (way(k) - way(k - 1)));
    let mid = (0..hi - lo).find_map(|d| crossing(boundary + d).or_else(|| boundary.checked_sub(d).and_then(crossing))).unwrap_or(boundary as f32 - 0.5);
    let m = (mid.floor() as usize).clamp(lo, hi - 2);
    let mut a = m;
    while a > lo && way(a) > 0.2 {
        a -= 1;
    }
    let early = if way(a) <= 0.2 && way(a + 1) > 0.2 { a as f32 + (0.2 - way(a)) / (way(a + 1) - way(a)) } else { a as f32 };
    let mut b = m + 1;
    while b + 1 < hi && way(b) < 0.8 {
        b += 1;
    }
    let late = if way(b) >= 0.8 && way(b - 1) < 0.8 { (b - 1) as f32 + (0.8 - way(b - 1)) / (way(b) - way(b - 1)) } else { b as f32 };
    let secs = ((late - early).max(0.0) as f64 / 0.6 * hop_secs).min(MAX_GLIDE_SECS);
    Some((mid, secs))
}

/// Rewrite the line that will be heard (`out`: the sung pitch plus every
/// correction, per frame) where one note turns into the next. `sung` is
/// the pitch as sung, `boundary` the first frame of the second note,
/// `moved` what [`sung_glide`] found, and the glide may use only frames
/// `limits.0 + 1` up to `limits.1 - 2`: the frames just outside stay as
/// they are, and the glide starts and ends on them, so nothing jumps.
pub fn glide_between(out: &mut [f32], sung: &[f32], boundary: usize, moved: Option<(f32, f64)>, glide: Glide, limits: (usize, usize), hop_secs: f64) {
    let (mid, sung_secs) = moved.unwrap_or((boundary as f32 - 0.5, 0.0));
    let secs = match glide {
        Glide::AsSung { secs, .. } | Glide::Timed(secs) => secs.clamp(0.0, MAX_GLIDE_SECS),
    };
    let frames = (secs / hop_secs) as f32;
    // The frames that may change, and the two around them it runs between.
    let (lowest, highest) = (limits.0 + 1, limits.1.saturating_sub(2).min(out.len().saturating_sub(2)));
    if lowest > highest {
        return;
    }
    let room = (lowest as f32 - 1.0, highest as f32 + 1.0);
    // The glide's own way: centred on `mid`, moved over where there is not
    // room on one side (next to a note left as sung, a short note), cut
    // to the room there is; a jump stays within it too.
    let (mut g0, mut g1) = (mid - frames / 2.0, mid + frames / 2.0);
    if g0 < room.0 {
        (g0, g1) = (room.0, g1 + room.0 - g0);
    }
    if g1 > room.1 {
        (g0, g1) = (g0 - (g1 - room.1), room.1);
    }
    let (g0, g1) = if frames > 0.0 { (g0.max(room.0), g1) } else { (mid.clamp(room.0 + 0.5, room.1 - 0.5), mid.clamp(room.0 + 0.5, room.1 - 0.5)) };
    let timed = |k: usize| if g1 > g0 { glide_curve((k as f32 - g0) / (g1 - g0)) } else if (k as f32) < g0 { 0.0 } else { 1.0 };
    // Wide enough for the glide and for all of the singer's movement.
    let reach = (sung_secs / hop_secs / 2.0) as f32 + if sung_secs > 0.0 { 1.0 } else { 0.0 };
    let first = ((mid - reach).min(g0).floor().max(0.0) as usize).max(lowest);
    let last = ((mid + reach).max(g1).ceil().max(0.0) as usize).min(highest);
    if first == 0 || first > last {
        return;
    }
    let (left, right) = (out[first - 1], out[last + 1]);
    let (sung_left, sung_right) = (sung[first - 1], sung[last + 1]);
    match glide {
        // Nothing sung to follow: glide the correction, keep the voice's
        // own movement (vibrato) on top.
        Glide::AsSung { .. } if moved.is_none() => {
            let (from, to) = (left - sung_left, right - sung_right);
            for k in first..=last {
                out[k] = sung[k] + from + (to - from) * timed(k);
            }
        }
        _ => {
            let keep = match glide {
                Glide::AsSung { keep, .. } => keep.clamp(0.0, 1.0),
                Glide::Timed(_) => 0.0,
            };
            for k in first..=last {
                // How far along the singer was (overshoot kept, within reason).
                let along = if (sung_right - sung_left).abs() > 0.25 { ((sung[k] - sung_left) / (sung_right - sung_left)).clamp(-0.5, 1.5) } else { timed(k) };
                out[k] = left + (right - left) * (keep * along + (1.0 - keep) * timed(k));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const HOP: f64 = 0.01;

    #[test]
    fn the_glide_curve_sets_off_and_settles_smoothly() {
        assert_eq!(glide_curve(0.0), 0.0);
        assert!((glide_curve(1.0) - 1.0).abs() < 1e-6);
        assert!((glide_curve(0.5) - 0.5).abs() < 1e-6);
        assert_eq!((glide_curve(-1.0), glide_curve(2.0)), (0.0, 1.0));
        let mut last = 0.0;
        for i in 1..=100 {
            let x = i as f32 / 100.0;
            let y = glide_curve(x);
            assert!(y >= last, "rises all the way");
            assert!((y + glide_curve(1.0 - x) - 1.0).abs() < 1e-5, "symmetric about the middle");
            last = y;
        }
        // Flat at both ends, steepest in the middle.
        let slope = |x: f32| (glide_curve(x + 0.001) - glide_curve(x)) / 0.001;
        assert!(slope(0.0) < 0.01 && slope(0.999) < 0.01 && (slope(0.5) - std::f32::consts::FRAC_PI_2).abs() < 0.01);
    }

    /// A held note with vibrato that sags: the drift goes, the vibrato and
    /// the attack stay.
    #[test]
    fn drift_correction_keeps_vibrato_and_the_attack() {
        let n = 150;
        let scoop = |t: f32| if t < 0.06 { -0.8 * (1.0 - t / 0.06) } else { 0.0 };
        let vibrato = |t: f32| 0.3 * (TAU * 5.5 * t).sin();
        let drift = |t: f32| -0.4 * t / 1.5;
        let pitch: Vec<f32> = (0..n).map(|k| k as f32 * HOP as f32).map(|t| 60.0 + scoop(t) + vibrato(t) + drift(t)).collect();
        assert!(wander(&pitch, HOP) > 0.12, "sung wander {}", wander(&pitch, HOP));
        let shift = drift_shift(&pitch, HOP, 1.0);
        let out: Vec<f32> = pitch.iter().zip(&shift).map(|(p, s)| p + s).collect();
        // The middle line is level now, away from the attack and the
        // release (which are left as sung, and pull a little at its ends).
        let slow = slow_line(&out, HOP);
        let envelope = drift_envelope(&out, HOP);
        let centre = middle(&slow, &envelope).unwrap();
        assert!((30..=120).all(|k| (slow[k] - centre).abs() < 0.01), "{:?}", (30..=120).map(|k| slow[k] - centre).collect::<Vec<_>>());
        assert!(wander(&out, HOP) < 0.5 * wander(&pitch, HOP), "left {}", wander(&out, HOP));
        // What is left around it is the vibrato, at its full depth.
        let around: Vec<f32> = (0..n).filter(|k| envelope[*k] >= 1.0).map(|k| out[k] - slow[k]).collect();
        let depth = around.iter().copied().fold(f32::MIN, f32::max) - around.iter().copied().fold(f32::MAX, f32::min);
        assert!((depth - 0.6).abs() < 0.06, "vibrato peak to peak {depth}");
        // The attack is untouched, and half-way does half.
        assert!(shift[..8].iter().all(|s| *s == 0.0), "{:?}", &shift[..8]);
        let half = drift_shift(&pitch, HOP, 0.5);
        assert!((0..n).all(|k| (half[k] - shift[k] / 2.0).abs() < 1e-5));
        assert!(drift_shift(&pitch, HOP, 0.0).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn a_steady_note_has_no_drift_to_take_out() {
        let pitch: Vec<f32> = (0..120).map(|k| 62.0 + 0.25 * (TAU * 6.0 * k as f32 * HOP as f32).sin()).collect();
        assert!(wander(&pitch, HOP) < 0.03, "{}", wander(&pitch, HOP));
        assert!(drift_shift(&pitch, HOP, 1.0).iter().all(|s| s.abs() < 0.03));
    }

    /// C4 to D4, the singer sliding over 100 ms, the second note moved up a
    /// minor third by hand.
    fn slide() -> (Vec<f32>, Vec<f32>) {
        let sung: Vec<f32> = (0..100).map(|k| 60.0 + 2.0 * ((k as f32 - 45.0) / 10.0).clamp(0.0, 1.0)).collect();
        let out = sung.iter().enumerate().map(|(k, p)| p + if k >= 50 { 3.0 } else { 0.0 }).collect();
        (sung, out)
    }

    #[test]
    fn the_singers_own_glide_is_found_and_followed() {
        let (sung, mut out) = slide();
        let moved = sung_glide(&sung, 50, 60.0, 62.0, (25, 75), HOP).unwrap();
        assert!((moved.0 - 49.5).abs() < 0.6, "halfway at {}", moved.0);
        assert!((moved.1 - 0.1).abs() < 0.015, "lasts {} s", moved.1);
        glide_between(&mut out, &sung, 50, Some(moved), Glide::AsSung { keep: 1.0, secs: 0.15 }, (25, 75), HOP);
        // The same straight slide, now from C4 to F4.
        for k in 44..=56 {
            let want = 60.0 + 5.0 * ((k as f32 - 45.0) / 10.0).clamp(0.0, 1.0);
            assert!((out[k] - want).abs() < 0.02, "frame {k}: {} against {want}", out[k]);
        }
        assert!(out[..43].iter().all(|p| *p == 60.0) && out[57..].iter().all(|p| *p == 65.0));
        // Sung and put at the same places: nothing changes.
        let (sung, _) = slide();
        let mut same = sung.clone();
        glide_between(&mut same, &sung, 50, Some(moved), Glide::AsSung { keep: 1.0, secs: 0.15 }, (25, 75), HOP);
        assert!(same.iter().zip(&sung).all(|(a, b)| (a - b).abs() < 1e-5));
        // Too close together to have a glide.
        assert!(sung_glide(&[60.0; 40], 20, 60.0, 60.3, (5, 35), HOP).is_none());
    }

    #[test]
    fn a_glide_set_by_hand_has_its_length_and_shape() {
        let (sung, mut out) = slide();
        let moved = sung_glide(&sung, 50, 60.0, 62.0, (25, 75), HOP);
        glide_between(&mut out, &sung, 50, moved, Glide::Timed(0.2), (25, 75), HOP);
        let mid = moved.unwrap().0;
        // Centred on the singer's halfway point, 200 ms long, a raised
        // cosine from C4 to F4.
        for k in 30..70 {
            let want = 60.0 + 5.0 * glide_curve((k as f32 - mid) / 20.0 + 0.5);
            assert!((out[k] - want).abs() < 1e-4, "frame {k}: {} against {want}", out[k]);
        }
        assert!(out.windows(2).all(|w| w[1] >= w[0] - 1e-6), "never turns back");
        // Zero jumps at the halfway point: the singer's slide is gone.
        let (sung, mut out) = slide();
        glide_between(&mut out, &sung, 50, moved, Glide::Timed(0.0), (25, 75), HOP);
        assert!(out[..50].iter().all(|p| *p == 60.0) && out[50..].iter().all(|p| *p == 65.0), "{:?}", &out[40..60]);
    }

    #[test]
    fn a_glide_with_too_little_room_is_cut_to_fit_without_a_step() {
        // 300 ms asked for, 90 ms of room: it runs over all of the room,
        // starting and ending on the frames around it.
        let (sung, mut out) = slide();
        let before = out.clone();
        let moved = sung_glide(&sung, 50, 60.0, 62.0, (25, 75), HOP);
        glide_between(&mut out, &sung, 50, moved, Glide::Timed(0.3), (45, 55), HOP);
        assert!(out[..=45] == before[..=45] && out[54..] == before[54..], "{:?}", &out[40..60]);
        assert!(out[44..=55].windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 1.0), "{:?}", &out[44..56]);
        assert!(out[46] - out[45] < 0.2 && out[54] - out[53] < 0.2, "sets off and settles gently: {:?}", &out[44..56]);
        // All the room on one side (next to a note left as sung): the glide
        // moves over into the other note, still whole.
        let (sung, mut out) = slide();
        let before = out.clone();
        glide_between(&mut out, &sung, 50, moved, Glide::Timed(0.1), (49, 75), HOP);
        assert_eq!(out[..50], before[..50]);
        for k in 49..=60 {
            let want = before[49] + (65.0 - before[49]) * glide_curve((k as f32 - 49.0) / 10.0);
            assert!((out[k] - want).abs() < 1e-4, "frame {k}: {} against {want}", out[k]);
        }
        // A jump with no room before it lands on the first frame there is.
        let mut out = before.clone();
        glide_between(&mut out, &sung, 50, Some((46.0, 0.1)), Glide::Timed(0.0), (49, 75), HOP);
        assert!(out[..50] == before[..50] && out[50] >= before[53] && out[50..].windows(2).all(|w| w[1] >= w[0]), "{:?}", &out[40..60]);
    }

    #[test]
    fn with_nothing_sung_to_follow_the_correction_glides_under_the_vibrato() {
        // One held note split in two; the second half put a tone higher.
        let sung: Vec<f32> = (0..100).map(|k| 60.0 + 0.2 * (TAU * 5.5 * k as f32 * HOP as f32).sin()).collect();
        let mut out: Vec<f32> = sung.iter().enumerate().map(|(k, p)| p + if k >= 50 { 2.0 } else { 0.0 }).collect();
        let moved = sung_glide(&sung, 50, 60.0, 60.0, (25, 75), HOP);
        assert!(moved.is_none());
        glide_between(&mut out, &sung, 50, moved, Glide::AsSung { keep: 1.0, secs: 0.1 }, (25, 75), HOP);
        for k in 25..75 {
            let correction = out[k] - sung[k];
            let want = 2.0 * glide_curve((k as f32 - 49.5) / 10.0 + 0.5);
            assert!((correction - want).abs() < 1e-4, "frame {k}: correction {correction} against {want}");
        }
    }
}
