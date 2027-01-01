//! End-to-end checks of the separation path against values produced by the
//! unmodified PyTorch model (see scripts/export_htdemucs.py and
//! scripts/reference_separation.py).
//!
//! Needs `AMS_TEST_MODEL` (an exported model package with test vectors) and
//! `AMS_ONNXRUNTIME`; reports itself skipped without them.

use ams_core::AudioBuffer;
use ams_infer::stft::Spectral;
use ams_infer::{Device, ModelPackage, Separator};
use std::path::{Path, PathBuf};

// These integration tests share a machine with the linker, UI and any DAW
// the singer has open. Concurrent full HTDemucs sessions can exhaust the
// system commit limit before ONNX Runtime can allocate attention buffers.
static MODEL_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn package() -> Option<ModelPackage> {
    let (Some(dir), Some(_)) = (std::env::var_os("AMS_TEST_MODEL"), std::env::var_os("AMS_ONNXRUNTIME")) else {
        eprintln!("SKIPPED: set AMS_TEST_MODEL and AMS_ONNXRUNTIME to run this test");
        return None;
    };
    Some(ModelPackage::open(Path::new(&dir)).expect("model package"))
}

fn read_f32(path: PathBuf) -> Vec<f32> {
    std::fs::read(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

fn max_abs_diff(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

fn snr_db(reference: &[f32], got: &[f32]) -> f64 {
    let (mut sig, mut err) = (0.0f64, 0.0f64);
    for (r, g) in reference.iter().zip(got) {
        sig += (*r as f64).powi(2);
        err += ((r - g) as f64).powi(2);
    }
    10.0 * (sig / err).log10()
}

#[test]
fn package_checksums_verify() {
    let Some(pkg) = package() else { return };
    pkg.verify().unwrap();
    assert_eq!(pkg.manifest.sources, ["drums", "bass", "other", "vocals"]);
    assert_eq!(pkg.manifest.license.weights, "UNCLEAR", "the licence caveat must travel with the package");
}

#[test]
fn stft_matches_pytorch() {
    let Some(pkg) = package() else { return };
    let m = &pkg.manifest;
    let vec = pkg.dir.join("testvectors");
    let mix = read_f32(vec.join("mix.f32")); // [1, 2, L]
    let expect = read_f32(vec.join("mag.f32")); // [1, 4, F, T]
    let len = m.segment_samples;
    let sp = Spectral::new(m.nfft, m.hop).unwrap();
    let plane = sp.bins() * sp.frames(len);
    assert_eq!(expect.len(), 4 * plane);
    let mut got = vec![0.0f32; 4 * plane];
    for ch in 0..2 {
        let (re, im) = got[ch * 2 * plane..(ch * 2 + 2) * plane].split_at_mut(plane);
        sp.forward(&mix[ch * len..(ch + 1) * len], re, im).unwrap();
    }
    let peak = expect.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let diff = max_abs_diff(&got, &expect);
    println!("STFT vs PyTorch: max abs diff {diff:.3e} (peak {peak:.2}), SNR {:.1} dB", snr_db(&expect, &got));
    assert!(diff < 1e-4 * peak.max(1.0), "max abs diff {diff}");
}

#[test]
fn one_segment_matches_the_pytorch_model() {
    let _model = MODEL_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pkg) = package() else { return };
    let vec = pkg.dir.join("testvectors");
    let mix = read_f32(vec.join("mix.f32"));
    let expect = read_f32(vec.join("sources.f32")); // [1, S, 2, L]
    let mut sep = Separator::load(&pkg, Device::Cpu, 0).unwrap();
    let got = sep.run_segment(&mix).unwrap();
    let diff = max_abs_diff(&got, &expect);
    let snr = snr_db(&expect, &got);
    println!("segment vs PyTorch: max abs diff {diff:.3e}, SNR {snr:.1} dB");
    assert!(diff < 1e-3, "max abs diff {diff}");
    assert!(snr > 70.0, "SNR {snr}");
}

/// The whole-track procedure: normalisation, segmenting, context padding of
/// the short final segment, triangular overlap-add.
#[test]
fn whole_track_matches_the_reference_tool() {
    let _model = MODEL_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pkg) = package() else { return };
    let vec = pkg.dir.join("testvectors");
    if !vec.join("track_in.f32").exists() {
        eprintln!("SKIPPED: run scripts/reference_separation.py to create the track vectors");
        return;
    }
    let input = read_f32(vec.join("track_in.f32"));
    let expect = read_f32(vec.join("track_out.f32")); // [S][2][N]
    let frames = input.len() / 2;
    let mut sep = Separator::load(&pkg, Device::Cpu, 0).unwrap();
    let mut seen = Vec::new();
    let result = sep
        .separate(&AudioBuffer { sample_rate: 44_100, channels: 2, samples: input.clone() }, |p| {
            seen.push((p.done, p.total));
            true
        })
        .unwrap();
    assert_eq!(result.sample_rate, 44_100);
    assert_eq!(result.report.resampled_from, None);
    let total = seen.last().unwrap().1;
    assert_eq!(seen, (1..=total).map(|d| (d, total)).collect::<Vec<_>>(), "progress counts real segments");
    assert_eq!(result.report.segments, total);

    let mut sum = vec![0.0f32; input.len()];
    for (s, stem) in result.stems.iter().enumerate() {
        assert_eq!(stem.samples.len(), frames * 2);
        // Reference is planar [source][channel][frame]; ours is interleaved.
        let mut reference = vec![0.0f32; frames * 2];
        for ch in 0..2 {
            for i in 0..frames {
                reference[i * 2 + ch] = expect[(s * 2 + ch) * frames + i];
            }
        }
        let diff = max_abs_diff(&stem.samples, &reference);
        let snr = snr_db(&reference, &stem.samples);
        println!("{:<7} vs reference: max abs diff {diff:.3e}, SNR {snr:.1} dB", stem.name);
        assert!(diff < 2e-3, "{}: max abs diff {diff}", stem.name);
        assert!(snr > 60.0, "{}: SNR {snr}", stem.name);
        for (acc, v) in sum.iter_mut().zip(&stem.samples) {
            *acc += v;
        }
    }
    // The stems are estimates, so they only approximately add back up to the
    // mix; report how closely rather than pretend it is exact.
    println!("sum of stems vs input: SNR {:.1} dB", snr_db(&input, &sum));
    println!(
        "{} segments, {:.1} s of audio in {:.1} s on {} ({:.2}x real time)",
        result.report.segments,
        result.report.audio_secs,
        result.report.compute_secs,
        result.report.device,
        result.report.audio_secs / result.report.compute_secs
    );
}

#[test]
fn silence_in_silence_out_and_cancellation() {
    let _model = MODEL_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pkg) = package() else { return };
    let mut sep = Separator::load(&pkg, Device::Cpu, 0).unwrap();
    let silent = AudioBuffer { sample_rate: 44_100, channels: 2, samples: vec![0.0; 44_100 * 2] };
    let out = sep.separate(&silent, |_| true).unwrap();
    assert_eq!(out.report.segments, 0, "no model run for digital silence");
    assert!(out.stems.iter().all(|s| s.samples.iter().all(|v| *v == 0.0)));

    let noisy = AudioBuffer {
        sample_rate: 44_100,
        channels: 2,
        samples: (0..44_100u64 * 2 * 20).map(|i| ((i * 7919) % 2000) as f32 / 4000.0 - 0.25).collect(),
    };
    let mut calls = 0;
    let err = sep.separate(&noisy, |_| {
        calls += 1;
        false
    });
    assert!(err.is_err() && calls == 1, "cancelling after the first segment stops the run");
}

/// Which accelerators reproduce the CPU result with the loaded runtime.
/// Informational (prints a verdict per adapter); the hard guarantee is that
/// `Separator::load` refuses any device that fails this check.
#[test]
fn accelerators_are_checked_against_the_cpu() {
    let _model = MODEL_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pkg) = package() else { return };
    for device in [Device::DirectMl(None), Device::DirectMl(Some(0)), Device::DirectMl(Some(1))] {
        match Separator::check_device(&pkg, device) {
            Ok(err) => {
                let verdict = if err < 1e-2 { "matches the CPU" } else { "WRONG RESULT" };
                println!("{:<12} relative error {err:.2e}: {verdict}", device.name());
                assert_eq!(Separator::load(&pkg, device, 0).is_ok(), err < 1e-2, "load must follow the check");
            }
            Err(e) => println!("{:<12} unavailable: {e}", device.name()),
        }
    }
}
