//! The reference melody: the pitch curve of the original singer, taken from
//! the separated vocal stem. It is what the singer is shown as a guide and
//! what a take is scored against.
//!
//! This is an estimate (`Provenance::Estimated`): separation leaves residue,
//! harmonies overlap the lead, and a pitch tracker can land an octave off.
//! The curve is therefore chosen over the whole song at once, not moment by
//! moment as the live display has to (see `ams_dsp::contour`).
//! How sure each note is (against the next best reading of the recording) is
//! stored with it, and the average over voiced frames.

use ams_core::{Analysis, Provenance, Result};
use ams_dsp::contour::{Contour, ContourTracker};
use ams_dsp::pitch::{default_level_floor, PitchTrack, HOP_SECS};
use ams_project::{Asset, ProjectDir};

pub const MELODY_ANALYZER: &str = "ams-sing.melody-yin";
/// 6: followed over the whole song. 7: ends where the singer stops, not
/// where the reverb does.
pub const MELODY_VERSION: u32 = 7;
mod spill;
mod tail;
/// Voiced stretches shorter than this are treated as tracker noise.
const MIN_NOTE_SECS: f64 = 0.08;

/// Pitch curve of a (vocal) asset, from cache when available.
pub fn reference_melody(dir: &ProjectDir, vocal: &Asset) -> Result<Analysis<PitchTrack>> {
    if let Some(cached) = dir.cached_analysis::<PitchTrack>(vocal, MELODY_ANALYZER, MELODY_VERSION) {
        return Ok(cached);
    }
    let Contour { mut track, periodicity, .. } = analyse_stem(dir.open_asset(vocal)?)?;
    // Only model-derived, synchronous stems of the same source and model.
    // User-supplied solo vocals and independent backing files stay untouched.
    if let Some(origin) = vocal.derived.as_ref().filter(|d| d.process=="separation" && d.output=="vocals") {
        if let Some(backing) = dir.project.assets.iter().find(|a| a.derived.as_ref().is_some_and(|d|
            d.output=="accompaniment" && d.process==origin.process && d.from==origin.from &&
            d.model_sha256==origin.model_sha256 && d.model==origin.model && d.params==origin.params)
            && dir.asset_path(a).is_file()) {
            spill::remove(dir.open_asset(vocal)?,dir.open_asset(backing)?,&mut track,&periodicity)?;
        }
    }
    let voiced: Vec<f32> = track.midi.iter().zip(&track.confidence).filter(|(m, _)| **m > 0.0).map(|(_, c)| *c).collect();
    let confidence = (!voiced.is_empty()).then(|| voiced.iter().sum::<f32>() / voiced.len() as f32);
    let analysis = Analysis {
        analyzer: MELODY_ANALYZER.to_string(),
        analyzer_version: MELODY_VERSION,
        provenance: Provenance::Estimated,
        confidence,
        data: track,
    };
    dir.store_analysis(vocal, &analysis)?;
    Ok(analysis)
}

fn analyse_stem(mut reader: ams_media::MediaReader) -> Result<Contour> {
    let info = reader.info().clone();
    let channels = info.channels as usize;
    let mut tracker = ContourTracker::new(info.sample_rate, HOP_SECS)?;
    let mut mono = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        mono.clear();
        mono.extend(chunk.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32));
        tracker.push(&mono);
    }
    // Separation residue sits well below the lead vocal; gate relative to it.
    let mut contour = tracker.finish(|levels| {
        let mut active: Vec<_> = levels.iter().copied().filter(|r| *r >= default_level_floor()).collect();
        vocal_floor(&mut active)
    });
    bridge_dropouts(&mut contour.track);
    tail::cut(&mut contour.track, &contour.levels);
    contour.track = contour.track.cleaned(MIN_NOTE_SECS);
    Ok(contour)
}

// A single loud consonant should not gate the entire quiet verse.
fn vocal_floor(active: &mut [f32]) -> f32 {
    if active.is_empty() { return default_level_floor(); }
    let loudest = active.iter().copied().fold(0.0, f32::max);
    let i = (active.len() - 1) * 95 / 100;
    let upper = *active.select_nth_unstable_by(i, f32::total_cmp).1;
    // 33 dB below the loud singing: a quiet verse is that far down, and what
    // the separation leaves behind is mostly further.
    default_level_floor().max(loudest.min(upper) * 0.022387211)
}

// Interpolate only gaps of at most 30 ms between stable, matching pitches.
// Do this before minimum-duration pruning, and keep measured confidence.
fn bridge_dropouts(track: &mut PitchTrack) {
    let m = &mut track.midi;
    let mut i = 2;
    while i + 1 < m.len() {
        if m[i] > 0.0 { i += 1; continue; }
        let start = i;
        while i < m.len() && m[i] == 0.0 { i += 1; }
        if i - start > 3 || i + 1 >= m.len() { continue; }
        let (a,b) = (m[start - 1], m[i]);
        if a > 0.0 && b > 0.0 && (b - a).abs() < 0.7 &&
           (a - m[start - 2]).abs() < 0.5 && (b - m[i + 1]).abs() < 0.5 {
            for j in start..i {
                m[j] = a + (b - a) * (j + 1 - start) as f32 / (i + 1 - start) as f32;
            }
        }
    }
}

#[test]
fn preserves_quiet_vocals_and_real_breaks() {
    let mut levels = vec![0.012; 100];
    levels[70] = 0.95;
    assert!(vocal_floor(&mut levels) < 0.012);
    let mut t = PitchTrack { midi: vec![60.,60.,0.,0.,60.,60.,0.,72.,72.,0.,0.,0.,0.,72.,72.], ..Default::default() };
    bridge_dropouts(&mut t);
    assert_eq!(t.midi, [60.,60.,60.,60.,60.,60.,0.,72.,72.,0.,0.,0.,0.,72.,72.]);
}

/// A chorus with a second voice under the lead, a verse 30 dB quieter, and
/// a rest in which the separation left a trace of an instrument.
#[test]
fn the_reference_is_the_lead_through_harmonies_and_quiet_verses() {
    let rate = 44_100u32;
    let tone = |t: f64, hz: f64| (1..=12).map(|h| 0.67f64.powi(h - 1) * (std::f64::consts::TAU * hz * h as f64 * t).sin()).sum::<f64>() * 0.15;
    let samples = (0..rate as usize * 6).map(|i| {
        let t = i as f64 / rate as f64;
        (match t as usize {
            0 | 1 => tone(t, 330.0) + 0.4 * tone(t, 247.5),
            2 | 3 => 0.0316 * tone(t, 262.0),
            _ => 0.003 * tone(t, 196.0),
        }) as f32
    }).collect();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("voice.wav");
    ams_media::write_wav(&file, &ams_core::AudioBuffer { sample_rate: rate, channels: 1, samples }, ams_media::BitDepth::F32, false).unwrap();
    let track = analyse_stem(ams_media::MediaReader::open(&file).unwrap()).unwrap().track;
    let right = |from: f64, midi: f32| (0..180).filter(|i| track.at(from + *i as f64 * 0.01).is_some_and(|m| (m - midi).abs() < 0.3)).count();
    assert!(right(0.1, 64.02) > 170, "the lead, not the period it shares with the second voice: {}", right(0.1, 64.02));
    assert!(right(2.1, 60.02) > 170, "the quiet verse: {}", right(2.1, 60.02));
    assert!((0..180).all(|i| track.at(4.1 + i as f64 * 0.01).is_none()), "no melody in the rest");
}

/// What is stored of a song and made from its melody has to be made again
/// when the melody is: raise the three together.
#[test]
fn what_is_made_from_the_melody_is_as_new_as_the_melody() {
    assert_eq!((MELODY_VERSION, crate::range::RANGE_VERSION, crate::words::WORDS_VERSION), (7, 5, 6));
}
