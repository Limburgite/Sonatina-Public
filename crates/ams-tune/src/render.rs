//! Making the corrected sound from the plan: the voice is cut into grains,
//! one per glottal cycle, and laid down again at the wanted spacing.
//!
//! The take is made in parts, cut in the pauses between the singing. There
//! the sound passes through sample for sample, so a part starts and ends as
//! it was recorded, whatever is done to its neighbours, and depends on
//! nothing outside it. After a change to one note only its part is made
//! again and the others are taken from the correction before: the result is
//! the same, bit for bit, as making all of it.

use crate::timing::TimeMap;
use crate::{grains, unvoiced, Corrected, Heard, Plan};
use ams_dsp::pitch::midi_to_hz;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A pause this long (frames) can be cut in two: long enough that no cycle
/// on either side reaches the cut.
const PAUSE_FRAMES: usize = 6;
/// Around a cut nothing may be stretched (seconds either side).
const CUT_SECS: f64 = 0.02;
/// Sound looked at before and after a part.
const AROUND_SECS: f64 = 0.05;
/// Corrections smaller than this (semitones) in a part no edit touches are
/// not made: they only measure how finely the pitch is found, and could add
/// up to an audible shift of the waveform.
const NEGLIGIBLE: f32 = 0.005;

/// A stretch of the take that is made on its own.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    /// Where it was sung, in samples.
    from: usize,
    to: usize,
    /// Where that is heard, in samples; does nothing where it was sung.
    map: TimeMap,
    /// Asked for exactly: by a change made by hand or a fixed shift.
    exact: bool,
}

impl Part {
    /// Where it is heard.
    fn heard(&self) -> std::ops::Range<usize> {
        let at = |sung: usize| self.map.heard_at(sung as f64).round().max(0.0) as usize;
        at(self.from)..at(self.to)
    }
}

/// What a corrected take was made from: enough to tell which parts of it
/// another correction of the same take can use again.
#[derive(Clone, Debug)]
pub(crate) struct Made {
    plan: Plan,
    parts: Vec<Part>,
}

/// The parts of the take, cut in the pauses.
fn parts(samples: &[f32], rate: u32, heard: &Heard, plan: &Plan, edited: &[(f64, f64)], all_exact: bool) -> Vec<Part> {
    let map = plan.timing.in_units(rate as f64);
    // Where the voice may go on past a note is not a pause.
    let mut sung: Vec<bool> = heard.track.midi.iter().map(|m| *m > 0.0).collect();
    for (frame, ..) in heard.held(samples, rate, plan.protects) {
        sung[*frame] = true;
    }
    let mut cuts = vec![0usize];
    let mut from = 0;
    while from < sung.len() {
        let to = (from..sung.len()).find(|k| sung[*k] != sung[from]).unwrap_or(sung.len());
        if !sung[from] && to - from >= PAUSE_FRAMES {
            let at = plan.time((from + to) / 2);
            let cut = (at * rate as f64).round() as usize;
            let around = CUT_SECS * rate as f64;
            if cut < samples.len() && cut > cuts[cuts.len() - 1] && map.rigid_offset(cut as f64 - around, cut as f64 + around).is_some() {
                cuts.push(cut);
            }
        }
        from = to;
    }
    cuts.push(samples.len());
    cuts.windows(2)
        .map(|cut| {
            let (from, to) = (cut[0], cut[1]);
            let (start, end) = (from as f64 / rate as f64, to as f64 / rate as f64);
            Part { from, to, map: map.between(from as f64, to as f64), exact: all_exact || edited.iter().any(|(a, b)| *a < end && *b > start) }
        })
        .collect()
}

/// The frames of the plan that count between two samples.
fn frames(plan: &Plan, rate: u32, from: usize, to: usize) -> std::ops::Range<usize> {
    let at = |sample: usize| ((sample as f64 / rate as f64 - plan.offset_secs) / plan.hop_secs).max(0.0);
    let last = plan.midi.len();
    (at(from).floor() as usize).saturating_sub(1).min(last)..(at(to).ceil() as usize + 2).min(last)
}

/// Whether the same sound comes out of `part` in both plans.
fn same(a: &Plan, b: &Plan, rate: u32, part: &Part) -> bool {
    let k = frames(a, rate, part.from, part.to);
    a.midi[k.clone()] == b.midi[k.clone()] && a.shift[k.clone()] == b.shift[k.clone()] && a.formant[k.clone()] == b.formant[k.clone()] && a.gain[k.clone()] == b.gain[k]
}

/// The corrected sound (as long as `samples`) and what it was made from.
/// `before` is an earlier correction of the same take. `edited` are the
/// notes changed by hand, where they were sung.
pub(crate) fn render(samples: &[f32], rate: u32, heard: &Heard, plan: Plan, edited: &[(f64, f64)], all_exact: bool, before: Option<&Corrected>) -> (Vec<f32>, Made) {
    let parts = parts(samples, rate, heard, &plan, edited, all_exact);
    let before = before.filter(|b| b.audio.len() == samples.len()).and_then(|b| b.made.as_ref().map(|made| (&*b.audio, made))).filter(|(_, made)| made.plan.protects == plan.protects);
    let centred = heard.centred.as_deref().unwrap_or(samples);
    let mut audio = samples.to_vec();
    let mut left: Vec<&Part> = Vec::new();
    for part in &parts {
        let again = before.filter(|(_, made)| made.parts.binary_search_by_key(&part.from, |p| p.from).is_ok_and(|i| made.parts[i] == *part) && same(&made.plan, &plan, rate, part));
        match again {
            Some((old, _)) => audio[part.heard()].copy_from_slice(&old[part.heard()]),
            None if untouched(&plan, rate, part) => {}
            None => left.push(part),
        }
    }
    for (part, sound) in left.iter().zip(side_by_side(&left, |part| make(samples, centred, rate, &plan, part))) {
        audio[part.heard()].copy_from_slice(&sound);
    }
    (audio, Made { plan, parts })
}

/// Nothing is moved, recoloured, made louder or retimed in it.
fn untouched(plan: &Plan, rate: u32, part: &Part) -> bool {
    let k = frames(plan, rate, part.from, part.to);
    let least = if part.exact { 1e-4 } else { NEGLIGIBLE };
    part.map.is_identity() && plan.shift[k.clone()].iter().all(|s| s.abs() < least) && plan.formant[k.clone()].iter().all(|f| f.abs() < 1e-4) && plan.gain[k].iter().all(|g| (g - 1.0).abs() < 1e-4)
}

/// `work` for each part, on several processor cores, in order.
fn side_by_side(parts: &[&Part], work: impl Fn(&Part) -> Vec<f32> + Sync) -> Vec<Vec<f32>> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8).min(parts.len());
    if cores < 2 {
        return parts.iter().map(|part| work(part)).collect();
    }
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, Vec<f32>)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..cores)
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    while let Some(part) = parts.get(next.fetch_add(1, Ordering::Relaxed)) {
                        mine.push((part.from, work(part)));
                    }
                    mine
                })
            })
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap_or_else(|e| std::panic::resume_unwind(e))).collect()
    });
    done.sort_by_key(|(from, _)| *from);
    done.into_iter().map(|(_, sound)| sound).collect()
}

/// Analysis marks from sample `from` to `to`: one per glottal cycle where
/// the voice is pitched, every 5 ms elsewhere. Returns positions and
/// whether each is pitched.
pub(crate) fn pitch_marks(samples: &[f32], rate: u32, plan: &Plan, from: usize, to: usize) -> (Vec<usize>, Vec<bool>) {
    let unvoiced_step = ((rate as f64 * 0.005).round() as usize).max(1);
    let period_at = |pos: usize| -> Option<usize> {
        let m = plan.midi.get(plan.frame_at(pos as f64 / rate as f64)).copied().unwrap_or(0.0);
        (m > 0.0).then(|| ((rate as f32 / midi_to_hz(m)).round() as usize).max(2))
    };
    let peak_in = |from: usize, end: usize| -> usize {
        let (from, end) = (from.min(to - 1), end.min(to));
        (from..end.max(from + 1)).max_by(|a, b| samples[*a].total_cmp(&samples[*b])).unwrap_or(from)
    };
    let mut marks = Vec::new();
    let mut pitched = Vec::new();
    let mut pos = from;
    let mut in_voice = false;
    while pos < to {
        match period_at(pos) {
            Some(period) => {
                let mark = if in_voice {
                    // Follow the waveform: what is most like the cycle
                    // before, near where the next one is expected.
                    let quarter = (period / 4).max(1);
                    grains::next_mark(samples, marks[marks.len() - 1], pos.saturating_sub(quarter), pos + quarter + 1, period)
                } else {
                    // First cycle of a sung stretch: its biggest peak.
                    peak_in(pos, pos + period + period / 2)
                };
                let mark = match marks.last() {
                    Some(&last) if mark <= last => last + (period / 2).max(1),
                    _ => mark,
                };
                if mark >= to {
                    break;
                }
                marks.push(mark);
                pitched.push(true);
                in_voice = true;
                pos = mark + period;
            }
            None => {
                let mark = match marks.last() {
                    Some(&last) if pos <= last => last + unvoiced_step,
                    _ => pos,
                };
                if mark >= to {
                    break;
                }
                marks.push(mark);
                pitched.push(false);
                in_voice = false;
                pos = mark + unvoiced_step;
            }
        }
    }
    (marks, pitched)
}

/// The sound of one part. `centred` is `samples` without a constant offset.
fn make(samples: &[f32], centred: &[f32], rate: u32, plan: &Plan, part: &Part) -> Vec<f32> {
    let n = samples.len();
    let heard = part.heard();
    // Where the sound of each output sample was sung, in samples; anchored
    // on whole samples, so that what is only moved is an exact copy.
    let map = &part.map;
    let secs = |samples: f64| samples / rate as f64;
    let from = |i: usize| (map.sung_at(i as f64).round().max(0.0) as usize).min(n - 1);
    let (marks, pitched) = pitch_marks(centred, rate, plan, part.from, part.to);
    if marks.len() < 2 {
        return heard.map(|i| samples[from(i)]).collect();
    }
    let mut acc = vec![0.0f32; heard.len()];
    let mut weight = vec![0.0f32; heard.len()];
    // Breath differs from cycle to cycle, so where two grains overlap it
    // adds up to less than either (by about 1.5 dB) while the harmonics add
    // up whole: the voice loses its air. The power it has left at each
    // sample is counted here, and what is missing put back below.
    let around = (AROUND_SECS * rate as f64) as usize;
    let air_from = part.from.saturating_sub(around);
    let air = grains::air(samples, air_from..(part.to + around).min(n), rate);
    let alike = |a: isize, b: isize, span: usize| grains::alike(&air, a - air_from as isize, b - air_from as isize, span);
    let mut power = vec![0.0f32; heard.len()];
    let mut before: Option<(isize, isize)> = None;
    let last = marks.len() - 1;
    let spacing = |k: usize| -> (usize, usize) {
        let left = if k > 0 { marks[k] - marks[k - 1] } else { marks[1] - marks[0] };
        let right = if k < last { marks[k + 1] - marks[k] } else { marks[last] - marks[last - 1] };
        (left.max(1), right.max(1))
    };
    let noise_step = ((rate as f64 * 0.005).round() as usize).max(1);
    let mut seed = 0x2545_f491u32;
    let mut k = 0usize;
    // Estimate the peak between samples. Integer periods alternate by a
    // sample even for a steady vowel. Duplicating/skipping one such period
    // otherwise injects a phase step, particularly audible in upper partials.
    let phase: Vec<f64> = marks.iter().zip(&pitched).map(|(&mark, &voiced)| {
        if !voiced || mark == 0 || mark + 1 >= n { return 0.0; }
        let left = samples[mark] as f64 - samples[mark - 1] as f64;
        let right = samples[mark] as f64 - samples[mark + 1] as f64;
        if left < 0.0 || right < 0.0 || left + right <= 1e-12 {
            return 0.0;
        }
        0.5 * (left - right) / (left + right)
    }).collect();
    let mut at = map.heard_at(marks[0] as f64 + phase[0]);
    let mut placed = f64::NEG_INFINITY;
    while at < heard.end as f64 && k <= last {
        // `at` is where the grain goes; `sung` where its sound comes from.
        let sung = map.sung_at(at);
        while k < last && (marks[k + 1] as f64 - sung).abs() < (marks[k] as f64 - sung).abs() {
            k += 1;
        }
        let ratio = 2f64.powf(plan.shift_at(secs(sung)) as f64 / 12.0);
        let moved_only = map.speed_at(at) == 1.0;
        // Where nothing is stretched and the pitch stays, stay locked to
        // the input: outside pitched sound always, so breaths, consonants
        // and silence come through sample for sample; inside it too once
        // the timing is changed, to be back in step after a stretch.
        if moved_only && (ratio - 1.0).abs() < 1e-6 && (!pitched[k] || !map.is_identity()) {
            let locked = map.heard_at(marks[k] as f64 + phase[k]);
            at = if map.is_identity() { locked } else { locked.max(placed + 1.0) };
        }
        // Unpitched sound read faster or slower (a breath, a consonant in a
        // stretch): short grains from where it was sung, scattered a little
        // so that nothing repeats into a buzz.
        let scattered = !pitched[k] && !moved_only;
        let (left, right, source) = if scattered {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let jitter = (seed as f64 / u32::MAX as f64 - 0.5) * noise_step as f64;
            (noise_step, noise_step, (sung + jitter).round().clamp(0.0, (n - 1) as f64) as isize)
        } else {
            let (left, right) = spacing(k);
            (left, right, marks[k] as isize)
        };
        let centre = at.round() as isize;
        // Formants: the grain is read faster (brighter) or slower (darker)
        // than it is laid down. Its spacing, and so the pitch, is untouched.
        let colour = if pitched[k] { plan.at(&plan.formant, secs(sung), 0.0) } else { 0.0 };
        let read = 2f64.powf(colour as f64 / 12.0);
        // Keep the fractional displacement in the source read. Unmoved
        // samples and scattered consonants retain their exact copy path.
        let offset = if scattered { 0.0 } else { phase[k] + (centre as f64 - at) * read };
        let direct = colour.abs() < 1e-4 && offset.abs() < 1e-6;
        // How alike the two grains are where they overlap. Moved up, grains
        // meet at different places in the cycle, where even a clean voice
        // looks as unlike as breath: there, how alike the two cycles are at
        // the same place in both.
        let likeness = before.map_or(1.0, |(at, from)| {
            let cycles = (pitched[k] && k > 0 && pitched[k - 1]).then(|| marks[k - 1] as isize);
            let same_place = cycles.into_iter().flat_map(|mark| (-1..=1).map(move |by| mark + by));
            same_place.chain([from + centre - at]).map(|other| alike(source, other, left)).fold(0.0, f32::max)
        });
        before = Some((centre, source));
        for j in -(left as isize)..=(right as isize) {
            let dst = centre + j - heard.start as isize;
            if dst < 0 || dst >= acc.len() as isize {
                continue;
            }
            let sample = if direct {
                let src = source + j;
                if src < 0 || src >= n as isize {
                    continue;
                }
                samples[src as usize]
            } else {
                let x = source as f64 + offset + j as f64 * read;
                if x < 0.0 || x >= (n - 1) as f64 {
                    continue;
                }
                let (i, f) = (x.floor() as usize, x.fract() as f32);
                grains::read(samples, i, f)
            };
            let span = if j < 0 { left } else { right } as f32;
            let w = 0.5 * (1.0 + (std::f32::consts::PI * j as f32 / span).cos());
            let dst = dst as usize;
            acc[dst] += sample * w;
            power[dst] += w * w + 2.0 * likeness * w * weight[dst];
            weight[dst] += w;
        }
        placed = at;
        let period = right as f64 + phase[(k + 1).min(last)] - phase[k];
        at += if scattered { noise_step as f64 } else { period.max(1.0) / ratio };
        if map.sung_at(at).round() as usize > marks[last] + right {
            break;
        }
    }
    let mut out: Vec<f32> = heard.clone().enumerate().map(|(i, at)| if weight[i] > 1e-3 { acc[i] / weight[i] } else { samples[from(at)] }).collect();
    let high = grains::air(&out, 0..out.len(), rate);
    for (i, high) in high.into_iter().enumerate().filter(|(i, _)| weight[*i] > 1e-3) {
        // 1 where the grains were alike, up to 1.4 where two unlike ones
        // meet half and half.
        let lost = (weight[i] / power[i].max(1e-9).sqrt()).clamp(1.0, 1.5);
        out[i] += high * (lost - 1.0);
    }
    // Unvoiced sound comes through as it was recorded, crossfaded in and
    // out (a level change on the note still applies, below); where it is
    // moved, moved as a whole.
    unvoiced::restore_part(&mut out, heard.start, samples, &plan.unvoiced, rate, part.from..part.to, |a, b| map.rigid_offset(a as f64, b as f64).map(|o| o as isize));
    let frames = frames(plan, rate, part.from, part.to);
    if plan.gain[frames].iter().any(|g| (g - 1.0).abs() > 1e-4) {
        for (s, i) in out.iter_mut().zip(heard) {
            *s *= plan.at(&plan.gain, secs(map.sung_at(i as f64)), 1.0);
        }
    }
    out
}
