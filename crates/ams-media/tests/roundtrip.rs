use ams_core::AudioBuffer;
use ams_media::{decode_all, write_flac, write_wav, BitDepth, MediaReader};

/// Deterministic stereo test signal: two detuned sines plus a ramp so that
/// channel swaps, offsets and sign errors all show up.
fn signal(rate: u32, frames: usize) -> AudioBuffer {
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        samples.push(0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin());
        samples.push(0.3 * (2.0 * std::f32::consts::PI * 661.0 * t).sin() + 0.1 * (i as f32 / frames as f32));
    }
    AudioBuffer { sample_rate: rate, channels: 2, samples }
}

fn quantized(buf: &AudioBuffer, bits: u32) -> Vec<f32> {
    let scale = (1u64 << (bits - 1)) as f64;
    buf.samples
        .iter()
        .map(|&s| ((s as f64 * scale).round() / scale) as f32)
        .collect()
}

#[test]
fn wav_float_roundtrip_is_bit_exact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f32.wav");
    let src = signal(48_000, 48_000);
    let report = write_wav(&path, &src, BitDepth::F32, false).unwrap();
    assert_eq!(report.clipped_samples, 0);
    let back = decode_all(&path).unwrap();
    assert_eq!(back, src);
}

#[test]
fn wav_int_roundtrips_match_quantized_source() {
    let dir = tempfile::tempdir().unwrap();
    let src = signal(44_100, 30_000);
    for (depth, bits) in [(BitDepth::I16, 16), (BitDepth::I24, 24)] {
        let path = dir.path().join(format!("i{bits}.wav"));
        write_wav(&path, &src, depth, false).unwrap();
        let back = decode_all(&path).unwrap();
        assert_eq!(back.sample_rate, 44_100);
        assert_eq!(back.channels, 2);
        assert_eq!(back.samples, quantized(&src, bits), "{bits}-bit WAV");
    }
}

#[test]
fn flac_roundtrips_are_lossless() {
    let dir = tempfile::tempdir().unwrap();
    let src = signal(44_100, 50_000);
    for (depth, bits) in [(BitDepth::I16, 16), (BitDepth::I24, 24)] {
        let path = dir.path().join(format!("i{bits}.flac"));
        write_flac(&path, &src, depth, false).unwrap();
        let reader = MediaReader::open(&path).unwrap();
        assert_eq!(reader.info().codec, "flac");
        assert!(reader.info().lossless);
        assert_eq!(reader.info().bits_per_sample, Some(bits));
        let back = decode_all(&path).unwrap();
        assert_eq!(back.samples.len(), src.samples.len());
        assert_eq!(back.samples, quantized(&src, bits), "{bits}-bit FLAC");
    }
}

#[test]
fn seek_is_sample_accurate() {
    let dir = tempfile::tempdir().unwrap();
    let src = signal(48_000, 200_000);
    for name in ["seek.wav", "seek.flac"] {
        let path = dir.path().join(name);
        if name.ends_with("wav") {
            write_wav(&path, &src, BitDepth::I16, false).unwrap();
        } else {
            write_flac(&path, &src, BitDepth::I16, false).unwrap();
        }
        let expect = quantized(&src, 16);
        for target in [1usize, 4_095, 4_096, 77_777, 199_999] {
            let mut reader = MediaReader::open(&path).unwrap();
            reader.seek_frame(target as u64).unwrap();
            let chunk = reader.next_chunk().unwrap().expect("data after seek");
            let n = chunk.len().min(64).min(expect.len() - target * 2);
            assert!(n > 0);
            assert_eq!(&chunk[..n], &expect[target * 2..target * 2 + n], "{name} @ {target}");
        }
    }
}

#[test]
fn clipping_is_counted_on_export() {
    let dir = tempfile::tempdir().unwrap();
    let buf = AudioBuffer { sample_rate: 48_000, channels: 1, samples: vec![0.0, 1.5, -2.0, 0.25] };
    let report = write_wav(&dir.path().join("clip.wav"), &buf, BitDepth::I16, false).unwrap();
    assert_eq!(report.clipped_samples, 2);
}

#[test]
fn garbage_is_rejected_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("not-audio.mp3");
    std::fs::write(&path, b"this is definitely not an audio file, just text padding....").unwrap();
    assert!(MediaReader::open(&path).is_err());
}
