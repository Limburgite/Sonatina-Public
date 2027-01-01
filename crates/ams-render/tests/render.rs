use ams_core::AudioBuffer;
use ams_media::{decode_all, write_wav, BitDepth};
use ams_project::{AssetKind, ProjectDir};
use ams_render::{render, render_with, Replacement};
use std::path::Path;

fn write(path: &Path, rate: u32, channels: usize, frames: usize, f: impl Fn(usize, usize) -> f32) -> AudioBuffer {
    let mut samples = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        for c in 0..channels {
            samples.push(f(i, c));
        }
    }
    let buf = AudioBuffer { sample_rate: rate, channels, samples };
    write_wav(path, &buf, BitDepth::F32, false).unwrap();
    buf
}

fn sine(i: usize, rate: u32, freq: f32, amp: f32) -> f32 {
    amp * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()
}

/// Null test: a stereo clip at unity gain, centre balance and matching
/// sample rate must come out bit-identical.
#[test]
fn unity_render_is_bit_exact() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("s.wav");
    let buf = write(&src, 48_000, 2, 30_000, |i, c| sine(i, 48_000, 300.0 + 200.0 * c as f32, 0.4));
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let imp = dir.import(&src, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&imp.asset, imp.stats.frames, "t", 0);
    let (mix, report) = render(&dir).unwrap();
    assert_eq!(mix.samples, buf.samples);
    assert_eq!((report.clips_rendered, report.clips_resampled, report.decode_errors), (1, 0, 0));

    // And it survives an export round trip.
    let out = tmp.path().join("mix.wav");
    write_wav(&out, &mix, BitDepth::F32, false).unwrap();
    assert_eq!(decode_all(&out).unwrap().samples, buf.samples);
}

#[test]
fn offset_length_gain_mute_solo_and_mixing() {
    let tmp = tempfile::tempdir().unwrap();
    let a_path = tmp.path().join("a.wav");
    let b_path = tmp.path().join("b.wav");
    // Ramps make every frame unique so offsets are unambiguous.
    let a = write(&a_path, 48_000, 2, 10_000, |i, _| i as f32 / 20_000.0);
    let b = write(&b_path, 48_000, 2, 10_000, |i, _| -(i as f32) / 40_000.0);
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let ia = dir.import(&a_path, AssetKind::Imported).unwrap();
    let ib = dir.import(&b_path, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&ia.asset, 10_000, "a", 0);
    dir.add_track_for_asset(&ib.asset, 10_000, "b", 0);

    {
        let clip = &mut dir.project.tracks[0].clips[0];
        clip.start = 1_000;
        clip.source_offset = 2_500;
        clip.length = 4_000;
        dir.project.tracks[0].gain_db = -6.0;
    }
    let g = 10f32.powf(-6.0 / 20.0);
    let (mix, _) = render(&dir).unwrap();
    assert_eq!(mix.frames(), 10_000);
    for i in [0usize, 999, 1_000, 3_000, 4_999, 5_000, 9_999] {
        let from_a = if (1_000..5_000).contains(&i) { a.samples[(i - 1_000 + 2_500) * 2] * g } else { 0.0 };
        let expect = from_a + b.samples[i * 2];
        assert!((mix.samples[i * 2] - expect).abs() < 1e-6, "frame {i}");
    }

    dir.project.tracks[1].mute = true;
    let (mix, _) = render(&dir).unwrap();
    assert_eq!(mix.frames(), 5_000);
    assert_eq!(mix.samples[999 * 2], 0.0);
    assert!((mix.samples[1_000 * 2] - a.samples[2_500 * 2] * g).abs() < 1e-6);

    dir.project.tracks[1].mute = false;
    dir.project.tracks[1].solo = true;
    let (mix, _) = render(&dir).unwrap();
    assert_eq!(mix.samples, b.samples);
}

#[test]
fn mono_pan_balance_and_fades() {
    let tmp = tempfile::tempdir().unwrap();
    let mono = tmp.path().join("m.wav");
    write(&mono, 48_000, 1, 1_000, |_, _| 0.5);
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let imp = dir.import(&mono, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&imp.asset, 1_000, "m", 0);

    let (mix, _) = render(&dir).unwrap();
    let centre = 0.5 * std::f32::consts::FRAC_1_SQRT_2;
    assert!((mix.samples[200] - centre).abs() < 1e-6 && (mix.samples[201] - centre).abs() < 1e-6);

    dir.project.tracks[0].pan = -1.0;
    let (mix, _) = render(&dir).unwrap();
    assert!((mix.samples[200] - 0.5).abs() < 1e-6 && mix.samples[201].abs() < 1e-6);

    dir.project.tracks[0].pan = 0.0;
    dir.project.tracks[0].clips[0].fade_in = 100;
    dir.project.tracks[0].clips[0].fade_out = 100;
    let (mix, _) = render(&dir).unwrap();
    assert_eq!(mix.samples[0], 0.0);
    assert!((mix.samples[50 * 2] - centre * 0.5).abs() < 1e-6);
    assert!((mix.samples[500 * 2] - centre).abs() < 1e-6);
    assert_eq!(mix.samples[999 * 2], 0.0);
}

/// Audio standing in for an asset plays where the asset would, from the
/// clip's offset, and may run past the clip (an effect tail).
#[test]
fn a_stand_in_replaces_an_asset_and_may_be_longer() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("m.wav");
    write(&src, 48_000, 1, 2_000, |_, _| 0.5);
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let imp = dir.import(&src, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&imp.asset, 2_000, "m", 0);
    {
        let clip = &mut dir.project.tracks[0].clips[0];
        clip.start = 100;
        clip.source_offset = 500;
        clip.length = 1_500;
    }
    // Stereo ramp, 3 000 frames: 1 000 more than the asset.
    let ramp: Vec<f32> = (0..3_000).flat_map(|i| [i as f32 / 3_000.0, -(i as f32) / 3_000.0]).collect();
    let audio = AudioBuffer { sample_rate: 48_000, channels: 2, samples: ramp.clone() };
    let (mix, _) = render_with(&dir, &[Replacement { asset_id: &imp.asset.id, audio: &audio }]).unwrap();
    assert_eq!(mix.frames(), 100 + 2_500);
    assert_eq!(mix.samples[99 * 2], 0.0);
    assert_eq!(mix.samples[100 * 2], ramp[500 * 2]);
    assert_eq!(mix.samples[(100 + 2_499) * 2 + 1], ramp[2_999 * 2 + 1]);
    // Without the stand-in the stored file plays as before.
    assert_eq!(render(&dir).unwrap().0.frames(), 100 + 1_500);
}

#[test]
fn the_master_limiter_reaches_loudness_that_plain_gain_cannot() {
    // A quiet tone with occasional sharp peaks: plain gain is held back by
    // the peaks; the limiter lets the level reach the target.
    let rate = 48_000;
    let spiky = |spike: f32| {
        let mut samples = Vec::new();
        for i in 0..rate as usize * 6 {
            let mut s = sine(i, rate, 220.0, 0.05);
            if i % 24_000 < 48 {
                s += spike;
            }
            samples.extend([s, s]);
        }
        AudioBuffer { sample_rate: rate, channels: 2, samples }
    };
    let original = spiky(0.3);
    let mut plain = original.clone();
    let report = ams_render::normalize(&mut plain, -14.0, -1.0).unwrap();
    assert!(report.limited_by_peak && report.lufs_after.unwrap() < -16.0, "{report:?}");
    let mut limited = original.clone();
    let report = ams_render::master(&mut limited, -14.0, -1.0, true).unwrap();
    assert!((report.lufs_after.unwrap() + 14.0).abs() < 0.3, "{report:?}");
    assert!(report.true_peak_after_dbtp.unwrap() <= -0.95, "{report:?}");
    assert!(report.limiter_db > 2.0 && !report.limited_by_peak, "{report:?}");
    // Spikes 20 dB above the music would need more limiting than allowed:
    // it stops at the cap and says the target was not reached.
    let mut extreme = spiky(0.6);
    let report = ams_render::master(&mut extreme, -14.0, -1.0, true).unwrap();
    assert!(report.limiter_db <= ams_render::MAX_LIMITING_DB + 0.01 && report.limited_by_peak, "{report:?}");
    assert!(report.true_peak_after_dbtp.unwrap() <= -0.95);
}

/// A 44.1 kHz file in a 48 kHz project must keep its duration, level and pitch.
#[test]
fn mismatched_rate_is_resampled() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("cd.wav");
    write(&src, 44_100, 2, 44_100, |i, _| sine(i, 44_100, 1000.0, 0.5));
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let imp = dir.import(&src, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&imp.asset, imp.stats.frames, "cd", 0);
    let (mix, report) = render(&dir).unwrap();
    assert_eq!(report.clips_resampled, 1);
    assert_eq!(mix.frames(), 48_000);
    // Count upward zero crossings in the middle half second: 1 kHz -> 500.
    let left: Vec<f32> = mix.samples.iter().step_by(2).copied().collect();
    let crossings = left[12_000..36_000].windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
    assert_eq!(crossings, 500);
    let peak = left[12_000..36_000].iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((peak - 0.5).abs() < 0.001, "peak {peak}");
}

#[test]
fn fx_regression_short_master_still_limits_peaks() {
    for limit in [false, true] {
        for amp in [0.12, 1.5] {
            let samples: Vec<f32> = (0..5280).flat_map(|i| {
                let x = sine(i, 48000, 997.0, amp);
                [x, -0.5 * x]
            }).collect();
            let mut mix = AudioBuffer { sample_rate: 48000, channels: 2, samples: samples.clone() };
            let report = ams_render::master(&mut mix, -14.0, -1.0, limit).unwrap();
            eprintln!("peak={:?}, limit={limit}, amp={amp}, gain={}", report.true_peak_after_dbtp, report.gain_db);
            assert!(report.lufs_before.is_none());
            assert!(report.true_peak_after_dbtp.unwrap() <= -0.99);
            if amp < 0.5 {
                assert_eq!(samples, mix.samples);
            } else {
                assert!(report.limited_by_peak && report.gain_db < 0.0);
                assert!(mix.samples.chunks_exact(2).all(|s| s[0].abs() < 0.892 && s[0] == -2.0 * s[1]));
            }
        }
    }
}
