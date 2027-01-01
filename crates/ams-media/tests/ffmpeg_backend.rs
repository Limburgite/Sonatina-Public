//! Tests for the FFmpeg fallback. They need an FFmpeg installation (set
//! `AMS_FFMPEG` or have it on PATH) and report themselves as skipped without
//! one, rather than passing vacuously in silence.

use ams_core::AudioBuffer;
use ams_media::ffmpeg::{tools, FfmpegTools};
use ams_media::{decode_all, write_wav, Backend, BitDepth, MediaReader};
use std::path::{Path, PathBuf};
use std::process::Command;

fn ffmpeg() -> Option<&'static FfmpegTools> {
    let found = tools();
    if found.is_none() {
        eprintln!("SKIPPED: FFmpeg not found (set AMS_FFMPEG to run this test)");
    }
    found
}

fn source(dir: &Path, frames: usize) -> (PathBuf, Vec<f32>) {
    let rate = 48_000u32;
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        samples.push(0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin());
        samples.push(0.3 * (2.0 * std::f32::consts::PI * 661.0 * t).sin() + 0.1 * (i as f32 / frames as f32));
    }
    let buf = AudioBuffer { sample_rate: rate, channels: 2, samples };
    let path = dir.join("source.wav");
    write_wav(&path, &buf, BitDepth::I16, false).unwrap();
    // What a lossless 16-bit copy must decode to.
    let quantized = buf.samples.iter().map(|&s| ((s as f64 * 32768.0).round() / 32768.0) as f32).collect();
    (path, quantized)
}

fn transcode(t: &FfmpegTools, input: &Path, output: &Path, args: &[&str]) {
    let out = Command::new(&t.ffmpeg)
        .args(["-v", "error", "-y", "-i"])
        .arg(input)
        .args(args)
        .arg(output)
        .output()
        .unwrap();
    assert!(out.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn lossless_formats_the_built_in_decoder_lacks_are_bit_exact() {
    let Some(t) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (src, expect) = source(dir.path(), 100_000);
    let cases: [(&str, &[&str]); 5] = [
        ("a.w64", &["-c:a", "pcm_s16le"]),
        ("a.au", &["-c:a", "pcm_s16be"]),
        ("a.rf64", &["-c:a", "pcm_s16le", "-f", "wav", "-rf64", "always"]),
        ("a.caf", &["-c:a", "alac"]),
        ("a.wv", &["-c:a", "wavpack"]),
    ];
    for (name, args) in cases {
        let path = dir.path().join(name);
        transcode(t, &src, &path, args);
        let reader = MediaReader::open(&path).unwrap();
        assert_eq!(reader.backend(), Backend::Ffmpeg, "{name}");
        assert!(reader.info().lossless, "{name}: {}", reader.info().codec);
        assert_eq!((reader.info().sample_rate, reader.info().channels), (48_000, 2), "{name}");
        drop(reader);
        let decoded = decode_all(&path).unwrap();
        assert_eq!(decoded.samples.len(), expect.len(), "{name} length");
        assert!(decoded.samples == expect, "{name} samples differ");

        for target in [1usize, 4_097, 77_777, 99_999] {
            let mut reader = MediaReader::open(&path).unwrap();
            reader.seek_frame(target as u64).unwrap();
            let chunk = reader.next_chunk().unwrap().expect("data after seek");
            let n = chunk.len().min(64).min(expect.len() - target * 2);
            assert_eq!(&chunk[..n], &expect[target * 2..target * 2 + n], "{name} seek to {target}");
            assert_eq!(reader.decode_errors(), 0);
        }
    }
}

#[test]
fn opus_decodes_through_ffmpeg_with_the_right_length_and_content() {
    let Some(t) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let (src, expect) = source(dir.path(), 96_000);
    let path = dir.path().join("a.opus");
    transcode(t, &src, &path, &["-c:a", "libopus", "-b:a", "160k"]);

    let reader = MediaReader::open(&path).unwrap();
    assert_eq!(reader.backend(), Backend::Ffmpeg);
    assert_eq!(reader.info().codec, "opus");
    assert!(!reader.info().lossless && reader.info().bits_per_sample.is_none());
    drop(reader);

    let decoded = decode_all(&path).unwrap();
    assert_eq!(decoded.frames(), 96_000, "encoder delay and padding must be trimmed");
    // Lossy, but it has to be the same waveform, in time. Left channel only:
    // the right channel carries a slow ramp, and Opus high-passes near-DC
    // content by design, so it is not expected to survive.
    let (mut err, mut sig) = (0.0f64, 0.0f64);
    for (a, b) in decoded.samples.iter().step_by(2).zip(expect.iter().step_by(2)) {
        err += ((a - b) as f64).powi(2);
        sig += (*b as f64).powi(2);
    }
    let snr = 10.0 * (sig / err).log10();
    println!("Opus 160k left-channel SNR {snr:.1} dB");
    assert!(snr > 30.0, "Opus round trip SNR {snr:.1} dB");

    // Seeking re-decodes deterministically, so it must match exactly.
    let mut reader = MediaReader::open(&path).unwrap();
    reader.seek_frame(50_000).unwrap();
    let chunk = reader.next_chunk().unwrap().unwrap();
    let n = chunk.len().min(256);
    assert_eq!(&chunk[..n], &decoded.samples[100_000..100_000 + n]);
}

#[test]
fn files_neither_backend_can_read_report_both_reasons() {
    let Some(_) = ffmpeg() else { return };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt.mp3");
    std::fs::write(&path, "just some text, not audio\n".repeat(200)).unwrap();
    let err = MediaReader::open(&path).err().expect("must be rejected").to_string();
    assert!(err.contains("built-in decoder") && err.contains("FFmpeg"), "{err}");

    let missing = MediaReader::open(&dir.path().join("nope.wav")).err().unwrap();
    assert!(matches!(missing, ams_core::Error::Io(_)), "missing file is an I/O error, not a format error");
}
