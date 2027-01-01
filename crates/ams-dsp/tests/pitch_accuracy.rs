//! Accuracy of the pitch tracker against material whose pitch is known
//! exactly, measured the way melody-extraction evaluations do it:
//!
//! * raw pitch accuracy: share of the truly sung frames reported within
//!   50 cents of the truth (a frame reported as silent counts as wrong);
//! * octave errors: share of sung frames reported an octave (or two) off;
//! * voicing recall and false alarms: sung frames reported as sung, and
//!   silent frames reported as sung.
//!
//! The material is synthetic so the truth is exact: a voice-like source
//! (harmonics shaped by vowel formants) singing steady notes, vibrato,
//! glides and a melody, clean and under the conditions a real take has —
//! room echo, noise, a phone microphone that loses the low end, and the
//! backing track leaking in from loudspeakers. It says how the tracker
//! behaves on those; it is not a substitute for testing on recordings of
//! people.

use ams_dsp::{track_pitch, PitchTrack};
use std::f32::consts::TAU;

const RATE: u32 = 44_100;
type Vowel = [(f32, f32, f32); 3];
const A: Vowel = [(800.0, 80.0, 1.0), (1200.0, 90.0, 0.5), (2500.0, 120.0, 0.25)];
const I: Vowel = [(280.0, 60.0, 1.0), (2250.0, 100.0, 0.3), (2900.0, 120.0, 0.2)];
const U: Vowel = [(310.0, 60.0, 1.0), (870.0, 80.0, 0.15), (2250.0, 100.0, 0.05)];

struct Material {
    audio: Vec<f32>,
    /// True fundamental in Hz per sample; 0 where nothing is sung.
    truth: Vec<f32>,
}

fn midi_hz(midi: f32) -> f32 {
    440.0 * 2f32.powf((midi - 69.0) / 12.0)
}

/// Sing `f0(t)` (Hz, 0 = rest) on a vowel. Notes fade in over 25 ms and out
/// over 60 ms so edges are like a voice, not a switch.
fn sing(secs: f32, vowel: Vowel, f0: impl Fn(f32) -> f32) -> Material {
    let n = (RATE as f32 * secs) as usize;
    let truth: Vec<f32> = (0..n).map(|i| f0(i as f32 / RATE as f32)).collect();
    let mut gain = vec![0.0f32; n];
    let (up, down) = (1.0 / (0.025 * RATE as f32), 1.0 / (0.06 * RATE as f32));
    let mut g = 0.0f32;
    for i in 0..n {
        // Start the fade-out early enough to reach silence at the note end.
        let ahead = (i + (0.06 * RATE as f32) as usize).min(n - 1);
        let target = if truth[i] > 0.0 && truth[ahead] > 0.0 { 1.0 } else { 0.0 };
        g = if target > g { (g + up).min(1.0) } else { (g - down).max(0.0) };
        gain[i] = g;
    }
    let envelope = |f: f32| vowel.iter().map(|(centre, width, level)| level / (1.0 + ((f - centre) / (width * 0.5)).powi(2)).sqrt()).sum::<f32>() + 0.03;
    let mut phase = 0.0f64;
    let mut audio = vec![0.0f32; n];
    let mut last = 220.0f32;
    for i in 0..n {
        let hz = if truth[i] > 0.0 { truth[i] } else { last };
        last = hz;
        phase = (phase + hz as f64 / RATE as f64) % 1.0;
        if gain[i] <= 0.0 {
            continue;
        }
        let mut s = 0.0f32;
        let mut k = 1.0f32;
        while k * hz < 5_000.0 {
            s += envelope(k * hz) / k * ((phase * k as f64 * std::f64::consts::TAU) as f32 + 0.7 * k).sin();
            k += 1.0;
        }
        audio[i] = 0.25 * gain[i] * s;
    }
    let peak = audio.iter().fold(0.0f32, |m, s| m.max(s.abs())).max(1e-9);
    audio.iter_mut().for_each(|s| *s *= 0.5 / peak);
    Material { audio, truth }
}

/// A legato phrase with rests: (midi, seconds) pairs, 0 = rest; note changes
/// slide over 50 ms as a singer's do.
fn melody(vowel: Vowel, notes: &[(f32, f32)]) -> Material {
    let total: f32 = notes.iter().map(|n| n.1).sum();
    let notes = notes.to_vec();
    sing(total, vowel, move |t| {
        let mut start = 0.0;
        let mut previous = 0.0f32;
        for (midi, len) in &notes {
            if t < start + len {
                if *midi <= 0.0 {
                    return 0.0;
                }
                let slide = ((t - start) / 0.05).min(1.0);
                let from = if previous > 0.0 { previous } else { *midi };
                return midi_hz(from + (midi - from) * slide);
            }
            start += len;
            previous = *midi;
        }
        0.0
    })
}

const PHRASE: [(f32, f32); 14] = [
    (0.0, 0.3), (60.0, 0.35), (62.0, 0.35), (64.0, 0.5), (0.0, 0.3), (65.0, 0.3), (67.0, 0.3), (69.0, 0.6), (0.0, 0.35), (67.0, 0.25), (64.0, 0.25),
    (62.0, 0.4), (60.0, 0.8), (0.0, 0.4),
];

fn noise(len: usize, seed: u32) -> Vec<f32> {
    let mut s = seed;
    (0..len)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            s as f32 / u32::MAX as f32 - 0.5
        })
        .collect()
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// Level of the sung parts only.
fn sung_rms(m: &Material) -> f32 {
    let sung: Vec<f32> = m.audio.iter().zip(&m.truth).filter(|(_, t)| **t > 0.0).map(|(s, _)| *s).collect();
    rms(&sung)
}

fn with_noise(mut m: Material, snr_db: f32) -> Material {
    let mut hiss = noise(m.audio.len(), 4242);
    let scale = sung_rms(&m) / rms(&hiss) * 10f32.powf(-snr_db / 20.0);
    hiss.iter_mut().for_each(|s| *s *= scale);
    m.audio.iter_mut().zip(&hiss).for_each(|(s, h)| *s += h);
    m
}

/// A small room: a few early reflections and a decaying tail.
fn with_room(mut m: Material) -> Material {
    let dry = m.audio.clone();
    for (ms, level) in [(23.0f32, 0.45f32), (41.0, 0.35), (67.0, 0.28), (97.0, 0.2), (139.0, 0.14), (193.0, 0.09)] {
        let delay = (ms / 1000.0 * RATE as f32) as usize;
        for i in delay..dry.len() {
            m.audio[i] += level * dry[i - delay];
        }
    }
    m
}

/// A small microphone: first-order high-pass at `corner` Hz, twice.
fn with_small_mic(mut m: Material, corner: f32) -> Material {
    let a = 1.0 / (1.0 + TAU * corner / RATE as f32);
    for _ in 0..2 {
        let (mut x1, mut y1) = (0.0f32, 0.0f32);
        for s in m.audio.iter_mut() {
            let y = a * (y1 + *s - x1);
            x1 = *s;
            y1 = y;
            *s = y;
        }
    }
    m
}

/// A backing track: a bass line and broken chords, each note struck anew.
fn backing(len: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; len];
    let mut seed = 77u32;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as f32 / u32::MAX as f32
    };
    for (pitches, note_secs, decay, level) in [(&[36.0f32, 41.0, 43.0, 38.0][..], 0.5f32, 2.0f32, 1.0f32), (&[48.0, 52.0, 55.0, 60.0, 64.0, 67.0, 72.0][..], 0.18, 5.0, 0.6)] {
        let per = (note_secs * RATE as f32) as usize;
        let mut start = 0;
        while start < len {
            let hz = midi_hz(pitches[(next() * pitches.len() as f32) as usize % pitches.len()]);
            let phase = next() * TAU;
            for i in 0..per.min(len - start) {
                let t = i as f32 / RATE as f32;
                let fade = (t / 0.005).min(1.0) * ((note_secs - t) / 0.02).clamp(0.0, 1.0) * (-decay * t).exp();
                out[start + i] += level * fade * (1..=5).map(|k| (TAU * hz * k as f32 * t + phase * k as f32).sin() / k as f32).sum::<f32>();
            }
            start += per;
        }
    }
    out
}

/// The backing track coming out of loudspeakers into the microphone, `db`
/// below the voice: delayed, thin in the bass, with reflections. Also
/// returns what was played, which is what the app knows.
fn with_bleed(mut m: Material, db: f32) -> (Material, Vec<f32>) {
    let played = backing(m.audio.len());
    let mut heard = vec![0.0f32; played.len()];
    for (ms, level) in [(11.0f32, 1.0f32), (14.1, -0.4), (18.3, 0.3), (23.9, 0.22), (32.0, -0.15), (44.0, 0.1)] {
        let d = (ms / 1000.0 * RATE as f32) as usize;
        for i in d..played.len() {
            heard[i] += level * played[i - d];
        }
    }
    let heard = with_small_mic(Material { audio: heard, truth: Vec::new() }, 120.0).audio;
    let scale = sung_rms(&m) / rms(&heard) * 10f32.powf(-db / 20.0);
    m.audio.iter_mut().zip(&heard).for_each(|(s, b)| *s += b * scale);
    (m, played)
}

/// The same take after the app has taken the backing back out.
fn cleaned(take: &(Material, Vec<f32>)) -> Material {
    let (audio, _) = ams_dsp::remove_bleed(&take.0.audio, &take.1, RATE).unwrap();
    Material { audio, truth: take.0.truth.clone() }
}

#[derive(Debug, Default, Clone, Copy)]
struct Accuracy {
    /// Share of sung frames within 50 cents.
    pitch: f32,
    /// Share of sung frames an octave or two off.
    octave: f32,
    /// Share of sung frames reported as sung.
    recall: f32,
    /// Share of silent frames reported as sung.
    false_alarm: f32,
    /// Mean absolute error of the frames that were right, in cents.
    cents: f32,
}

fn measure(m: &Material, track: &PitchTrack) -> Accuracy {
    let (mut sung, mut silent, mut right, mut octave, mut heard, mut alarm, mut cents) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
    let edge = (0.03 * RATE as f32) as usize;
    for (i, estimate) in track.midi.iter().enumerate() {
        let at = (track.time(i) * RATE as f64).round() as usize;
        if at < edge || at + edge >= m.truth.len() {
            continue;
        }
        // Frames straddling a note edge are in neither class.
        let (before, here, after) = (m.truth[at - edge], m.truth[at], m.truth[at + edge]);
        if here > 0.0 && before > 0.0 && after > 0.0 {
            sung += 1.0;
            if *estimate > 0.0 {
                heard += 1.0;
                let error = (estimate - (69.0 + 12.0 * (here / 440.0).log2())) * 100.0;
                if error.abs() < 50.0 {
                    right += 1.0;
                    cents += error.abs();
                } else if (error.abs() - 1200.0).abs() < 50.0 || (error.abs() - 2400.0).abs() < 50.0 {
                    octave += 1.0;
                }
            }
        } else if here == 0.0 && before == 0.0 && after == 0.0 {
            silent += 1.0;
            if *estimate > 0.0 {
                alarm += 1.0;
            }
        }
    }
    Accuracy { pitch: right / sung.max(1.0), octave: octave / sung.max(1.0), recall: heard / sung.max(1.0), false_alarm: alarm / silent.max(1.0), cents: cents / right.max(1.0) }
}

fn run(m: &Material) -> Accuracy {
    // What scoring sees: the tracked curve after its tidy-up.
    measure(m, &track_pitch(&m.audio, RATE, 0.01).unwrap().cleaned(0.05))
}

fn show(name: &str, a: Accuracy) {
    println!("{name:<46} pitch {:5.1}%  octave {:4.1}%  recall {:5.1}%  false alarm {:4.1}%  error {:4.1} cents", a.pitch * 100.0, a.octave * 100.0, a.recall * 100.0, a.false_alarm * 100.0, a.cents);
}

#[test]
fn steady_notes_over_the_vocal_range_on_three_vowels() {
    let mut worst = Accuracy { pitch: 1.0, recall: 1.0, ..Default::default() };
    for (vowel, name) in [(A, "a"), (I, "i"), (U, "u")] {
        for midi in [41.0f32, 45.0, 50.0, 55.0, 60.0, 65.0, 70.0, 75.0, 80.0, 84.0] {
            let m = sing(0.9, vowel, |t| if (0.1..0.8).contains(&t) { midi_hz(midi) } else { 0.0 });
            let a = run(&m);
            show(&format!("steady {name} at midi {midi}"), a);
            worst.pitch = worst.pitch.min(a.pitch);
            worst.octave = worst.octave.max(a.octave);
            worst.false_alarm = worst.false_alarm.max(a.false_alarm);
            worst.cents = worst.cents.max(a.cents);
        }
    }
    show("worst steady note", worst);
    assert!(worst.pitch > 0.995 && worst.octave == 0.0 && worst.false_alarm == 0.0 && worst.cents < 2.0, "{worst:?}");
}

#[test]
fn vibrato_glides_and_a_phrase_under_real_conditions() {
    let vibrato = sing(1.6, A, |t| if (0.1..1.5).contains(&t) { midi_hz(57.0 + 0.6 * (TAU * 5.5 * t).sin()) } else { 0.0 });
    let ornaments = |name: &str, m: &Material, cents: f32| {
        let a = run(m);
        show(name, a);
        assert!(a.pitch > 0.99 && a.octave == 0.0 && a.cents < cents, "{name}: {a:?}");
    };
    ornaments("vibrato 5.5 Hz ±60 cents", &vibrato, 12.0);
    let wide = sing(1.6, I, |t| if (0.1..1.5).contains(&t) { midi_hz(69.0 + 1.0 * (TAU * 6.5 * t).sin()) } else { 0.0 });
    ornaments("wide fast vibrato 6.5 Hz ±100 cents", &wide, 25.0);
    let glide = sing(1.4, A, |t| if (0.1..1.3).contains(&t) { midi_hz(50.0 + 12.0 * (t - 0.1) / 1.2) } else { 0.0 });
    ornaments("octave glide up in 1.2 s", &glide, 10.0);
    let fall = sing(0.9, U, |t| if (0.1..0.8).contains(&t) { midi_hz(72.0 - 12.0 * (t - 0.1) / 0.7) } else { 0.0 });
    ornaments("octave fall in 0.7 s", &fall, 16.0);
    // The phrase three times over, so there is a take's worth to learn the
    // loudspeaker path from.
    let long: Vec<(f32, f32)> = PHRASE.iter().cycle().take(PHRASE.len() * 3).copied().collect();
    let mut worst_clean = 1.0f32;
    let mut worst_hard = 1.0f32;
    for (vowel, name) in [(A, "a"), (I, "i"), (U, "u")] {
        let clean = run(&melody(vowel, &long));
        show(&format!("phrase {name}, clean"), clean);
        worst_clean = worst_clean.min(clean.pitch);
        assert!(clean.false_alarm < 0.02 && clean.octave < 0.005, "clean {name}: {clean:?}");
        show(&format!("phrase {name}, small room"), run(&with_room(melody(vowel, &long))));
        for (what, a) in [
            ("noise 20 dB below", run(&with_noise(melody(vowel, &long), 20.0))),
            ("noise 10 dB below", run(&with_noise(melody(vowel, &long), 10.0))),
            ("small microphone", run(&with_small_mic(melody(vowel, &long), 300.0))),
        ] {
            show(&format!("phrase {name}, {what}"), a);
            worst_hard = worst_hard.min(a.pitch);
            assert!(a.false_alarm < 0.02 && a.octave < 0.01, "{name}, {what}: {a:?}");
        }
        for db in [20.0, 10.0, 3.0] {
            let take = with_bleed(melody(vowel, &long), db);
            let (raw, fixed) = (run(&take.0), run(&cleaned(&take)));
            show(&format!("phrase {name}, backing leaking {db} dB below"), raw);
            show("    … after taking the backing out", fixed);
            // Taken out, the take reads as if there had been no leak.
            assert!(fixed.pitch > 0.97 && fixed.false_alarm < 0.05 && fixed.octave < 0.01, "{name}, leak {db} dB: {fixed:?}");
        }
        let take = with_bleed(with_noise(with_room(melody(vowel, &long)), 20.0), 10.0);
        show(&format!("phrase {name}, room + noise + leak"), run(&take.0));
        show("    … after taking the backing out", run(&cleaned(&take)));
    }
    assert!(worst_clean > 0.99, "clean phrases: {worst_clean}");
    assert!(worst_hard > 0.97, "noise or a small microphone: {worst_hard}");
    // A low male phrase, an octave and a bit down, and a high one.
    let low: Vec<(f32, f32)> = long.iter().map(|(m, l)| (if *m > 0.0 { m - 17.0 } else { 0.0 }, *l)).collect();
    let a = run(&melody(A, &low));
    show("low phrase (midi 43-52) a, clean", a);
    assert!(a.pitch > 0.97 && a.octave < 0.005, "low: {a:?}");
    show("low phrase a, small microphone", run(&with_small_mic(melody(A, &low), 300.0)));
    let take = with_bleed(with_noise(with_room(melody(A, &low)), 20.0), 10.0);
    show("low phrase a, room + noise + leak", run(&take.0));
    show("    … after taking the backing out", run(&cleaned(&take)));
    let high: Vec<(f32, f32)> = long.iter().map(|(m, l)| (if *m > 0.0 { m + 12.0 } else { 0.0 }, *l)).collect();
    let a = run(&melody(I, &high));
    show("high phrase (midi 72-81) i, clean", a);
    assert!(a.pitch > 0.99 && a.octave < 0.005, "high: {a:?}");
    let take = with_bleed(with_noise(with_room(melody(I, &high)), 20.0), 10.0);
    show("high phrase i, room + noise + leak", run(&take.0));
    show("    … after taking the backing out", run(&cleaned(&take)));
}
