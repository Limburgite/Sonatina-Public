//! Giving lyric lines that have no times a place in the song: estimated
//! from where the melody's phrases fall, or tapped along with the music and
//! then moved onto the start of the singing nearby.
//!
//! The estimate only knows the melody of the original vocal and how many
//! syllables each line has. It gets lines right that start after a rest;
//! it can be wrong where one line runs straight into the next, so the
//! editor always lets the user check and correct.

use ams_dsp::PitchTrack;

/// Singing is split into stretches wherever it rests at least this long.
const UNIT_GAP_SECS: f64 = 0.03;
/// Voiced runs shorter than this are pitch-tracker noise, not singing.
const MIN_RUN_SECS: f64 = 0.06;
/// A line is shown this much before its first sung note: the consonant
/// before the vowel has no pitch, so the melody starts a little late.
pub const LEAD_SECS: f64 = 0.05;
/// A line gets an end of its own (and players blank the text after it)
/// only when this much silence follows it before the next line.
const INTERLUDE_SECS: f64 = 2.0;

/// Stretches of singing in the melody, `(start, end)` in song seconds,
/// split wherever it rests at least `min_gap` seconds.
pub fn stretches(melody: &PitchTrack, min_gap: f64) -> Vec<(f64, f64)> {
    if melody.hop_secs <= 0.0 || melody.midi.is_empty() {
        return Vec::new();
    }
    let track = melody.cleaned(MIN_RUN_SECS);
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut last = 0usize;
    for (i, m) in track.midi.iter().enumerate() {
        if *m <= 0.0 {
            continue;
        }
        match start {
            None => start = Some(i),
            Some(s) if (i - last - 1) as f64 * track.hop_secs >= min_gap => {
                out.push((track.time(s), track.time(last + 1)));
                start = Some(i);
            }
            Some(_) => {}
        }
        last = i;
    }
    if let Some(s) = start {
        out.push((track.time(s), track.time(last + 1)));
    }
    out
}

fn is_vowel(c: char) -> bool {
    "aeiouyáéíóúàèìòùâêîôûäëïöüÿãõåæøœāēīōūǎěǐǒǔ".contains(c)
}

/// Kana that join the one before into a single beat.
fn is_small_kana(c: char) -> bool {
    "ぁぃぅぇぉゃゅょゎァィゥェォャュョヮ".contains(c)
}

/// One character, one sung beat: Chinese characters, kana, Hangul syllables.
fn is_beat_char(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FFFF // CJK ideographs
        | 0x3041..=0x309F | 0x30A1..=0x30FA | 0x30FC // kana, the long mark
        | 0xAC00..=0xD7A3) // Hangul syllables
        && !is_small_kana(c)
}

/// About how many syllables a line has, which is about how long it takes
/// to sing. Chinese, Japanese and Korean count one per character (small
/// kana join the one before); other scripts count groups of vowels per
/// word, with a final silent "e" dropped.
pub fn syllables(text: &str) -> f32 {
    let mut count = 0usize;
    let mut groups = 0usize;
    let mut prev_vowel = false;
    let mut word = String::new();
    let flush = |groups: &mut usize, word: &mut String, count: &mut usize| {
        if !word.is_empty() {
            let mut g = *groups;
            if g > 1 && word.ends_with('e') && !word.ends_with("le") && !word.ends_with("ee") {
                g -= 1;
            }
            *count += g.max(1);
        }
        *groups = 0;
        word.clear();
    };
    for c in text.chars().flat_map(char::to_lowercase) {
        if is_small_kana(c) {
            continue;
        }
        if is_beat_char(c) {
            flush(&mut groups, &mut word, &mut count);
            count += 1;
            prev_vowel = false;
        } else if c.is_alphabetic() || c == '\'' || c == '’' {
            if is_vowel(c) {
                if !prev_vowel {
                    groups += 1;
                }
                prev_vowel = true;
            } else {
                prev_vowel = false;
            }
            if c.is_alphabetic() {
                word.push(c);
            }
        } else if c.is_numeric() {
            flush(&mut groups, &mut word, &mut count);
            count += 1;
            prev_vowel = false;
        } else {
            flush(&mut groups, &mut word, &mut count);
            prev_vowel = false;
        }
    }
    flush(&mut groups, &mut word, &mut count);
    count.max(1) as f32
}

/// A boundary between lines is likely where the singing rests long.
fn boundary_cost(gap: f64) -> f64 {
    (1.0 + 0.6 / gap.max(0.005)).ln()
}

/// A long rest inside one line is unlikely.
fn inside_cost(gap: f64) -> f64 {
    1.2 * (1.0 + gap / 0.6).ln()
}

/// Leaving a stretch of singing out of every line (an ad-lib, a backing
/// vocal, noise in the separated vocal).
fn skip_cost(secs: f64) -> f64 {
    0.5 + 0.6 * secs
}

const NO_GAP: f64 = 10.0;
const ENDING_WEIGHT: f64 = 0.8;
/// How much a line sung faster or slower than the song's pace counts:
/// lines differ by about a third either way.
const LENGTH_WEIGHT: f64 = 5.0;
/// No line is sung over more than this many stretches or seconds.
const MAX_STRETCHES: usize = 60;
const MAX_LINE_SECS: f64 = 25.0;

/// Split stretches until there are at least `n` of them: the longest one
/// in half each time. Used when lines run into each other without a rest.
fn split_to(mut units: Vec<(f64, f64)>, n: usize) -> Vec<(f64, f64)> {
    while units.len() < n && !units.is_empty() {
        let (i, _) = units.iter().enumerate().max_by(|a, b| (a.1 .1 - a.1 .0).total_cmp(&(b.1 .1 - b.1 .0))).unwrap();
        let (s, e) = units[i];
        if e - s < 0.1 {
            break;
        }
        let mid = (s + e) / 2.0;
        units[i] = (s, mid - 0.005);
        units.insert(i + 1, (mid + 0.005, e));
    }
    units
}

/// The best way to sing `weights` (one per line, in syllables) over
/// `units`, in order: which stretch each line starts on, and the cost.
/// With `first_on_first`, line 0 must start on stretch 0. `pace` is the
/// seconds per syllable expected.
fn partition(units: &[(f64, f64)], weights: &[f32], first_on_first: bool, pace: f64) -> Option<(f64, Vec<usize>)> {
    let (u, n) = (units.len(), weights.len());
    if n == 0 || u < n {
        return None;
    }
    let gap_before: Vec<f64> = (0..u).map(|j| if j == 0 { NO_GAP } else { units[j].0 - units[j - 1].1 }).collect();
    let gap_after: Vec<f64> = (0..u).map(|j| if j + 1 == u { NO_GAP } else { units[j + 1].0 - units[j].1 }).collect();
    // inside[k] = cost of the rests before stretches 1..k.
    let mut inside = vec![0.0; u + 1];
    for k in 1..u {
        inside[k + 1] = inside[k] + inside_cost(gap_before[k]);
    }
    // Lines tend to end on a held note: a short last note counts against
    // a line ending there.
    let short_ending = |j: usize| ENDING_WEIGHT * (1.0 - (units[j].1 - units[j].0) / (1.6 * pace)).clamp(0.0, 1.0);
    let group = |line: usize, a: usize, b: usize| -> f64 {
        let secs = (units[b - 1].1 - units[a].0).max(0.1);
        let expected = (weights[line] as f64 * pace).max(0.1);
        LENGTH_WEIGHT * (secs / expected).ln().powi(2)
            + 0.5 * boundary_cost(gap_before[a])
            + 0.5 * boundary_cost(gap_after[b - 1])
            + (inside[b] - inside[a + 1])
            + short_ending(b - 1)
    };
    const INF: f64 = f64::INFINITY;
    // cost[i][j]: the first i lines sung over the first j stretches.
    let mut cost = vec![vec![INF; u + 1]; n + 1];
    // How (i, j) was reached: None = stretch j-1 left out, Some(a) = line
    // i-1 sung over stretches a..j.
    let mut came: Vec<Vec<Option<usize>>> = vec![vec![None; u + 1]; n + 1];
    cost[0][0] = 0.0;
    for i in 0..=n {
        for j in 0..=u {
            if i > 0 && j > 0 {
                let mut best = cost[i][j];
                let mut from = came[i][j];
                for a in (j.saturating_sub(MAX_STRETCHES)..j).rev() {
                    if units[j - 1].1 - units[a].0 > MAX_LINE_SECS {
                        break;
                    }
                    let before = cost[i - 1][a];
                    if before < INF {
                        let c = before + group(i - 1, a, j);
                        if c < best {
                            best = c;
                            from = Some(a);
                        }
                    }
                }
                cost[i][j] = best;
                came[i][j] = from;
            }
            // Leave stretch j out (never before a line that must come first).
            if j < u && cost[i][j] < INF && !(first_on_first && i == 0) {
                let c = cost[i][j] + skip_cost(units[j].1 - units[j].0);
                if c < cost[i][j + 1] {
                    cost[i][j + 1] = c;
                    came[i][j + 1] = None;
                }
            }
        }
    }
    if cost[n][u] == INF {
        return None;
    }
    let mut starts = vec![0; n];
    let (mut i, mut j) = (n, u);
    while i > 0 {
        match came[i][j] {
            Some(a) => {
                starts[i - 1] = a;
                i -= 1;
                j = a;
            }
            None => j -= 1,
        }
    }
    Some((cost[n][u], starts))
}

/// Starts for lines `weights` over the stretches, trying a few paces
/// around `pace`. `None` when there is no singing to go on.
fn place_run(units: Vec<(f64, f64)>, weights: &[f32], first_on_first: bool, pace: f64) -> Option<Vec<f64>> {
    let units = split_to(units, weights.len());
    [0.6, 0.75, 0.9, 1.05, 1.25, 1.5]
        .iter()
        .filter_map(|k| partition(&units, weights, first_on_first, pace * k))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, starts)| starts.iter().map(|&a| units[a].0).collect())
}

/// Lines spread over `from..to` by their syllables, for when there is no
/// singing there to place them on.
fn spread(weights: &[f32], from: f64, to: f64) -> Vec<f64> {
    let total: f32 = weights.iter().sum();
    let mut at = 0.0;
    weights
        .iter()
        .map(|w| {
            let t = from + (to - from) * (at / total.max(1.0)) as f64;
            at += w;
            t
        })
        .collect()
}

/// Start times for every line. `texts` are the lines in order; where
/// `fixed[i]` is set that line keeps its time and the others are placed
/// around it. `duration` is the song's length. Returns `None` when the
/// melody has no singing to place lines on.
pub fn place_lines(texts: &[&str], fixed: &[Option<f64>], melody: &PitchTrack, duration: f64) -> Option<Vec<f64>> {
    let units = stretches(melody, UNIT_GAP_SECS);
    if units.is_empty() || texts.is_empty() {
        return None;
    }
    let weights: Vec<f32> = texts.iter().map(|t| syllables(t)).collect();
    // Seconds per syllable over the whole song.
    let sung: f64 = units.iter().map(|(s, e)| e - s).sum();
    let pace = (sung / weights.iter().sum::<f32>().max(1.0) as f64).clamp(0.12, 1.5);
    let anchors: Vec<usize> = (0..texts.len()).filter(|i| fixed.get(*i).copied().flatten().is_some()).collect();
    let time = |i: usize| fixed[i].unwrap();
    let mut starts: Vec<Option<f64>> = (0..texts.len()).map(|i| fixed.get(i).copied().flatten()).collect();
    // Runs of lines without a time: (first line, past the last line).
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < texts.len() {
        if starts[i].is_some() {
            i += 1;
            continue;
        }
        let first = i;
        while i < texts.len() && starts[i].is_none() {
            i += 1;
        }
        runs.push((first, i));
    }
    for (first, past) in runs {
        let before = first.checked_sub(1).filter(|b| anchors.contains(b));
        let window_end = if past < texts.len() { time(past) - 0.1 } else { duration.max(units.last().unwrap().1) + 1.0 };
        let window_start = before.map_or(0.0, |b| time(b) - 0.3);
        let inside: Vec<(f64, f64)> = units.iter().copied().filter(|(s, _)| *s >= window_start && *s < window_end).collect();
        // With a fixed line before, it takes part: it is sung over the
        // first stretches of the window, and the run follows it.
        let (lines, with_before) = match before {
            Some(b) => ((b..past).collect::<Vec<_>>(), true),
            None => ((first..past).collect(), false),
        };
        let line_weights: Vec<f32> = lines.iter().map(|l| weights[*l]).collect();
        let placed = if inside.is_empty() { None } else { place_run(inside, &line_weights, with_before, pace) };
        let placed = placed.map(|p| p.into_iter().map(|t| t - LEAD_SECS).collect()).unwrap_or_else(|| {
            let from = before.map_or(window_start.max(0.0), |b| time(b));
            spread(&line_weights, from, window_end.min(duration.max(from + 1.0)))
        });
        for (line, t) in lines.iter().zip(placed) {
            if starts[*line].is_none() {
                starts[*line] = Some(t.max(0.0));
            }
        }
    }
    // Keep the order, a little apart.
    let mut out: Vec<f64> = starts.into_iter().map(|s| s.unwrap_or(0.0)).collect();
    for i in 1..out.len() {
        if out[i] < out[i - 1] + 0.05 {
            out[i] = out[i - 1] + 0.05;
        }
    }
    Some(out)
}

/// A time tapped along with the music moved onto the start of singing
/// nearby: taps tend to come a little late, so a start up to 0.45 s
/// before the tap (or 0.2 s after it) is taken. Unchanged when there is
/// none.
pub fn snap_tap(secs: f64, melody: &PitchTrack) -> f64 {
    stretches(melody, UNIT_GAP_SECS)
        .iter()
        .map(|(s, _)| *s)
        .filter(|s| *s >= secs - 0.45 && *s <= secs + 0.2)
        .min_by(|a, b| (a - (secs - 0.1)).abs().total_cmp(&(b - (secs - 0.1)).abs()))
        .map_or(secs, |s| (s - LEAD_SECS).max(0.0))
}

/// Where each line ends: only lines followed by an interlude (or the last
/// line) get an end of their own, just after their singing stops; the
/// rest last until the next line, so players do not blank the text
/// between two lines.
pub fn line_ends(starts: &[f64], melody: &PitchTrack, duration: f64) -> Vec<Option<f64>> {
    let units = stretches(melody, UNIT_GAP_SECS);
    (0..starts.len())
        .map(|i| {
            let next = starts.get(i + 1).copied().unwrap_or(duration.max(starts[i] + 0.5));
            let sung_until = units.iter().filter(|(s, _)| *s >= starts[i] - 0.3 && *s < next - 0.02).map(|(_, e)| *e).fold(None, |a: Option<f64>, e| Some(a.map_or(e, |a| a.max(e))));
            let end = sung_until.map_or(starts[i] + 4.0, |e| e + 0.3).min(next);
            let last = i + 1 == starts.len();
            (last || next - end >= INTERLUDE_SECS).then_some(end.max(starts[i] + 0.2))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syllables_by_script() {
        assert_eq!(syllables("把晚风折成一只纸船"), 9.0);
        assert_eq!(syllables("こんにちは"), 5.0);
        assert_eq!(syllables("きょうも"), 3.0, "ょ joins き");
        assert_eq!(syllables("사랑해요"), 4.0);
        assert_eq!(syllables("hello world"), 3.0);
        assert_eq!(syllables("time to fly"), 3.0, "final silent e");
        assert_eq!(syllables("I don't know"), 3.0);
        assert_eq!(syllables("（啊）……"), 1.0);
        assert_eq!(syllables(""), 1.0);
        // The silent-e rule is English: one short for Spanish, close enough
        // for an estimate of length.
        assert_eq!(syllables("Bésame mucho"), 4.0);
    }

    fn track(voiced: &[(f64, f64)], secs: f64) -> PitchTrack {
        let n = (secs / 0.01) as usize;
        let mut t = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, midi: vec![0.0; n], confidence: vec![1.0; n] };
        for (s, e) in voiced {
            let (a, b) = ((s / 0.01).round() as usize, ((e / 0.01).round() as usize).min(n));
            t.midi[a..b].fill(62.0);
        }
        t
    }

    #[test]
    fn stretches_split_at_rests() {
        let melody = track(&[(1.0, 2.0), (2.05, 3.0), (3.5, 4.0), (6.0, 6.03)], 8.0);
        let got = stretches(&melody, 0.12);
        assert_eq!(got.len(), 2, "a 50 ms gap does not split, a 30 ms blip is noise: {got:?}");
        assert!((got[0].0 - 1.0).abs() < 0.011 && (got[0].1 - 3.0).abs() < 0.011);
        assert!(stretches(&PitchTrack::default(), 0.12).is_empty());
    }

    #[test]
    fn taps_move_onto_the_singing() {
        let melody = track(&[(10.0, 12.0), (12.5, 14.0)], 20.0);
        // A late tap goes back to where the line starts.
        assert!((snap_tap(10.25, &melody) - (10.0 - LEAD_SECS)).abs() < 0.011);
        // An early one forward.
        assert!((snap_tap(12.35, &melody) - (12.5 - LEAD_SECS)).abs() < 0.011);
        // Nothing nearby: kept.
        assert_eq!(snap_tap(16.0, &melody), 16.0);
    }

    #[test]
    fn ends_only_before_interludes() {
        let melody = track(&[(1.0, 3.0), (3.4, 5.0), (12.0, 14.0)], 20.0);
        let ends = line_ends(&[0.95, 3.35, 11.95], &melody, 20.0);
        assert_eq!(ends[0], None, "the next line follows straight on");
        assert!((ends[1].unwrap() - 5.3).abs() < 0.02, "{ends:?}");
        assert!((ends[2].unwrap() - 14.3).abs() < 0.02);
    }

    /// A small random number generator, so the songs are the same each run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn range(&mut self, a: f64, b: f64) -> f64 {
            a + (b - a) * self.next()
        }
    }

    /// A made-up song: lines of random length sung at an uneven pace with
    /// held notes and breaths inside lines, rests of varying length
    /// between them, an intro, an interlude, and sometimes noise or an
    /// ad-lib nobody wrote down. With `tight`, a third of the lines run
    /// straight on from the one before (under 0.15 s apart) and breaths
    /// inside lines are longer. Returns the texts, where each line truly
    /// starts, the melody and the length.
    fn song(rng: &mut Rng, tight: bool) -> (Vec<String>, Vec<f64>, PitchTrack, f64) {
        let lines = 8 + (rng.next() * 22.0) as usize;
        let mut voiced = Vec::new();
        let mut texts = Vec::new();
        let mut starts = Vec::new();
        let mut t = rng.range(4.0, 15.0);
        let interlude = (rng.next() * lines as f64) as usize;
        let beat = rng.range(0.22, 0.4); // this song's pace
        for line in 0..lines {
            let syllables = 4 + (rng.next() * 10.0) as usize;
            texts.push("啦".repeat(syllables));
            starts.push(t);
            for s in 0..syllables {
                let held = if s + 1 == syllables { rng.range(1.0, 3.0) } else if rng.next() < 0.12 { rng.range(1.5, 2.5) } else { 1.0 };
                let secs = beat * held * rng.range(0.7, 1.3);
                voiced.push((t, t + secs - 0.03));
                t += secs;
                if rng.next() < 0.15 {
                    t += rng.range(0.1, if tight { 0.6 } else { 0.35 }); // a breath inside the line
                }
            }
            t += if tight && rng.next() < 0.33 { rng.range(0.0, 0.12) } else { rng.range(0.35, 2.5) };
            if line == interlude {
                t += rng.range(8.0, 15.0);
                if rng.next() < 0.3 {
                    voiced.push((t - 4.0, t - 2.5)); // an ad-lib in the interlude
                }
            }
        }
        if rng.next() < 0.5 {
            voiced.push((1.0, 1.2)); // noise in the intro
        }
        let duration = t + 6.0;
        (texts, starts, track(&voiced, duration), duration)
    }

    /// Share of lines placed within 0.3 s of where they start, over 200
    /// made-up songs (printed with `--nocapture`).
    fn accuracy(tight: bool) -> f64 {
        let mut rng = Rng(0x5eed_1234_abcd);
        let (mut total, mut close, mut near) = (0usize, 0usize, 0usize);
        let mut errors = Vec::new();
        for _ in 0..200 {
            let (texts, truth, melody, duration) = song(&mut rng, tight);
            let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
            let placed = place_lines(&refs, &vec![None; texts.len()], &melody, duration).unwrap();
            for (p, t) in placed.iter().zip(&truth) {
                let error = (p + LEAD_SECS - t).abs();
                total += 1;
                close += (error <= 0.3) as usize;
                near += (error <= 1.0) as usize;
                errors.push(error);
            }
        }
        errors.sort_by(f64::total_cmp);
        let share = |n: usize| n as f64 / total as f64 * 100.0;
        eprintln!(
            "{} {total} lines: {:.1}% within 0.3 s, {:.1}% within 1 s, median error {:.2} s, 90th percentile {:.2} s",
            if tight { "lines running on:" } else { "rests between lines:" },
            share(close),
            share(near),
            errors[total / 2],
            errors[total * 9 / 10]
        );
        share(close)
    }

    #[test]
    fn placing_lines_on_made_up_songs() {
        assert!(accuracy(false) >= 95.0);
        assert!(accuracy(true) >= 70.0);
    }

    #[test]
    fn fixed_lines_stay_and_the_rest_fit_around_them() {
        let mut rng = Rng(0x0dd_ba11);
        let (texts, truth, melody, duration) = song(&mut rng, false);
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        // Every third line tapped (exactly), the others placed.
        let fixed: Vec<Option<f64>> = truth.iter().enumerate().map(|(i, t)| (i % 3 == 0).then_some(t - LEAD_SECS)).collect();
        let placed = place_lines(&refs, &fixed, &melody, duration).unwrap();
        for (i, f) in fixed.iter().enumerate() {
            if let Some(f) = f {
                assert_eq!(placed[i], *f);
            }
        }
        let close = placed.iter().zip(&truth).filter(|(p, t)| (*p + LEAD_SECS - *t).abs() <= 0.3).count();
        assert!(close * 10 >= texts.len() * 8, "{close} of {} within 0.3 s", texts.len());
        assert!(placed.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn no_singing_no_placing() {
        assert_eq!(place_lines(&["a"], &[None], &PitchTrack::default(), 10.0), None);
    }
}
