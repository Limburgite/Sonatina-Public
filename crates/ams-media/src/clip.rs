//! Cutting a stretch of audio out of any media file (the audio track of a
//! video included). The source is only read.

use crate::MediaReader;
use ams_core::{AudioBuffer, Error, Result};
use std::path::Path;

/// Decode the audio between `start_secs` and `end_secs` (end of file if
/// `None`), sample-accurately, at the file's own rate and channel layout.
pub fn extract_clip(path: &Path, start_secs: f64, end_secs: Option<f64>) -> Result<AudioBuffer> {
    if start_secs < 0.0 || end_secs.map_or(false, |e| e <= start_secs) {
        return Err(Error::Invalid("the clip must start at or after 0 and end after it starts".into()));
    }
    let mut reader = MediaReader::open(path)?;
    let info = reader.info().clone();
    let channels = info.channels as usize;
    let first = (start_secs * info.sample_rate as f64).round() as u64;
    let wanted = end_secs.map(|e| ((e * info.sample_rate as f64).round() as u64 - first) as usize * channels);
    if first > 0 {
        reader.seek_frame(first)?;
    }
    let mut samples = Vec::new();
    while let Some(chunk) = reader.next_chunk()? {
        samples.extend_from_slice(chunk);
        if wanted.map_or(false, |w| samples.len() >= w) {
            break;
        }
    }
    if let Some(w) = wanted {
        samples.truncate(w);
    }
    if samples.is_empty() {
        return Err(Error::Invalid("the selected range lies beyond the end of the file".into()));
    }
    Ok(AudioBuffer { sample_rate: info.sample_rate, channels, samples })
}

/// Linear fade in and out, in place. Fades longer than half the clip are
/// shortened to half.
pub fn apply_fades(clip: &mut AudioBuffer, fade_in_secs: f64, fade_out_secs: f64) {
    let frames = clip.frames();
    let ch = clip.channels.max(1);
    let len = |secs: f64| ((secs.max(0.0) * clip.sample_rate as f64).round() as usize).min(frames / 2);
    let (fade_in, fade_out) = (len(fade_in_secs), len(fade_out_secs));
    for i in 0..fade_in {
        let g = i as f32 / fade_in as f32;
        clip.samples[i * ch..(i + 1) * ch].iter_mut().for_each(|s| *s *= g);
    }
    for i in 0..fade_out {
        let g = i as f32 / fade_out as f32;
        let frame = frames - 1 - i;
        clip.samples[frame * ch..(frame + 1) * ch].iter_mut().for_each(|s| *s *= g);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{write_flac, write_wav, BitDepth};

    #[test]
    fn clips_are_sample_accurate_and_leave_the_source_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rate = 44_100u32;
        // Every frame is unique: left counts up, right counts down.
        let frames = rate as usize * 3;
        let samples: Vec<f32> = (0..frames).flat_map(|i| [i as f32 / frames as f32, -(i as f32) / frames as f32]).collect();
        let source = AudioBuffer { sample_rate: rate, channels: 2, samples };
        for name in ["a.wav", "a.flac"] {
            let path = dir.path().join(name);
            if name.ends_with("wav") {
                write_wav(&path, &source, BitDepth::F32, false).unwrap();
            } else {
                write_flac(&path, &source, BitDepth::I24, false).unwrap();
            }
            let before = std::fs::read(&path).unwrap();
            let clip = extract_clip(&path, 0.5, Some(1.25)).unwrap();
            assert_eq!((clip.sample_rate, clip.channels, clip.frames()), (rate, 2, 33_075), "{name}");
            let expect_first = 22_050.0 / frames as f32;
            assert!((clip.samples[0] - expect_first).abs() < 1e-6, "{name}: starts at frame 22050");
            assert!((clip.samples[1] + expect_first).abs() < 1e-6, "{name}: channels kept in order");
            let tail = extract_clip(&path, 2.5, None).unwrap();
            assert_eq!(tail.frames(), rate as usize / 2, "{name}: to the end of the file");
            assert_eq!(extract_clip(&path, 0.0, None).unwrap().frames(), frames);
            assert_eq!(extract_clip(&path, 2.9, Some(10.0)).unwrap().frames(), 4_410, "{name}: end past the file is clamped");
            assert!(extract_clip(&path, 5.0, Some(6.0)).is_err(), "{name}: nothing there");
            assert!(extract_clip(&path, 1.0, Some(1.0)).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), before, "{name}: source untouched");
        }
    }

    #[test]
    fn fades() {
        let mut clip = AudioBuffer { sample_rate: 1000, channels: 2, samples: vec![1.0; 2000] };
        apply_fades(&mut clip, 0.1, 0.2);
        assert_eq!(clip.samples[0], 0.0);
        assert!((clip.samples[50 * 2] - 0.5).abs() < 1e-6);
        assert_eq!(clip.samples[500 * 2], 1.0);
        assert!((clip.samples[899 * 2 + 1] - 0.5).abs() < 1e-6);
        assert_eq!(clip.samples[1999], 0.0);
        // Over-long fades meet in the middle instead of overlapping.
        let mut short = AudioBuffer { sample_rate: 1000, channels: 1, samples: vec![1.0; 100] };
        apply_fades(&mut short, 5.0, 5.0);
        assert!(short.samples.iter().all(|s| *s <= 1.0 && *s >= 0.0));
        assert_eq!(short.samples[0], 0.0);
    }
}
