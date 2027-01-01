//! Stems written as files. The tests that run the separation model need
//! `AMS_TEST_MODEL` (an exported model package) and `AMS_ONNXRUNTIME`, and
//! report themselves skipped without them; the rest run anywhere.

use ams_core::AudioBuffer;
use ams_dsp::{to_stereo, StreamResampler};
use std::f64::consts::TAU as TAU64;
use ams_infer::{Device, ModelPackage};
use ams_media::{decode_all, write_wav, BitDepth, MediaReader};
use ams_project::{AssetKind, Derivation, ProjectDir};
use ams_stems::export::{export, stored_parts, Parts, Split, Stage, WavFormat};
use std::f32::consts::TAU;
use std::path::Path;

/// How far the files may add up away from the song: each 24-bit file is
/// rounded by at most half a step (6e-8), and the subtraction in 32-bit
/// float adds a little more. 1e-5 is -100 dB of full scale.
const SUM_TOLERANCE: f32 = 1e-5;

fn package() -> Option<ModelPackage> {
    let (Some(dir), Some(_)) = (std::env::var_os("AMS_TEST_MODEL"), std::env::var_os("AMS_ONNXRUNTIME")) else {
        eprintln!("SKIPPED: set AMS_TEST_MODEL and AMS_ONNXRUNTIME to run this test");
        return None;
    };
    Some(ModelPackage::open(Path::new(&dir)).expect("model package"))
}

/// A short song of four kinds of sound: a bass line, drum hits, a sung-like
/// line with vibrato and a sustained chord, `secs` long, stereo.
fn test_song(rate: u32, secs: f32) -> AudioBuffer {
    let frames = (rate as f32 * secs) as usize;
    let mut seed = 0x1234_5678u32;
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let noise = seed as f32 / u32::MAX as f32 - 0.5;
        let beat = (t * 2.0).fract();
        let kick = (TAU * (50.0 + 90.0 * (-beat * 30.0).exp()) * beat).sin() * (-beat * 12.0).exp();
        let hat = noise * (-((t * 4.0 + 0.5).fract()) * 40.0).exp();
        let bass_f = if (t / 2.0) as u32 % 2 == 0 { 55.0 } else { 73.4 };
        let bass = (TAU * bass_f * t).sin() + 0.3 * (TAU * 2.0 * bass_f * t).sin();
        let note = [220.0, 246.9, 261.6, 293.7][(t * 1.5) as usize % 4];
        let pitch = note * (1.0 + 0.01 * (TAU * 5.5 * t).sin());
        let voice: f32 = (1..8).map(|h| (TAU * pitch * h as f32 * t).sin() / h as f32 * if h == 3 { 1.8 } else { 1.0 }).sum();
        let pad = (TAU * 130.8 * t).sin() + (TAU * 164.8 * t).sin() + (TAU * 196.0 * t).sin();
        let mix = 0.35 * kick + 0.15 * hat + 0.18 * bass + 0.10 * voice + 0.05 * pad;
        samples.push(mix);
        samples.push(0.9 * mix + 0.05 * hat);
    }
    AudioBuffer { sample_rate: rate, channels: 2, samples }
}

fn stereo_at(audio: &AudioBuffer, rate: u32) -> Vec<f32> {
    let mut stereo = Vec::new();
    to_stereo(&audio.samples, audio.channels, &mut stereo);
    if audio.sample_rate == rate {
        return stereo;
    }
    let mut rs = StreamResampler::new(audio.sample_rate, rate, 2).unwrap();
    let mut out = Vec::new();
    rs.push(&stereo, &mut out).unwrap();
    rs.finish(&mut out).unwrap();
    out
}

/// Decode every file of an export and add them up; also checks each file's
/// rate, channels and storage.
fn sum_of(files: &[ams_stems::export::StemFile], rate: u32, bits: u32, float: bool) -> Vec<f32> {
    let mut sum: Vec<f32> = Vec::new();
    for file in files {
        let info = MediaReader::open(&file.path).unwrap().info().clone();
        assert_eq!((info.sample_rate, info.channels), (rate, 2), "{}", file.path.display());
        assert_eq!(info.bits_per_sample, Some(bits), "{}", file.path.display());
        assert_eq!(info.codec.starts_with("pcm_f"), float, "{}", file.path.display());
        let audio = decode_all(&file.path).unwrap();
        if sum.is_empty() {
            sum = audio.samples;
        } else {
            assert_eq!(audio.samples.len(), sum.len(), "every file is as long as the song");
            sum.iter_mut().zip(&audio.samples).for_each(|(s, a)| *s += a);
        }
    }
    sum
}

fn max_diff(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    names.sort();
    names
}

fn file_name(part: &str) -> String {
    format!("夜航 - {part}")
}

/// The folder is hidden in Explorer (never, elsewhere).
fn hidden(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        std::fs::metadata(path).map_or(false, |m| m.file_attributes() & 0x2 != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

#[test]
fn four_stems_add_up_to_the_song() {
    let Some(package) = package() else { return };
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("Works");
    let song = test_song(48_000, 7.0);
    let mut ticks = 0;
    let mut writing = Vec::new();
    let exported = export(
        &song,
        Parts::Model { package: &package, device: Device::Cpu, threads: 0 },
        Split::Four,
        WavFormat { sample_rate: 48_000, depth: BitDepth::I24 },
        &parent,
        "夜航 - Stems",
        file_name,
        |stage| {
            match stage {
                Stage::Separating { .. } => ticks += 1,
                Stage::Writing { done, total } => writing.push((done, total)),
            }
            true
        },
    )
    .unwrap();
    let report = exported.report.as_ref().expect("the model ran");
    assert_eq!(ticks, report.segments);
    assert_eq!(report.resampled_from, Some(48_000));
    assert_eq!(writing, [(0, 4), (1, 4), (2, 4), (3, 4), (4, 4)]);

    // One folder, named as asked, with the four files in it; no working
    // folder left beside it.
    assert_eq!(exported.folder, parent.join("夜航 - Stems"));
    assert_eq!(entries(&parent), ["夜航 - Stems"]);
    assert_eq!(entries(&exported.folder), ["夜航 - bass.wav", "夜航 - drums.wav", "夜航 - other.wav", "夜航 - vocals.wav"]);
    assert_eq!(exported.files.iter().map(|f| f.part.as_str()).collect::<Vec<_>>(), ["vocals", "drums", "bass", "other"]);
    assert!(exported.files.iter().all(|f| f.path.parent() == Some(exported.folder.as_path()) && f.path.is_file()));
    assert!((exported.secs - 7.0).abs() < 1e-6);

    // Put back together, the files are the song.
    let sum = sum_of(&exported.files, 48_000, 24, false);
    let diff = max_diff(&sum, &song.samples);
    let unassigned = exported.unassigned_db.expect("measured");
    println!("four stems: sum differs from the song by at most {diff:.2e}; the model assigned no stem to {unassigned:.1} dB of the song");
    assert!(diff <= SUM_TOLERANCE, "sum differs from the song by {diff}");

    // And the model did split it: more than one part carries real sound.
    let loud = exported.files.iter().filter(|f| f.peak_dbfs.map_or(false, |p| p > -40.0)).count();
    assert!(loud >= 2, "peaks {:?}", exported.files.iter().map(|f| f.peak_dbfs).collect::<Vec<_>>());

    // The model's parts sit in time with the song. The files add up to the
    // song whatever the parts hold (the last one is the rest), so this is
    // checked on its own: vocals, drums and bass together line up with the
    // song to well under a sample, though they went to the model's 44.1 kHz
    // and back. A part even one sample late would show here.
    let separated = sum_of(&exported.files[..3], 48_000, 24, false);
    let lag = fractional_lag(&separated, &song.samples);
    println!("four stems: the separated parts lag the song by {lag:+.3} samples");
    assert!(lag.abs() < 0.2, "the separated parts are {lag:+.3} samples off the song");
    // And what the model assigned to none of its stems is small: a part out
    // of time would leave much of the song in it.
    assert!(unassigned < -20.0, "{unassigned:.1} dB of the song unassigned");
}

/// Where `a` lines up best with `b`, in samples (positive: `a` is late),
/// from the peak of their cross-correlation, refined between samples.
/// Both are interleaved stereo of the same length.
fn fractional_lag(a: &[f32], b: &[f32]) -> f64 {
    let frames = a.len().min(b.len()) / 2;
    let edge = 2_000;
    let corr = |lag: i64| -> f64 {
        (edge..frames - edge)
            .map(|i| {
                let j = (i as i64 - lag) as usize;
                a[2 * i] as f64 * b[2 * j] as f64 + a[2 * i + 1] as f64 * b[2 * j + 1] as f64
            })
            .sum()
    };
    let c: Vec<f64> = (-4..=4).map(corr).collect();
    let best = (0..c.len()).max_by(|&x, &y| c[x].total_cmp(&c[y])).unwrap();
    assert!(best > 0 && best < c.len() - 1, "no clear peak within 4 samples: {c:?}");
    let (l, m, r) = (c[best - 1], c[best], c[best + 1]);
    (best as f64 - 4.0) + 0.5 * (l - r) / (l - 2.0 * m + r)
}

/// A sung-like line: six harmonics of 233 Hz, slowly swelling.
fn voice_at(t: f64) -> f64 {
    let swell = 1.0 + 0.3 * (TAU64 * 3.0 * t).sin();
    swell * (1..=6).map(|h| (TAU64 * 233.0 * h as f64 * t + h as f64).sin() / h as f64).sum::<f64>()
}

/// The band under it: bass, a chord tone and two bright partials.
fn band_at(t: f64) -> f64 {
    0.5 * (TAU64 * 55.0 * t).sin() + 0.3 * (TAU64 * 110.5 * t + 1.0).sin() + 0.2 * (TAU64 * 1975.0 * t).sin() + 0.1 * (TAU64 * 5100.0 * t + 2.0).sin()
}

/// `part` as stereo at `rate`, `secs` long, `delay` samples late, fading in
/// and out over 30 ms (so neither end needs care). Everything is below
/// 6 kHz: inside the band of every rate used, so a resampled copy of it is
/// the same function of time.
fn render(part: fn(f64) -> f64, rate: u32, secs: f64, delay: f64, right: f64) -> AudioBuffer {
    let frames = (rate as f64 * secs).round() as usize;
    let fade = 0.03;
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = (i as f64 - delay) / rate as f64;
        let envelope = if t <= 0.0 || t >= secs {
            0.0
        } else {
            let edge = (t.min(secs - t) / fade).min(1.0);
            0.5 - 0.5 * (std::f64::consts::PI * edge).cos()
        };
        let v = 0.2 * envelope * part(t);
        samples.push(v as f32);
        samples.push((v * right) as f32);
    }
    AudioBuffer { sample_rate: rate, channels: 2, samples }
}

/// How far `got` is from `want`, relative to `want`, in dB, leaving out the
/// first and last 50 ms.
fn error_db(got: &[f32], want: &[f32], rate: u32) -> f64 {
    assert_eq!(got.len(), want.len());
    let edge = (rate as usize / 20) * 2;
    let (mut err, mut sig) = (0.0f64, 0.0f64);
    for (g, w) in got[edge..got.len() - edge].iter().zip(&want[edge..want.len() - edge]) {
        err += (*g as f64 - *w as f64).powi(2);
        sig += (*w as f64).powi(2);
    }
    10.0 * (err / sig).log10()
}

#[test]
fn parts_stay_in_time_with_the_song() {
    // A song of two known parts at 44.1 kHz, its vocals stored, written at
    // another rate. Both files are compared with the parts drawn directly
    // at the output rate, not with a copy of the export's own resampling,
    // so a part or the song shifted against the other cannot pass. (The
    // resampler leaves a known lag of a fraction of a sample, the same for
    // song and parts; the expected parts carry it too.)
    for (rate, depth) in [(48_000, BitDepth::I24), (96_000, BitDepth::F32)] {
        let tmp = tempfile::tempdir().unwrap();
        let secs = 2.0;
        let voice = render(voice_at, 44_100, secs, 0.0, 0.8);
        let band = render(band_at, 44_100, secs, 0.0, 1.1);
        let song = AudioBuffer { sample_rate: 44_100, channels: 2, samples: voice.samples.iter().zip(&band.samples).map(|(v, b)| v + b).collect() };
        let exported = export(&song, Parts::Stored(vec![("vocals".into(), voice)]), Split::Two, WavFormat { sample_rate: rate, depth }, tmp.path(), "Song - Stems", |p| p.to_string(), |_| true).unwrap();
        let lag = StreamResampler::residual_lag(44_100, rate);
        let vocals = decode_all(&exported.files[0].path).unwrap();
        let rest = decode_all(&exported.files[1].path).unwrap();
        let vocals_db = error_db(&vocals.samples, &render(voice_at, rate, secs, lag, 0.8).samples, rate);
        let rest_db = error_db(&rest.samples, &render(band_at, rate, secs, lag, 1.1).samples, rate);
        println!("{rate} Hz: vocals {vocals_db:.1} dB, the rest {rest_db:.1} dB off the parts drawn at that rate");
        assert!(vocals_db < -60.0 && rest_db < -60.0, "{rate} Hz: vocals {vocals_db:.1} dB, rest {rest_db:.1} dB");

        // A part one sample out of time is far off: the check can tell.
        let late = render(band_at, rate, secs, lag + 1.0, 1.1);
        assert!(error_db(&rest.samples, &late.samples, rate) > -40.0);
    }
}

#[test]
fn stems_at_another_rate_still_add_up() {
    let Some(package) = package() else { return };
    let tmp = tempfile::tempdir().unwrap();
    // Mono at 44.1 kHz, written as 32-bit float at 96 kHz.
    let stereo = test_song(44_100, 4.0);
    let song = AudioBuffer { sample_rate: 44_100, channels: 1, samples: stereo.samples.chunks_exact(2).map(|f| f[0]).collect() };
    let exported = export(
        &song,
        Parts::Model { package: &package, device: Device::Cpu, threads: 0 },
        Split::Two,
        WavFormat { sample_rate: 96_000, depth: BitDepth::F32 },
        tmp.path(),
        "Mono",
        |part| part.to_string(),
        |_| true,
    )
    .unwrap();
    assert_eq!(exported.report.as_ref().unwrap().resampled_from, None);
    assert_eq!(exported.files.iter().map(|f| f.part.as_str()).collect::<Vec<_>>(), ["vocals", "accompaniment"]);
    assert!(exported.files.iter().all(|f| f.float));
    let sum = sum_of(&exported.files, 96_000, 32, true);
    let expected = stereo_at(&song, 96_000);
    let diff = max_diff(&sum, &expected);
    println!("two stems at 96 kHz: sum differs from the resampled song by at most {diff:.2e}");
    assert!(diff <= SUM_TOLERANCE, "sum differs from the song by {diff}");
}

#[test]
fn cancel_leaves_nothing_behind() {
    // While the model runs.
    if let Some(package) = package() {
        let tmp = tempfile::tempdir().unwrap();
        let song = test_song(44_100, 12.0);
        let result = export(
            &song,
            Parts::Model { package: &package, device: Device::Cpu, threads: 0 },
            Split::Four,
            WavFormat { sample_rate: 48_000, depth: BitDepth::I24 },
            tmp.path(),
            "Song - Stems",
            file_name,
            |stage| !matches!(stage, Stage::Separating { done: 1, .. }),
        );
        assert!(result.is_err());
        assert!(entries(tmp.path()).is_empty(), "left behind: {:?}", entries(tmp.path()));
    }

    // While the files are being written, at every point: after the first
    // file, before the last and after the last (just before the rename).
    let song = test_song(44_100, 2.0);
    for stop_at in 1..=2 {
        let tmp = tempfile::tempdir().unwrap();
        let vocals = AudioBuffer { sample_rate: 44_100, channels: 2, samples: song.samples.iter().map(|v| v * 0.3).collect() };
        let mut seen_files = false;
        let result = export(
            &song,
            Parts::Stored(vec![("vocals".into(), vocals)]),
            Split::Two,
            WavFormat { sample_rate: 48_000, depth: BitDepth::I24 },
            tmp.path(),
            "Song - Stems",
            file_name,
            |stage| match stage {
                Stage::Writing { done, .. } if done == stop_at => {
                    // Files were really written before the cancel.
                    let work: Vec<_> = std::fs::read_dir(tmp.path()).unwrap().filter_map(|e| e.ok()).collect();
                    seen_files = work.iter().any(|w| std::fs::read_dir(w.path()).map_or(false, |mut rd| rd.next().is_some()));
                    false
                }
                _ => true,
            },
        );
        assert!(result.is_err());
        assert!(seen_files, "the cancel came after a file was written");
        assert!(entries(tmp.path()).is_empty(), "left behind: {:?}", entries(tmp.path()));
    }
}

#[test]
fn stored_vocals_make_two_stems_without_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let song = test_song(44_100, 3.0);
    let vocals = AudioBuffer { sample_rate: 44_100, channels: 2, samples: song.samples.iter().enumerate().map(|(i, v)| v * (0.2 + 0.1 * (i % 7) as f32 / 7.0)).collect() };
    let mut working = Vec::new();
    let exported = export(
        &song,
        Parts::Stored(vec![("vocals".into(), vocals.clone())]),
        Split::Two,
        WavFormat { sample_rate: 48_000, depth: BitDepth::I24 },
        tmp.path(),
        "Song - Stems",
        |part| format!("Song - {part}"),
        |stage| {
            if stage == (Stage::Writing { done: 1, total: 2 }) {
                working = std::fs::read_dir(tmp.path()).unwrap().filter_map(|e| e.ok()).map(|e| (e.file_name().to_string_lossy().into_owned(), hidden(&e.path()))).collect();
            }
            true
        },
    )
    .unwrap();
    // While the files were written: one working folder, which says whose it
    // is and is hidden; afterwards only the finished folder, visible.
    assert_eq!(working.len(), 1, "{working:?}");
    assert!(working[0].0.starts_with(&format!(".Sonatina-stems-{}-", std::process::id())), "{working:?}");
    assert!(working[0].1 || !cfg!(windows), "the working folder is hidden");
    assert_eq!(entries(tmp.path()), ["Song - Stems"]);
    assert!(!hidden(&exported.folder), "the finished folder is not hidden");
    assert!(exported.report.is_none() && exported.unassigned_db.is_none());
    let sum = sum_of(&exported.files, 48_000, 24, false);
    assert!(max_diff(&sum, &stereo_at(&song, 48_000)) <= SUM_TOLERANCE);
    // The vocals are written as they were stored.
    let written = decode_all(&exported.files[0].path).unwrap();
    assert!(max_diff(&written.samples, &stereo_at(&vocals, 48_000)) <= 1e-6);
}

#[test]
fn a_part_over_full_scale_is_written_as_float() {
    let tmp = tempfile::tempdir().unwrap();
    let song = test_song(48_000, 1.0);
    let loud = AudioBuffer { sample_rate: 48_000, channels: 2, samples: song.samples.iter().map(|v| v * 3.0).collect() };
    let exported = export(
        &song,
        Parts::Stored(vec![("vocals".into(), loud)]),
        Split::Two,
        WavFormat { sample_rate: 48_000, depth: BitDepth::I24 },
        tmp.path(),
        "Loud",
        |part| part.to_string(),
        |_| true,
    )
    .unwrap();
    // The vocals go over; the rest (song minus three times the song) too.
    assert!(exported.files.iter().all(|f| f.float && f.peak_dbfs.unwrap() > 0.0), "{:?}", exported.files);
    let sum = sum_of(&exported.files, 48_000, 32, true);
    assert!(max_diff(&sum, &song.samples) <= SUM_TOLERANCE);

    // A quiet part stays 24-bit beside a loud one.
    let tmp = tempfile::tempdir().unwrap();
    let quiet = AudioBuffer { sample_rate: 48_000, channels: 2, samples: song.samples.iter().map(|v| v * 0.1).collect() };
    let exported = export(&song, Parts::Stored(vec![("vocals".into(), quiet)]), Split::Two, WavFormat { sample_rate: 48_000, depth: BitDepth::I24 }, tmp.path(), "Quiet", |p| p.to_string(), |_| true).unwrap();
    assert!(exported.files.iter().all(|f| !f.float));
}

#[test]
fn silence_and_empty_songs() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("Works");
    let empty = AudioBuffer { sample_rate: 44_100, channels: 2, samples: Vec::new() };
    let refused = export(&empty, Parts::Stored(vec![("vocals".into(), empty.clone())]), Split::Two, WavFormat { sample_rate: 48_000, depth: BitDepth::I24 }, &parent, "Empty", |p| p.to_string(), |_| true);
    assert!(refused.is_err());
    assert!(!parent.exists(), "nothing is created for a song without audio");

    // Digital silence splits into silent files.
    let Some(package) = package() else { return };
    let silent = AudioBuffer { sample_rate: 44_100, channels: 2, samples: vec![0.0; 44_100 * 3 * 2] };
    let exported = export(&silent, Parts::Model { package: &package, device: Device::Cpu, threads: 0 }, Split::Four, WavFormat { sample_rate: 48_000, depth: BitDepth::I24 }, &parent, "Silence", |p| p.to_string(), |_| true).unwrap();
    assert_eq!(exported.files.len(), 4);
    assert!(exported.files.iter().all(|f| f.peak_dbfs.is_none()));
    assert_eq!(exported.unassigned_db, None);
}

#[test]
fn stored_parts_are_found_in_a_project() {
    let tmp = tempfile::tempdir().unwrap();
    let song_file = tmp.path().join("song.wav");
    let song = test_song(44_100, 1.0);
    write_wav(&song_file, &song, BitDepth::I24, false).unwrap();
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 44_100).unwrap();
    let source = dir.import(&song_file, AssetKind::Imported).unwrap().asset.id;
    assert!(stored_parts(&dir, &source, Split::Two).is_none());
    assert!(stored_parts(&dir, &source, Split::Four).is_none());

    let add = |dir: &mut ProjectDir, output: &str, layout: &str, model: &str, scale: f32| {
        let file = tmp.path().join(format!("{output}-{layout}-{model}.wav"));
        let audio = AudioBuffer { sample_rate: 44_100, channels: 2, samples: song.samples.iter().map(|v| v * scale).collect() };
        write_wav(&file, &audio, BitDepth::I24, false).unwrap();
        let derivation = Derivation {
            from: source.clone(),
            process: "separation".into(),
            output: output.into(),
            model: "htdemucs".into(),
            model_sha256: model.into(),
            params: serde_json::json!({ "layout": layout, "overlap": 0.25, "shifts": 0 }),
        };
        dir.add_derived(&file, derivation).unwrap().asset.id
    };
    // What preparing a song for singing stores: vocals and backing.
    let karaoke_vocals = add(&mut dir, "vocals", "vocals+accompaniment", "a", 0.5);
    add(&mut dir, "accompaniment", "vocals+accompaniment", "a", 0.4);
    let two = stored_parts(&dir, &source, Split::Two).expect("the karaoke vocals");
    assert_eq!(two.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), [karaoke_vocals.as_str()]);
    assert!(stored_parts(&dir, &source, Split::Four).is_none(), "drums and bass need a four-way separation");

    // A four-way separation by another model whose bass is missing does not
    // count; once all three parts of one model are there, they do.
    add(&mut dir, "drums", "all", "b", 0.3);
    add(&mut dir, "vocals", "all", "b", 0.6);
    assert!(stored_parts(&dir, &source, Split::Four).is_none());
    add(&mut dir, "bass", "all", "c", 0.2);
    assert!(stored_parts(&dir, &source, Split::Four).is_none(), "parts of different models are not mixed");
    let bass = add(&mut dir, "bass", "all", "b", 0.25);
    let four = stored_parts(&dir, &source, Split::Four).expect("vocals, drums and bass of model b");
    assert_eq!(four.len(), 3);
    assert_eq!(four[2].id, bass);
    assert!(four.iter().all(|a| a.derived.as_ref().unwrap().model_sha256 == "b"));
    assert_eq!(four.iter().map(|a| a.derived.as_ref().unwrap().output.as_str()).collect::<Vec<_>>(), ["vocals", "drums", "bass"]);

    // A stored file that was deleted is not offered.
    std::fs::remove_file(dir.asset_path(&four[1])).unwrap();
    assert!(stored_parts(&dir, &source, Split::Four).is_none());
}

#[test]
fn stored_stems_preserve_pcm_formats_and_add_back_to_source() {
    let tmp = tempfile::tempdir().unwrap();
    let song = test_song(48_000, 0.5);
    for (sample_rate, depth, bits) in [(44_100, BitDepth::I16, 16), (44_100, BitDepth::I24, 24), (192_000, BitDepth::I24, 24)] {
        let vocal = AudioBuffer { sample_rate: 48_000, channels: 2, samples: song.samples.iter().map(|s| s * 0.25).collect() };
        let report = export(&song, Parts::Stored(vec![("vocals".into(), vocal)]),
            Split::Two, WavFormat {sample_rate, depth}, tmp.path(), "pair", str::to_owned, |_| true).unwrap();
        let sum = sum_of(&report.files, sample_rate, bits, false);
        let diff = max_diff(&sum, &stereo_at(&song, sample_rate));
        println!("{sample_rate}/{bits} reconstruction peak error {diff:.3e}");
        assert!(diff <= if bits == 16 { 4e-5 } else {SUM_TOLERANCE});
    }
}
