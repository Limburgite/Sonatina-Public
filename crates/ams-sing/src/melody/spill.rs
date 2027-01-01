//! Evidence that a pitched frame on a separated stem belongs to the
//! backing. Measurements run offline on time-matched stem pairs only.
use ams_core::Result;
use ams_dsp::pitch::{midi_to_hz, PitchTrack};
use ams_media::MediaReader;
use std::f64::consts::TAU;

/// Keep at most a few decoded packets and the current window per stem.
/// The stems can have different encodings, channel counts and packet sizes.
struct Mono {
    reader: MediaReader,
    start: usize,
    samples: Vec<f32>,
}

impl Mono {
    fn new(reader: MediaReader) -> Self {
        Self { reader, start: 0, samples: Vec::new() }
    }

    fn window(&mut self, from: usize, len: usize) -> Result<Option<&[f32]>> {
        let channels = self.reader.info().channels as usize;
        while self.start + self.samples.len() < from + len {
            let skip = (from - self.start).min(self.samples.len());
            self.samples.drain(..skip);
            self.start += skip;
            let Some(chunk) = self.reader.next_chunk()? else { return Ok(None) };
            self.samples.extend(chunk.chunks_exact(channels).map(|s| s.iter().sum::<f32>() / channels as f32));
        }
        let offset = from - self.start;
        Ok(Some(&self.samples[offset..offset+len]))
    }
}

// Goertzel power of a single partial, normalized to the same units as
// the Hann-weighted time-domain energy. No FFT or resynthesis required.
fn goertzel(signal: &[f64], c: f64) -> (f64, f64) {
    let (mut a, mut b) = (0., 0.);
    for &sample in signal {
        (a, b) = (sample + c*a - b, a);
    }
    (a, b)
}

fn partial(signal: &[f64], omega: f64, norm: f64) -> f64 {
    let c = 2. * omega.cos();
    let (a, b) = goertzel(signal, c);
    (a*a + b*b - c*a*b).max(0.) * norm
}

/// What counts as left behind in a rest: at the harmonics of its notes the
/// voice stem is this far below the backing, and its power is this far below
/// the loud singing (18 dB).
const WEAKER_DB: f64 = -12.;
const QUIET: f64 = 0.0158;

struct Probe {
    step: usize,
    rate: f64,
    weights: Vec<f64>,
    norm: f64,
    vocal: Vec<f64>,
    backing: Vec<f64>,
}

impl Probe {
    fn new(rate: u32) -> Self {
        // Box average to ~8 kHz, enough for the fundamental and lower partials.
        let step = (rate as usize / 8000).max(1);
        let rate = rate as f64 / step as f64;
        let n = (rate * 0.060).round() as usize;
        let weights: Vec<_> = (0..n).map(|i| 0.5 - 0.5*(TAU*i as f64/(n-1) as f64).cos()).collect();
        Self { step, rate, norm: 2./weights.iter().sum::<f64>(), weights,
               vocal: vec![0.;n], backing: vec![0.;n] }
    }

    fn suspect(&mut self, v: &[f32], b: &[f32], hz: f32, confidence: f32) -> bool {
        let step = self.step;
        let (mut vv, mut vb, mut bb) = (0., 0., 0.);
        for (i, (&w, (x, y))) in self.weights.iter().zip(v.chunks_exact(step).zip(b.chunks_exact(step))).enumerate() {
            let x = x.iter().sum::<f32>() as f64 / step as f64;
            let y = y.iter().sum::<f32>() as f64 / step as f64;
            self.vocal[i] = w*x;
            self.backing[i] = w*y;
            vv += w*x*x;
            vb += w*x*y;
            bb += w*y*y;
        }
        if vv <= 1e-10 || bb <= 1e-10 { return false; }
        let omega = TAU*hz as f64/self.rate;
        // Both stems share a clock. Compare the phase of the fundamental
        // itself: a loud second instrument can mask broadband correlation.
        let (sin, cos) = omega.sin_cos();
        let phasor = |signal: &[f64]| {
            let (a, b) = goertzel(signal, 2. * cos);
            (a - cos*b, sin*b)
        };
        let (vx, vy) = phasor(&self.vocal);
        let (bx, by) = phasor(&self.backing);
        let fundamental = (vx*vx + vy*vy) * self.norm;
        let music = (bx*bx + by*by) * self.norm;
        let shared = (vx*bx + vy*by) * self.norm;
        // Mixtures of several pitches can make YIN lock to a common
        // subharmonic. Require positive evidence on the backing: a missing
        // fundamental in the voice alone is not enough to discard a note.
        let phantom = confidence < 0.995 && fundamental < 0.00126*vv && fundamental < 0.063*music && music > 0.003*vv;
        // A quiet, highly correlated copy of the same instrument. Protect a
        // singer in unison when the voice has independent upper harmonics.
        let copy = vv < 0.2*bb && fundamental < 0.2*music && vb*vb > 0.52*vv*bb;
        // The narrow-band test is stricter: a near-pure tone at least
        // 12 dB below the same backing partial, within 15 degrees of the
        // same or inverted phase. Keep independent harmonics in either case.
        let masked_copy = fundamental > 0.75*vv && fundamental < 0.063*music
            && music > 0.03*bb && shared*shared > 0.933*fundamental*music;
        if !copy && !masked_copy { return phantom; }
        for h in 2..=5 {
            let w = h as f64 * omega;
            if w >= std::f64::consts::PI { break; }
            let vocal = partial(&self.vocal, w, self.norm);
            if vocal > 0.015*vv && vocal > 0.5*partial(&self.backing, w, self.norm) {
                return false;
            }
        }
        true
    }

    /// For the frame last given to `suspect`: how much stronger the voice
    /// stem is than the backing at the harmonics of a note, in dB, and the
    /// power of the voice stem (in units of its own, windowed twice).
    fn standing(&self, hz: f32) -> (f64, f64) {
        let (mut voice, mut music) = (1e-12, 1e-12);
        for h in 1..=8 {
            let w = TAU * hz as f64 / self.rate * h as f64;
            if w >= std::f64::consts::PI { break; }
            voice += partial(&self.vocal, w, self.norm);
            music += partial(&self.backing, w, self.norm);
        }
        (10. * (voice / music).log10(), self.vocal.iter().map(|x| x*x).sum())
    }
}

/// `periodicity`: how well the voice repeats at each note of `track`.
pub(super) fn remove(vocal: MediaReader, backing: MediaReader, track: &mut PitchTrack, periodicity: &[f32]) -> Result<()> {
    let rate = vocal.info().sample_rate;
    if rate < 8000 || rate != backing.info().sample_rate { return Ok(()); }
    let mut probe = Probe::new(rate);
    let len = probe.weights.len() * probe.step;
    let (mut v, mut b) = (Mono::new(vocal), Mono::new(backing));
    let mut suspect = vec![false; track.len()];
    let mut standing = vec![(0., 0.); track.len()];
    for (i, flag) in suspect.iter_mut().enumerate() {
        let note = track.midi[i];
        if !(12.0..=124.).contains(&note) { continue; }
        let from = ((track.time(i)*rate as f64).round() as usize).saturating_sub(len / 2);
        let Some(voice) = v.window(from, len)? else { break };
        let Some(music) = b.window(from, len)? else { break };
        *flag = probe.suspect(voice, music, midi_to_hz(note), periodicity[i]);
        standing[i] = probe.standing(midi_to_hz(note));
    }
    // Never cut a singer for one coincident cycle or a brief pitch scoop.
    // Run after dropout repair, so it cannot restore masked backing notes.
    for (i, &flag) in suspect.iter().enumerate() {
        if flag && suspect[i.saturating_sub(4)..(i+5).min(suspect.len())].iter().filter(|&&b| b).count() >= 4 {
            track.midi[i] = 0.;
            track.confidence[i] = 0.;
        }
    }
    // A quiet stretch in which the backing is far stronger at the very notes
    // sung is the backing: what a separation leaves in the rests. A quiet
    // singer stands out at least at some of the harmonics.
    let mut powers: Vec<f64> = standing.iter().map(|s| s.1).filter(|p| *p > 0.).collect();
    let loud = powers.len().checked_sub(1).map_or(0., |last| *powers.select_nth_unstable_by(last * 95 / 100, f64::total_cmp).1);
    let left_behind = |run: &[(f64, f64)]| {
        let mean = |f: fn(&(f64, f64)) -> f64| run.iter().map(f).sum::<f64>() / run.len() as f64;
        mean(|s| s.0) < WEAKER_DB && mean(|s| s.1) < loud * QUIET
    };
    // Discard sub-40 ms fragments left behind at the edges of a cut.
    let mut start = 0;
    for end in 0..=track.len() {
        if end == track.len() || track.midi[end] == 0. {
            if end > start && (end - start < 4 || left_behind(&standing[start..end])) {
                track.midi[start..end].fill(0.);
                track.confidence[start..end].fill(0.);
            }
            start = end + 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{score_take, ScoreOptions};
    use ams_core::{Analysis, AudioBuffer, Provenance};
    use ams_media::{write_wav, BitDepth};
    use ams_project::{AssetKind, Derivation, LyricLine, ProjectDir};
    use std::path::Path;
    use super::super::{analyse_stem, reference_melody, Contour, MELODY_ANALYZER, MELODY_VERSION};

    #[test]
    fn other_instruments_do_not_hide_a_leaked_note() {
        let mut probe = Probe::new(48000);
        let make = |f: fn(f64) -> f64| (0..2880).map(|i| f(i as f64 * TAU / 48000.) as f32).collect::<Vec<_>>();
        let backing = make(|t| 0.28 * (220. * t).sin() + 0.38 * (330. * t).sin());
        let leak = make(|t| 0.04 * (220. * t).sin());
        let quiet = make(|t| 0.04 * (261.6 * t).sin());
        let unison = make(|t| 0.04 * (220. * t).sin() + 0.018 * (440. * t).sin());
        assert!(probe.suspect(&leak, &backing, 220., 0.999));
        assert!(!probe.suspect(&quiet, &backing, 261.6, 0.999));
        assert!(!probe.suspect(&unison, &backing, 220., 0.999));
    }

    #[test]
    fn only_voice_counts_when_backing_spills_into_a_separated_track() {
        let temp = tempfile::tempdir().unwrap();
        let rate = 44100;
        let mut v = Vec::new();
        let mut b = Vec::new();
        for i in 0..(rate*7) {
            let time = i as f64/rate as f64;
            let s = |hz:f64| (time*hz*TAU).sin() as f32;
            let (voice, music) = match time as usize {
                0 => (0.25*s(175.), 0.4*s(103.)), // singer and louder music
                1 => (0.04*s(220.), 0.28*s(220.)), // same instrument leaks
                2 => (0.04*s(220.) + 0.018*s(440.) + 0.01*s(660.), 0.28*s(220.)), // unison
                3 => (0.15*s(174.) + 0.08*s(267.), 0.25*s(87.)), // false common period
                4 => (0.13*s(87.) + 0.05*s(174.), 0.1*s(87.)), // real bass
                5 => (0.22*s(174.) + 0.09*s(261.), 0.2*s(87.)), // clear missing fundamental
                _ => (0.04*s(220.), 0.28*s(220.) + 0.38*s(330.)), // masked leakage
            };
            let edge = if time.fract() > 0.88 {0.} else {1.};
            v.push(voice*edge);
            b.push(music*edge);
        }
        let write = |name:&str, samples:Vec<f32>| {
            let path = temp.path().join(name);
            write_wav(&path, &AudioBuffer { sample_rate:rate, samples, channels:1 }, BitDepth::I24, false).unwrap();
            path
        };
        let vocal = write("voice.wav",v);
        let backing = write("music.wav",b);
        let mut dir = ProjectDir::create(&temp.path().join("test.amsproj"),"test",rate).unwrap();
        let source = dir.import(&write("input.wav",vec![0.;rate as usize*7]),AssetKind::Imported).unwrap();
        let meta = |output:&str| Derivation {from:source.asset.id.clone(), process:"separation".into(),
            output:output.into(), model:"fixture".into(), model_sha256:String::new(), params:Default::default()};
        let asset = dir.add_derived(&vocal, meta("vocals")).unwrap().asset;
        dir.add_derived(&backing, meta("accompaniment")).unwrap();
        let raw = analyse_stem(dir.open_asset(&asset).unwrap()).unwrap().track;
        assert!(raw.at(1.5).is_some());
        // Simulate a previous cache. Reopening must apply new spill rules.
        dir.store_analysis(&asset,&Analysis {analyzer:MELODY_ANALYZER.into(),analyzer_version:MELODY_VERSION - 1,
            provenance:Provenance::Estimated,confidence:None,data:raw.clone()}).unwrap();
        let clean = reference_melody(&dir,&asset).unwrap().data;
        assert!(dir.cached_analysis::<PitchTrack>(&asset,MELODY_ANALYZER,MELODY_VERSION).is_some());
        assert_eq!(clean.midi,reference_melody(&dir,&asset).unwrap().data.midi);
        let lines:Vec<LyricLine>=(0..7).map(|i|LyricLine{start:i as f64,end:Some(i as f64+1.),text:String::new()}).collect();
        let score = score_take(&clean,&raw,Some(&lines),ScoreOptions::default());
        let at = |i| raw.confidence[(100*i+48) as usize];
        for i in 0..7 {
            println!("section {i} original {:?} confidence {:.3} cleaned {:?} score {:?}",
                raw.at(i as f64+0.5),at(i),clean.at(i as f64+0.5),score.lines[i].score);
        }
        for i in [0,2,4,5] {
            assert!(clean.at(i as f64+0.5).is_some());
            assert!(score.lines[i].score.is_some_and(|s|s>95.));
        }
        for i in [1,3,6] {
            assert!(raw.at(i as f64+0.5).is_some());
            assert!(clean.at(i as f64+0.5).is_none());
            assert_eq!(score.lines[i].score,None);
        }
        assert!(score.compared_secs>3.1 && score.compared_secs<3.8);
    }

    /// In a rest the separation leaves a trace of an instrument, with phases
    /// of its own. A quiet singer over the same band stays.
    #[test]
    fn traces_of_the_backing_in_a_rest_are_no_melody() {
        let temp = tempfile::tempdir().unwrap();
        let rate = 44100;
        let tone = |t: f64, hz: f64, phase: f64| (1..=8).map(|h| 0.7f64.powi(h - 1) * (TAU * hz * h as f64 * t + phase * h as f64).sin()).sum::<f64>();
        let (mut v, mut b) = (Vec::new(), Vec::new());
        for i in 0..rate * 6 {
            let t = i as f64 / rate as f64;
            b.push((0.15 * tone(t, 196., 0.) + 0.1 * tone(t, 82.4, 1.)) as f32);
            v.push(match t as usize {
                0 | 1 => 0.15 * tone(t, 330., 0.),
                2 | 3 => 0.012 * tone(t, 196., 1.1), // left behind, 22 dB down
                _ => 0.012 * tone(t, 311.1, 0.),     // sung as quietly
            } as f32);
        }
        let write = |name: &str, samples: Vec<f32>| {
            let path = temp.path().join(name);
            write_wav(&path, &AudioBuffer { sample_rate: rate as u32, samples, channels: 1 }, BitDepth::F32, false).unwrap();
            path
        };
        let (voice, music) = (write("voice.wav", v), write("music.wav", b));
        let Contour { mut track, periodicity, .. } = analyse_stem(MediaReader::open(&voice).unwrap()).unwrap();
        let sung = |track: &PitchTrack, from: f64| (0..180).filter(|i| track.at(from + *i as f64 * 0.01).is_some()).count();
        assert!(sung(&track, 0.1) > 170 && sung(&track, 2.1) > 170 && sung(&track, 4.1) > 170, "all of it repeats like a note");
        remove(MediaReader::open(&voice).unwrap(), MediaReader::open(&music).unwrap(), &mut track, &periodicity).unwrap();
        println!("sung {}, left behind {}, sung quietly {}", sung(&track, 0.1), sung(&track, 2.1), sung(&track, 4.1));
        assert!(sung(&track, 0.1) > 170 && sung(&track, 4.1) > 170);
        assert_eq!(sung(&track, 2.1), 0);
    }

    #[test]
    #[ignore="read-only comparison on a supplied vocal and backing stem"]
    fn inspect_reference_stems() {
        let (Some(vocal), Some(backing)) = (std::env::var_os("AMS_PROBE_VOCAL"),
            std::env::var_os("AMS_PROBE_BACKING")) else {
            eprintln!("No diagnostic stems supplied. Set AMS_PROBE_VOCAL and AMS_PROBE_BACKING.");
            return;
        };
        let read = |file:&std::ffi::OsStr|MediaReader::open(Path::new(file)).unwrap();
        let start = std::time::Instant::now();
        let Contour { track: old, periodicity, .. } = analyse_stem(read(&vocal)).unwrap();
        let mut new = old.clone();
        let compare = std::time::Instant::now();
        remove(read(&vocal),read(&backing),&mut new,&periodicity).unwrap();
        println!("reference frames {} -> {}, extra {:.2}s, total {:.2}s",old.voiced_frames(),new.voiced_frames(),
            compare.elapsed().as_secs_f32(),start.elapsed().as_secs_f32());
        let from = std::env::var("AMS_PROBE_FROM").ok().and_then(|s|s.parse::<f64>().ok()).unwrap_or(0.);
        for (start,end) in [(0.,from),(from,from+3.),(from,from+40.),(from+40.,f64::MAX)] {
            let count=|t:&PitchTrack| t.midi.iter().enumerate()
                .filter(|(i,m)|**m>0. && t.time(*i)>=start && t.time(*i)<end).count();
            let lines = [LyricLine {start,end:Some(end.min(old.time(old.len()))),text:String::new()}];
            let judged = |guide:&PitchTrack|score_take(guide,&new,Some(&lines),ScoreOptions::default());
            let (a,b)=(judged(&old),judged(&new));
            println!("{}s..{}s targets {} -> {}, compared {:.2} -> {:.2}, self-probe coverage {:.2} -> {:.2}",
                start,lines[0].end.unwrap(),count(&old),count(&new),a.compared_secs,b.compared_secs,a.coverage,b.coverage);
        }
        for t in (0..30).map(|i|from+i as f64/10.) {
            if old.at(t)!=new.at(t) {println!("{t:.1} s {:?} -> {:?}",old.at(t),new.at(t));}
        }
        assert_eq!(old.len(),new.len());
    }
}
