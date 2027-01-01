//! The pitch river: the original singer's melody as notes flowing towards a
//! fixed playhead, with the user's own pitch drawn over it.

use crate::theme::{self, alpha, ICE, PEACH};
use ams_dsp::PitchTrack;
use eframe::egui::{pos2, Align2, Color32, Painter, Rect, Stroke, StrokeKind};

/// A stretch of the melody that stays on one pitch.
#[derive(Clone, Copy, Debug)]
pub struct Note {
    pub start: f64,
    pub end: f64,
    pub midi: f32,
}

pub fn note_name(midi: f32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    let n = midi.round() as i32;
    format!("{}{}", NAMES[n.rem_euclid(12) as usize], n.div_euclid(12) - 1)
}

/// MIDI range to show: where the bulk of the melody lies (2nd to 98th
/// percentile, so a few stray estimates do not stretch the display), with
/// some headroom and at least an octave and a half.
pub fn display_range(melody: &PitchTrack) -> (f32, f32) {
    let mut voiced: Vec<f32> = melody.midi.iter().copied().filter(|m| *m > 0.0).collect();
    if voiced.is_empty() {
        return (48.0, 72.0);
    }
    voiced.sort_by(f32::total_cmp);
    let lo = voiced[voiced.len() * 2 / 100];
    let hi = voiced[(voiced.len() * 98 / 100).min(voiced.len() - 1)];
    let pad = ((18.0 - (hi - lo)) / 2.0).max(3.0);
    ((lo - pad).floor(), (hi + pad).ceil())
}

/// Move `midi` by whole octaves to sit as close as possible to `target`.
pub fn fold_to(midi: f32, target: f32) -> f32 {
    midi - 12.0 * ((midi - target) / 12.0).round()
}

/// Cut the melody into notes: runs of voiced frames that stay within 0.8
/// semitones of where the run began to settle. Runs shorter than 60 ms are
/// glitches of the estimate and are left out.
pub fn notes(melody: &PitchTrack) -> Vec<Note> {
    let mut out = Vec::new();
    let mut run: Vec<f32> = Vec::new();
    let mut sum = 0.;
    let mut start = 0usize;
    let close = |run: &mut Vec<f32>, start: usize, end: usize, out: &mut Vec<Note>| {
        if run.len() as f64 * melody.hop_secs >= 0.06 {
            let mut sorted = run.clone();
            sorted.sort_by(f32::total_cmp);
            out.push(Note { start: melody.time(start), end: melody.time(end), midi: sorted[sorted.len() / 2] });
        }
        run.clear();
    };
    for (i, m) in melody.midi.iter().enumerate() {
        if *m <= 0.0 {
            close(&mut run, start, i, &mut out);
            continue;
        }
        if !run.is_empty() && (m - sum / run.len() as f32).abs() > 0.8 {
            close(&mut run, start, i, &mut out);
        }
        if run.is_empty() {
            start = i;
            sum = 0.;
        }
        sum += *m;
        run.push(*m);
    }
    close(&mut run, start, melody.len(), &mut out);
    out
}

/// A single reference for the note bars, microphone trace and live readout.
/// Rebuilt only on song/lyric changes, never during a paint pass.
#[derive(Default)]
pub struct Targets {
    pub melody: PitchTrack,
    pub notes: Vec<Note>,
    pub range: (f32, f32),
    pub voiced_frames: usize,
    /// Seconds of melody in the whole song, inside the lines or not.
    pub song_secs: f64,
}

impl Targets {
    pub fn new(reference: &PitchTrack, spans: &[(f64, f64, String)]) -> Self {
        let melody = ams_sing::score::judged_melody(reference, spans);
        Self { notes: notes(&melody), range: display_range(&melody), voiced_frames: melody.voiced_frames(), song_secs: reference.voiced_frames() as f64 * reference.hop_secs, melody }
    }
}

pub struct River<'a> {
    pub notes: &'a [Note],
    pub melody: &'a PitchTrack,
    /// (song seconds, MIDI) in time order. Only what lies before the
    /// playhead is drawn: the river fills in as it is sung or replayed.
    pub sung: &'a [(f64, f32)],
    pub now: f64,
    pub range: (f32, f32),
    /// Key change in semitones, added to the melody.
    pub key: f32,
    /// Seconds shown before and after the playhead.
    pub before: f64,
    pub after: f64,
    /// Whether the pitch being sung right now should be shown as a ball.
    pub live: bool,
    /// Note thickness in points.
    pub thickness: f32,
}

pub(crate) fn intonation(cents: i32) -> (&'static str, Color32) {
    use crate::lang::tr;
    match cents {
        d if d > 25 => (tr("偏高"), PEACH),
        d if d < -25 => (tr("偏低"), ICE),
        _ => (tr("准"), Color32::from_rgb(115, 245, 196)),
    }
}

/// The pitch a voice settles on, point by point: the middle of one turn of
/// a vibrato around it, as the score hears it.
fn settled(points: &[(f64, f32)]) -> Vec<f32> {
    let (mut a, mut b) = (0, 0);
    let mut near: Vec<f32> = Vec::with_capacity(32);
    points.iter().map(|(t, _)| {
        while t - points[a].0 > 0.09 { a += 1; }
        while b < points.len() && points[b].0 - t <= 0.09 { b += 1; }
        near.clear();
        near.extend(points[a..b].iter().map(|p| p.1));
        near.sort_unstable_by(f32::total_cmp);
        // The meter also averages the two central samples. Choosing just
        // the higher one can colour a centred vibrato as consistently sharp.
        (near[(near.len() - 1) / 2] + near[near.len() / 2]) * 0.5
    }).collect()
}

/// The centre of a sustained note can leave the viewport seconds before
/// the singer releases it. Use the visible portion for edge fading.
fn visible_middle(x0: f32, x1: f32, rect: Rect) -> f32 {
    (x0.max(rect.left()) + x1.min(rect.right())) * 0.5
}

impl River<'_> {
    // Match at the *captured* song time. Using the playhead for the
    // target falsely marks the previous syllable wrong on a note change.
    fn reading(&self, fresh: bool) -> (Option<f32>, Option<f32>, Option<i32>) {
        let end = if self.live { self.sung.len() } else { self.sung.partition_point(|(t, _)| *t <= self.now) };
        let recent = &self.sung[..end];
        let Some(&(t, midi)) = recent.last().filter(|(t, _)| fresh && (self.live || self.now - *t < 0.08)) else {
            return (None, self.melody.at(self.now).map(|p| p + self.key), None);
        };
        let Some(goal) = self.melody.at(t).map(|p| p + self.key) else { return (Some(midi), None, None) };
        // The middle of one turn of a vibrato, so that the word does not
        // change with every swing, but never of two notes.
        (Some(midi), Some(goal), self.offset(recent, t, goal, 0.18))
    }

    /// Cents above (+) or below (-) the note `goal`: the middle of the
    /// last `within` seconds sung on it.
    fn offset(&self, recent: &[(f64, f32)], t: f64, goal: f32, within: f64) -> Option<i32> {
        let mut values = [0.0f32; 32];
        let mut n = 0;
        for &(time, pitch) in recent.iter().rev().take(values.len()) {
            if t - time > within { break; }
            let Some(r) = self.melody.at(time).map(|p| p + self.key) else { break };
            if (r - goal).abs() > 0.7 { break; }
            values[n] = (fold_to(pitch, r) - r) * 100.0;
            n += 1;
        }
        if n == 0 { return None; }
        values[..n].sort_unstable_by(f32::total_cmp);
        let median = (values[n / 2] + values[(n - 1) / 2]) * 0.5;
        Some(median.round() as i32)
    }

    pub fn feedback(&self, p: &Painter, right: eframe::egui::Pos2, fresh: bool) {
        use crate::lang::tr;
        use crate::widgets::text_width;
        use eframe::egui::vec2;
        let (voice, target, delta) = self.reading(fresh);
        if !self.live && voice.is_none() && target.is_none() { return; }
        let name = |m: Option<f32>| m.map(note_name).unwrap_or_else(|| "—".into());
        let hz = voice.filter(|_| self.live).map_or(String::new(), |m| format!("  {:.0} Hz", 440.0 * 2.0_f32.powf((m-69.0)/12.0)));
        let mut left = format!("{} {}{}   {} {}", if self.live { tr("麦克风") } else { tr("录音") }, name(voice), hz, tr("目标音"), name(target));
        let (hint, ink) = delta.map(intonation).unwrap_or(("", theme::DIM));
        let desc = delta.map_or(String::new(), |d| format!("{hint} {d:+} ¢"));
        let font = theme::bold(if self.thickness >= 14.0 { 14.0 } else { 12.5 });
        let room = right.x - p.clip_rect().left() - 6.0;
        let mut meter = if delta.is_some() { 84.0 + text_width(p, &desc, font.clone()) } else { 0.0 };
        if text_width(p, &left, font.clone()) + 22.0 + meter > room {
            left = format!("{}  /  {}", name(voice), name(target));
        }
        if text_width(p, &left, font.clone()) + 22.0 + meter > room { meter = 0.0; }
        let width = text_width(p, &left, font.clone()) + 22.0 + meter;
        let box_rect = Rect::from_min_size(right - vec2(width, 15.0), vec2(width, 30.0));
        p.rect_filled(box_rect, 12.0, Color32::from_rgba_unmultiplied(10, 23, 45, 237));
        let label = p.text(box_rect.left_center() + vec2(11.0, 0.0), Align2::LEFT_CENTER, left, font.clone(), theme::TEXT);
        if let Some(d) = delta.filter(|_| meter > 0.) {
            let c = pos2(label.right() + 42.0, right.y);
            p.line_segment([c - vec2(30.0,0.0), c + vec2(30.0,0.0)], Stroke::new(2.0_f32, theme::white(70)));
            p.rect_filled(Rect::from_center_size(c, vec2(15.0, 5.0)), 2.5, Color32::from_rgb(62, 148, 127));
            p.line_segment([c - vec2(0.0,6.0), c + vec2(0.0,6.0)], Stroke::new(1.0_f32, theme::TEXT));
            p.circle_filled(c + vec2(d.clamp(-100,100) as f32 * 0.30, 0.0), 4.5, ink);
            p.text(right - vec2(11.0,0.0), Align2::RIGHT_CENTER, desc, font, ink);
        }
    }

    pub fn paint(&self, painter: &Painter, rect: Rect, fresh: bool) {
        let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        let (lo, hi) = self.range;
        let span = self.before + self.after;
        let x_of = |t: f64| rect.left() + ((t - (self.now - self.before)) / span) as f32 * rect.width();
        let pad = self.thickness;
        let y_of = |m: f32| rect.bottom() - pad - (m - lo) / (hi - lo) * (rect.height() - 2.0 * pad);
        // Everything fades out towards both edges.
        let fade = |x: f32| {
            let edge = rect.width() * 0.09;
            (((x - rect.left()) / edge).min((rect.right() - x) / edge)).clamp(0.0, 1.0)
        };

        // Octave lines with note names.
        let mut c = (lo / 12.0).ceil() * 12.0;
        while c <= hi {
            let y = y_of(c);
            painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0_f32, theme::white(16)));
            painter.text(pos2(rect.left() + 8.0, y - 3.0), Align2::LEFT_BOTTOM, note_name(c), theme::sans(10.5), theme::white(96));
            c += 12.0;
        }

        let x_now = x_of(self.now);
        let half = self.thickness / 2.0;
        let first = self.notes.partition_point(|n| n.end < self.now - self.before);
        let start = self.sung.partition_point(|(t, _)| *t < self.now - self.before);
        let seen = &self.sung[start..self.sung.partition_point(|(t, _)| *t <= self.now)];
        let steady = settled(seen);
        for note in self.notes[first..].iter().take_while(|n| n.start <= self.now + self.after) {
            let target = note.midi + self.key;
            if target < lo - 1.0 || target > hi + 1.0 {
                continue;
            }
            let (x0, x1, y) = (x_of(note.start), x_of(note.end).max(x_of(note.start) + self.thickness * 0.7), y_of(target));
            let pill = Rect::from_min_max(pos2(x0, y - half), pos2(x1, y + half));
            let a = fade(visible_middle(x0, x1, rect));
            let passed = note.end < self.now;
            painter.rect_filled(pill, half, alpha(ICE, if passed { 0.07 } else { 0.16 } * a));
            painter.rect_stroke(pill, half, Stroke::new(1.2_f32, alpha(ICE, if passed { 0.30 } else { 0.72 } * a)), StrokeKind::Inside);

            // Where the note was sung in tune it fills with peach.
            let from = seen.partition_point(|(t, _)| *t < note.start);
            let mut run: Option<(f64, f64)> = None;
            let flush = |run: &mut Option<(f64, f64)>| {
                if let Some((a0, a1)) = run.take() {
                    let hit = Rect::from_min_max(pos2(x_of(a0).max(x0), y - half), pos2(x_of(a1).min(x1), y + half));
                    if hit.width() > 0.5 {
                        painter.rect_filled(hit, half.min(hit.width() / 2.0), alpha(PEACH, 0.95 * a));
                    }
                }
            };
            for ((t, _), midi) in seen[from..].iter().zip(&steady[from..]).take_while(|((t, _), _)| *t <= note.end) {
                let Some(reference) = self.melody.at(*t).map(|p| p + self.key) else { continue };
                if (fold_to(*midi, reference) - reference).abs() <= 0.25 {
                    run = Some(match run {
                        Some((a0, a1)) if t - a1 <= 0.06 => (a0, *t + 0.012),
                        Some(done) => {
                            let mut done = Some(done);
                            flush(&mut done);
                            (*t - 0.012, *t + 0.012)
                        }
                        None => (*t - 0.012, *t + 0.012),
                    });
                }
            }
            flush(&mut run);
        }

        // Draw the microphone even on a hit: a thin continuous trace
        // above the reference, with gaps for silence and jumps.
        let mut previous: Option<(f64, f32, eframe::egui::Pos2)> = None;
        for ((t, midi), steady) in seen.iter().zip(&steady) {
            let (shown, missed) = match self.melody.at(*t) {
                Some(reference) => {
                    let target = reference + self.key;
                    (fold_to(*midi, target), (fold_to(*steady, target) - target).abs() > 0.25)
                }
                None => (fold_to(*midi, (lo + hi) / 2.0), true),
            };
            let x = x_of(*t);
            let dot = pos2(x, y_of(shown.clamp(lo, hi)));
            let color = alpha(if missed { Color32::WHITE } else { Color32::from_rgb(112,255,209) }, 0.95 * fade(x));
            if let Some((_,_,last)) = previous.filter(|(at,m,_)| *t - at <= 0.10 && (shown - m).abs() < 3.0) {
                painter.line_segment([last,dot], Stroke::new(4.0_f32, alpha(Color32::BLACK, 0.35 * fade(x))));
                painter.line_segment([last,dot], Stroke::new(2.0_f32, color));
            } else {
                painter.circle_filled(dot, 1.8, color);
            }
            previous = Some((*t,shown,dot));
        }

        // The playhead.
        for (width, a) in [(9.0_f32, 0.035), (5.0, 0.06), (1.5, 0.9)] {
            painter.line_segment([pos2(x_now, rect.top() + 4.0), pos2(x_now, rect.bottom() - 4.0)], Stroke::new(width, alpha(Color32::WHITE, a)));
        }

        // The voice right now, as a ball riding the playhead.
        if self.live || !self.sung.is_empty() {
            if let (Some(midi), goal, delta) = self.reading(fresh) {
                // The ball follows the voice itself, its colour the note.
                let quick = goal.and_then(|goal| self.offset(seen, seen.last()?.0, goal, 0.07));
                let shown = match (goal, quick) {
                    (Some(target), Some(cents)) => target + cents as f32 * 0.01,
                    _ => fold_to(midi, (lo + hi) / 2.0),
                };
                let dot = delta.map(|d| intonation(d).1).unwrap_or(Color32::WHITE);
                let centre = pos2(x_now, y_of(shown.clamp(lo, hi)));
                for (radius, a) in [(half + 9.0, 0.10), (half + 5.0, 0.22)] {
                    painter.circle_filled(centre, radius, alpha(dot, a));
                }
                painter.circle_filled(centre, half + 1.5, dot);
                painter.circle_filled(centre, half * 0.48, Color32::WHITE);
            }
        }
    }
}

/// Two pitch curves over the same stretch of time: the take as sung and
/// after correction, with the melody's notes behind them.
pub fn curves(painter: &Painter, rect: Rect, notes: &[Note], key: f32, raw: &[(f64, f32)], tuned: &[(f64, f32)], from: f64, to: f64, range: (f32, f32)) {
    let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let (lo, hi) = range;
    let x_of = |t: f64| rect.left() + ((t - from) / (to - from).max(1e-6)) as f32 * rect.width();
    let y_of = |m: f32| rect.bottom() - 6.0 - (m - lo) / (hi - lo) * (rect.height() - 12.0);
    let first = notes.partition_point(|n| n.end < from);
    for note in notes[first..].iter().take_while(|n| n.start <= to) {
        let y = y_of(note.midi + key);
        painter.line_segment([pos2(x_of(note.start), y), pos2(x_of(note.end), y)], Stroke::new(7.0_f32, theme::white(16)));
    }
    let draw = |points: &[(f64, f32)], colour: Color32, width: f32| {
        let start = points.partition_point(|(t, _)| *t < from);
        let mut line: Vec<eframe::egui::Pos2> = Vec::new();
        let mut last = f64::MIN;
        let flush = |line: &mut Vec<eframe::egui::Pos2>| {
            if line.len() >= 2 {
                painter.add(eframe::egui::Shape::line(std::mem::take(line), Stroke::new(width, colour)));
            }
            line.clear();
        };
        for (t, midi) in points[start..].iter().take_while(|(t, _)| *t <= to) {
            // Fold to the melody so that an octave apart still overlays.
            let shown = notes
                .get(notes.partition_point(|n| n.end < *t))
                .filter(|n| n.start <= *t)
                .map_or_else(|| fold_to(*midi, (lo + hi) / 2.0), |n| fold_to(*midi, n.midi + key));
            let p = pos2(x_of(*t), y_of(shown.clamp(lo, hi)));
            if t - last > 0.05 || line.last().map_or(false, |q| (q.y - p.y).abs() > rect.height() * 0.35) {
                flush(&mut line);
            }
            line.push(p);
            last = *t;
        }
        flush(&mut line);
    };
    draw(raw, alpha(ICE, 0.55), 1.4);
    draw(tuned, PEACH, 1.8);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_notes_remain_visible_and_centred_vibrato_matches_the_meter() {
        let view = Rect::from_min_max(pos2(40., 10.), pos2(440., 120.));
        assert_eq!(visible_middle(-620., 240., view), 140.);
        assert_eq!(visible_middle(240., 1120., view), 340.);
        assert_eq!(visible_middle(-120., 920., view), 240.);
        assert_eq!(settled(&[(0., 59.5), (0.02, 60.5)]), vec![60., 60.]);
    }

    #[test]
    fn crossing_notes_are_split_and_the_readout_keeps_only_the_mic_between_lines() {
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![60.; 600], confidence: vec![1.;600] };
        let targets = Targets::new(&melody, &[(1., 2., "a".into()), (4., 5., "b".into())]);
        assert_eq!(targets.voiced_frames, 200);
        let bars: Vec<_> = targets.notes.iter().map(|n| (n.start, n.end)).collect();
        assert_eq!(bars, [(1., 2.), (4., 5.)]);
        let mut r = River { notes: &targets.notes, melody: &targets.melody, sung: &[(2.1, 62.)], now: 2.1,
            range: targets.range, key: 2., before: 2., after: 6., live: true, thickness: 11. };
        assert_eq!(r.reading(true), (Some(62.), None, None));
        assert_eq!(r.reading(false), (None, None, None));
        r.now = 4.1;
        r.sung = &[(4.1, 74.)];
        assert_eq!(r.reading(true), (Some(74.), Some(62.), Some(0)));
    }

    #[test]
    fn vibrato_in_tune_reads_in_tune_all_the_time() {
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0., midi: vec![60.; 300], confidence: vec![1.; 300] };
        let sung: Vec<(f64, f32)> = (20..220).map(|i| i as f64 * 0.01)
            .map(|t| (t, 60. + 0.6 * (std::f64::consts::TAU * 5.5 * t).sin() as f32)).collect();
        let words = |sung: &[(f64, f32)]| (30..200).map(|n| {
            let r = River { notes: &[], melody: &melody, sung: &sung[..n], now: sung[n - 1].0, range: (48., 78.),
                key: 0., before: 2.6, after: 6.2, live: true, thickness: 11. };
            intonation(r.reading(true).2.unwrap()).0
        }).collect::<Vec<_>>();
        assert!(words(&sung).windows(2).all(|w| w[0] == w[1]), "the word flickers");
        assert!(settled(&sung)[10..190].iter().all(|m| (m - 60.).abs() < 0.25));
        // Sung flat with the same vibrato it says so, just as steadily.
        let flat: Vec<_> = sung.iter().map(|(t, m)| (*t, m - 0.6)).collect();
        assert!(words(&flat).iter().all(|w| *w == intonation(-60).0));
    }

    #[test]
    fn melody_is_cut_into_notes_at_leaps_and_rests() {
        // 0.5 s on C4 with a little vibrato, a leap to E4 for 0.3 s, a rest,
        // then a 30 ms blip that must not become a note.
        let mut midi = Vec::new();
        midi.extend((0..50).map(|i| 60.0 + 0.2 * (i as f32 * 0.7).sin()));
        midi.extend(std::iter::repeat(64.0).take(30));
        midi.extend(std::iter::repeat(0.0).take(20));
        midi.extend(std::iter::repeat(67.0).take(3));
        midi.extend(std::iter::repeat(0.0).take(10));
        let confidence = vec![1.0; midi.len()];
        let melody = PitchTrack { hop_secs: 0.01, offset_secs: 1.0, midi, confidence };
        let notes = notes(&melody);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!((notes[0].start - 1.0).abs() < 1e-9 && (notes[0].end - 1.5).abs() < 1e-9);
        assert!((notes[0].midi - 60.0).abs() < 0.25);
        assert!((notes[1].start - 1.5).abs() < 1e-9 && (notes[1].end - 1.8).abs() < 1e-9);
        assert_eq!(notes[1].midi, 64.0);
        assert!((fold_to(72.3, 60.0) - 60.3).abs() < 1e-4);
        assert!((fold_to(47.5, 60.0) - 59.5).abs() < 1e-4);
        assert_eq!(note_name(60.0), "C4");
    }
}

#[test]
fn feedback_matches_the_mic_timestamp_and_respects_silence_octaves_and_key() {
    let melody = PitchTrack { hop_secs: 0.01, offset_secs: 0.0,
        midi: vec![60., 60., 60., 60., 64., 0.], confidence: vec![1.;6] };
    let sung = [(0.01, 74.4), (0.02, 74.4), (0.03, 74.3)];
    let mut r = River { notes:&[], melody:&melody, sung:&sung, now:0.04, range:(48.,78.),
        key:2., before:2.6, after:6.2, live:true, thickness:11. };
    assert_eq!(r.reading(true), (Some(74.3), Some(62.), Some(40)));
    assert_eq!(r.reading(false), (None, Some(66.), None));
    r.sung = &[(0.02, 73.8), (0.03, 74.2)];
    assert_eq!(r.reading(true).2, Some(0), "two samples must not bias the indicator sharp");
    r.sung = &[(0.04,65.6)];
    assert_eq!(r.reading(true).2, Some(-40));
    r.sung = &[(0.05,65.6)];
    assert_eq!(r.reading(true).2, None);
    r.live = false;
    assert_eq!(r.reading(true).0, None);
}
