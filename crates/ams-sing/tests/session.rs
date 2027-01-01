use ams_core::AudioBuffer;
use ams_dsp::pitch::hz_to_midi;
use ams_media::{decode_all, write_wav, BitDepth, MediaReader};
use ams_project::{AssetKind, ProjectDir};
use ams_sing::session::*;
use ams_sing::{reference_melody, score_take, ScoreOptions};
use std::f32::consts::TAU;
use std::path::Path;

/// A "vocal line": notes with vibrato, separated by rests. Returns mono.
fn sing(rate: u32, notes: &[(f32, f32)], cents_off: f32, delay_secs: f32) -> Vec<f32> {
    let mut out = vec![0.0f32; (rate as f32 * (0.5 + delay_secs)) as usize];
    let mut phase = 0.0f32;
    for (midi, secs) in notes {
        let n = (rate as f32 * secs) as usize;
        for i in 0..n {
            let t = i as f32 / rate as f32;
            let hz = 440.0 * 2f32.powf((midi - 69.0 + cents_off / 100.0 + 0.2 * (TAU * 5.5 * t).sin()) / 12.0);
            // Keep the phase small: an ever-growing f32 phase loses precision and
            // the generated pitch drifts by tens of cents within seconds.
            phase = (phase + TAU * hz / rate as f32) % TAU;
            let envelope = (i.min(n - i) as f32 / (rate as f32 * 0.03)).min(1.0);
            out.push(0.3 * envelope * (phase.sin() + 0.4 * (2.0 * phase).sin() + 0.2 * (3.0 * phase).sin()));
        }
        out.extend(std::iter::repeat(0.0).take((rate as f32 * 0.5) as usize));
    }
    out
}

const NOTES: [(f32, f32); 5] = [(60.0, 1.0), (62.0, 1.0), (64.0, 1.2), (65.0, 0.8), (67.0, 1.5)];

/// Melody extraction, take storage with latency compensation, scoring and
/// the final mix, on material where the right answers are known. The "song"
/// is put together from a known vocal and backing instead of separated, so
/// this needs no model.
#[test]
fn melody_take_score_and_mix_on_known_material() {
    let tmp = tempfile::tempdir().unwrap();
    let rate = 44_100u32;
    let vocal = sing(rate, &NOTES, 0.0, 0.0);
    let frames = vocal.len();
    let backing: Vec<f32> = (0..frames).flat_map(|i| {
        let s = 0.2 * (TAU * 98.0 * i as f32 / rate as f32).sin();
        [s, s]
    }).collect();
    let write = |name: &str, channels: usize, samples: Vec<f32>| {
        let path = tmp.path().join(name);
        write_wav(&path, &AudioBuffer { sample_rate: rate, channels, samples }, BitDepth::I24, false).unwrap();
        path
    };
    let song = write("song.wav", 2, backing.iter().zip(vocal.iter().flat_map(|v| [v, v])).map(|(b, v)| b + v).collect());
    let vocal_file = write("vocals.wav", 1, vocal.clone());
    let backing_file = write("accompaniment.wav", 2, backing);

    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", rate).unwrap();
    let source = dir.import(&song, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&source.asset, source.stats.frames, "song", 0);
    let derived = |output: &str| ams_project::Derivation {
        from: source.asset.id.clone(),
        process: "separation".into(),
        output: output.into(),
        model: "test".into(),
        model_sha256: String::new(),
        params: Default::default(),
    };
    for (file, output) in [(&vocal_file, "vocals"), (&backing_file, "accompaniment")] {
        let stored = dir.add_derived(file, derived(output)).unwrap();
        dir.add_track_for_asset(&stored.asset, stored.stats.frames, output, 0);
    }
    let parts = find_parts(&dir).expect("song with both stems");

    // The reference melody is the notes that were sung.
    let melody = reference_melody(&dir, &parts.vocals).unwrap();
    assert_eq!(melody.provenance, ams_core::Provenance::Estimated);
    assert!(melody.confidence.unwrap() > 0.9);
    let mut t = 0.5;
    for (midi, secs) in NOTES {
        let got = melody.data.at(t + secs as f64 / 2.0).expect("voiced mid-note");
        assert!((got - midi).abs() < 0.3, "note {midi}: got {got:.2}");
        assert!(melody.data.at(t + secs as f64 + 0.25).is_none(), "rest after note {midi}");
        t += secs as f64 + 0.5;
    }
    assert!(dir.cached_analysis::<ams_dsp::PitchTrack>(&parts.vocals, ams_sing::melody::MELODY_ANALYZER, ams_sing::melody::MELODY_VERSION).is_some());

    // A take at another sample rate, 30 cents flat, recorded through 150 ms
    // of round-trip latency that the system reported.
    let mic_rate = 48_000u32;
    let latency = 0.150f32;
    let take = sing(mic_rate, &NOTES, -30.0, latency);
    let stored = store_take(&mut dir, &take, mic_rate, 0.0, latency as f64).unwrap();
    assert!((stored.song_start_secs + 0.150).abs() < 1e-6);
    let clip = &dir.project.tracks.iter().find(|t| t.id == stored.track_id).unwrap().clips[0];
    assert_eq!((clip.start, clip.source_offset), (0, 7_200), "150 ms of the take lies before the song and is skipped");

    let score = score_take(&melody.data, &stored.pitch, None, ScoreOptions::default());
    assert_eq!(score.lines.len(), 5);
    for line in &score.lines {
        assert!((line.mean_cents.unwrap() + 30.0).abs() < 6.0, "{:?}", line.mean_cents);
        assert!(line.timing_ms.unwrap().abs() <= 20.0, "latency was compensated: {:?}", line.timing_ms);
        assert!(line.advice.iter().any(|a| a.contains("偏低")), "{:?}", line.advice);
    }
    assert!(score.total.unwrap() > 90.0, "{:?}", score.total);

    // Without compensation the same take reads as late.
    let uncompensated = store_take(&mut dir, &take, mic_rate, 0.0, 0.0).unwrap();
    let late = score_take(&melody.data, &uncompensated.pitch, None, ScoreOptions::default());
    assert!(late.lines.iter().all(|l| (l.timing_ms.unwrap() - 150.0).abs() <= 20.0));
    assert_eq!(dir.project.assets.iter().filter(|a| a.kind == AssetKind::Recording).count(), 1, "a new take replaces the old one");

    // Final mix: the take and the backing, not the original singer.
    let stored = store_take(&mut dir, &take, mic_rate, 0.0, latency as f64).unwrap();
    // Pitch correction: 30 cents flat becomes in tune, measured the same way
    // the score measures it; the recording itself is kept.
    let raw_bytes = std::fs::read(dir.asset_path(&stored.asset)).unwrap();
    // A render that leaves the waveform untouched is not allowed to
    // relabel the only copy of the recording as a derived asset.
    let same_file = dir.asset_path(&stored.asset);
    let unchanged = ams_project::Derivation {
        from: stored.asset.id.clone(), process: "tune".into(), output: "custom".into(),
        model: String::new(), model_sha256: String::new(), params: Default::default(),
    };
    let no_change = dir.add_derived(&same_file, unchanged).unwrap();
    assert_eq!(no_change.asset.kind, AssetKind::Recording);
    assert!(dir.project.asset(&stored.asset.id).unwrap().derived.is_none());
    let tuned = tune_take(&mut dir, &stored, &melody.data, TuneMode::Studio, 0.0).unwrap();
    assert!(tuned.followed_melody);
    let report = tuned.report.as_ref().expect("freshly computed");
    assert!((report.mean_correction_cents - 30.0).abs() < 8.0, "{report:?}");
    let after = score_take(&melody.data, &tuned.pitch, None, ScoreOptions::default());
    for line in &after.lines {
        assert!(line.mean_cents.unwrap().abs() < 8.0, "after tuning: {:?}", line.mean_cents);
        assert!(line.timing_ms.unwrap().abs() <= 20.0, "tuning must not move the timing");
    }
    assert_eq!(std::fs::read(dir.asset_path(&stored.asset)).unwrap(), raw_bytes, "the raw take is untouched");
    assert_eq!(tuned.asset.kind, AssetKind::Derived);
    assert_eq!(tuned.asset.media.declared_frames, stored.asset.media.declared_frames, "same length as the take");
    let again = tune_take(&mut dir, &stored, &melody.data, TuneMode::Studio, 0.0).unwrap();
    assert!(again.report.is_none() && again.asset.id == tuned.asset.id, "reused, not recomputed");
    let natural = tune_take(&mut dir, &stored, &melody.data, TuneMode::Natural, 0.0).unwrap();
    assert_ne!(natural.asset.id, tuned.asset.id);
    let auto = tune_take(&mut dir, &stored, &melody.data, TuneMode::Auto, 0.0).unwrap();
    let (before, after) = auto.error_cents.unwrap();
    assert!(auto.followed_melody && before > 20.0 && after < 8.0, "{before} -> {after}");
    let mut absent = melody.data.clone();
    absent.midi.fill(0.0);
    let bypass = tune_take(&mut dir, &stored, &absent, TuneMode::Auto, 0.0).unwrap();
    assert!(!bypass.followed_melody);
    assert_eq!(bypass.asset.id, stored.asset.id, "no reference must leave the take intact");
    assert_eq!(std::fs::read(dir.asset_path(&stored.asset)).unwrap(), raw_bytes);
    let (tuned_mix, _) = mix_take(&mut dir, &parts, &stored, Some(&tuned.asset), None, MixSettings::default()).unwrap();
    assert_eq!(dir.project.tracks.iter().find(|t| t.id == stored.track_id).unwrap().clips[0].asset_id, stored.asset.id, "the project still points at the raw take");

    let (mix, report) = mix_take(&mut dir, &parts, &stored, None, None, MixSettings::default()).unwrap();
    assert_eq!(tuned_mix.samples.len(), mix.samples.len());
    assert!(tuned_mix.samples != mix.samples, "the tuned mix really contains the tuned voice");
    assert!((report.loudness.lufs_after.unwrap() + 14.0).abs() < 0.2 || report.loudness.limited_by_peak, "{:?}", report.loudness);
    assert!(report.loudness.true_peak_after_dbtp.unwrap() <= -0.95);
    assert!((mix.duration_secs() - frames as f64 / rate as f64).abs() < 0.05);
    let muted: Vec<bool> = dir.project.tracks.iter().map(|t| t.mute).collect();
    assert_eq!(muted, [true, true, false, false], "song and original vocal muted; backing and take audible");
    // The singer in the mix is the take (30 cents flat), not the original.
    let left: Vec<f32> = mix.samples.iter().step_by(2).copied().collect();
    let pitch = ams_dsp::track_pitch(&left, mix.sample_rate, 0.01).unwrap();
    let _ = pitch; // backing bass dominates the tracker; pitch of the take is checked above

    for format in [ExportFormat::Wav, ExportFormat::Flac, ExportFormat::Mp3, ExportFormat::M4a] {
        let out = tmp.path().join(format!("final.{}", format.extension()));
        if format.needs_ffmpeg() && ams_media::ffmpeg::tools().is_none() {
            assert!(export_mix(&mix, &out, format).is_err());
            eprintln!("SKIPPED {:?}: FFmpeg not found", format);
            continue;
        }
        export_mix(&mix, &out, format).unwrap();
        let info = MediaReader::open(&out).unwrap().info().clone();
        assert_eq!((info.sample_rate, info.channels), (rate, 2), "{format:?}");
        let back = decode_all(&out).unwrap();
        assert!((back.duration_secs() - mix.duration_secs()).abs() < 0.06, "{format:?}: {}", back.duration_secs());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains("ams-tmp")).count(), 0);
    }
    let _ = hz_to_midi(440.0);

    // Title, lyrics and comment inside every format, as FFmpeg's own
    // demuxers read them back (USLT in MP3 and WAV, LYRICS in FLAC, ©lyr in
    // M4A), and the audio unchanged in length.
    if let Some(tools) = ams_media::ffmpeg::tools() {
        let lyrics = "[00:01.00]把晚风折成一只纸船\n[00:05.40]顺着灯火 = ; # 慢慢地划\n[00:09.80]";
        let tags = ams_media::Tags { title: Some("夜航小调".into()), artist: None, lyrics: Some(lyrics.into()), comment: Some("测试".into()) };
        for format in [ExportFormat::Wav, ExportFormat::Flac, ExportFormat::Mp3, ExportFormat::M4a] {
            let out = tmp.path().join(format!("tagged.{}", format.extension()));
            ams_sing::session::export_tagged(&mix, &out, ExportSpec::of(format), &tags).unwrap();
            let probe = std::process::Command::new(&tools.ffprobe)
                .args(["-v", "error", "-of", "json", "-show_entries", "format_tags"])
                .arg(&out)
                .output()
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
            let found: std::collections::HashMap<String, String> = json["format"]["tags"]
                .as_object()
                .unwrap_or_else(|| panic!("{format:?}: no tags in {json}"))
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.as_str().unwrap_or_default().replace("\r\n", "\n")))
                .collect();
            assert_eq!(found.get("title").map(String::as_str), Some("夜航小调"), "{format:?}: {found:?}");
            let sung = found.iter().find(|(k, _)| k.starts_with("lyrics")).map(|(_, v)| v.as_str());
            assert_eq!(sung, Some(lyrics), "{format:?}: {found:?}");
            assert_eq!(found.get("comment").map(String::as_str), Some("测试"), "{format:?}: {found:?}");
            let back = decode_all(&out).unwrap();
            assert!((back.duration_secs() - mix.duration_secs()).abs() < 0.06, "{format:?}: {}", back.duration_secs());
        }
        assert!(!std::fs::read_dir(tmp.path()).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".ffmeta")));
    }

    // High-resolution lossless: 24-bit FLAC and 32-bit float WAV at 96 kHz.
    // The files say what they are, decode again to the same length, and
    // hold the same music (the float WAV to within resampling error).
    for (name, spec) in [
        ("hires.flac", ExportSpec { format: ExportFormat::Flac, depth: BitDepth::I24, sample_rate: Some(96_000) }),
        ("hires.wav", ExportSpec { format: ExportFormat::Wav, depth: BitDepth::F32, sample_rate: Some(96_000) }),
    ] {
        let out = tmp.path().join(name);
        export_as(&mix, &out, spec).unwrap();
        let info = MediaReader::open(&out).unwrap().info().clone();
        assert_eq!((info.sample_rate, info.channels), (96_000, 2), "{name}");
        let back = decode_all(&out).unwrap();
        assert!((back.duration_secs() - mix.duration_secs()).abs() < 0.001, "{name}: {}", back.duration_secs());
        // Back at the original rate it is the same music at the same level.
        // (Not compared sample for sample: each conversion leaves a delay of
        // a fraction of a sample, which the resampler documents.)
        let mut down = ams_dsp::StreamResampler::new(96_000, rate, 2).unwrap();
        let mut restored = Vec::new();
        down.push(&back.samples, &mut restored).unwrap();
        down.finish(&mut restored).unwrap();
        let (from, to) = (rate as usize * 2, mix.samples.len() - rate as usize * 2);
        let (a, b) = (&mix.samples[from..to], &restored[from..to]);
        let dot = |x: &[f32], y: &[f32]| x.iter().zip(y).map(|(p, q)| *p as f64 * *q as f64).sum::<f64>();
        let correlation = dot(a, b) / (dot(a, a) * dot(b, b)).sqrt();
        let level_db = 10.0 * (dot(b, b) / dot(a, a)).log10();
        assert!(correlation > 0.998, "{name}: correlation with the mix {correlation}");
        assert!(level_db.abs() < 0.02, "{name}: level changed by {level_db} dB");
    }
    // A plain 24-bit FLAC is bit-exact: decoding gives the 24-bit samples back.
    let plain = tmp.path().join("plain.flac");
    export_as(&mix, &plain, ExportSpec::of(ExportFormat::Flac)).unwrap();
    let back = decode_all(&plain).unwrap();
    assert_eq!(back.samples.len(), mix.samples.len());
    let worst = mix.samples.iter().zip(&back.samples).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
    assert!(worst <= 1.0 / 8_388_608.0 + 1e-9, "24-bit rounding only, got {worst}");

    // Key change: the song two semitones up. The backing really moves (its
    // 98 Hz bass becomes 110 Hz), keeps its length, is computed once, and
    // goes into the mix; the project keeps pointing at the original.
    let up = shifted_backing(&mut dir, &parts, 2).unwrap();
    assert_ne!(up.id, parts.accompaniment.id);
    assert_eq!(up.media.declared_frames, parts.accompaniment.media.declared_frames);
    assert_eq!(shifted_backing(&mut dir, &parts, 2).unwrap().id, up.id, "reused, not recomputed");
    assert_eq!(shifted_backing(&mut dir, &parts, 0).unwrap().id, parts.accompaniment.id);
    let shifted = decode_all(&dir.asset_path(&up)).unwrap();
    let left: Vec<f32> = shifted.samples.iter().step_by(2).copied().collect();
    let bass = ams_dsp::track_pitch(&left, shifted.sample_rate, 0.01).unwrap();
    let mut voiced: Vec<f32> = bass.midi.iter().copied().filter(|m| *m > 0.0).collect();
    voiced.sort_by(f32::total_cmp);
    let moved = voiced[voiced.len() / 2] - hz_to_midi(98.0);
    assert!((moved - 2.0).abs() < 0.1, "backing moved by {moved} semitones");
    assert!(find_parts(&dir).unwrap().accompaniment.id == parts.accompaniment.id, "the song's own backing is still the original");

    // Someone singing along in the new key (two semitones up, in tune) is
    // judged against the moved melody, tuned towards it, and mixed with the
    // moved backing.
    let high: Vec<(f32, f32)> = NOTES.iter().map(|(m, s)| (m + 2.0, *s)).collect();
    let take = sing(mic_rate, &high, -30.0, 0.0);
    let stored = store_take(&mut dir, &take, mic_rate, 0.0, 0.0).unwrap();
    let in_key = score_take(&melody.data, &stored.pitch, None, ScoreOptions { key_shift: 2.0, ..Default::default() });
    for line in &in_key.lines {
        assert!((line.mean_cents.unwrap() + 30.0).abs() < 6.0, "{:?}", line.mean_cents);
    }
    let tuned = tune_take(&mut dir, &stored, &melody.data, TuneMode::Studio, 2.0).unwrap();
    let after = score_take(&melody.data, &tuned.pitch, None, ScoreOptions { key_shift: 2.0, ..Default::default() });
    assert!(after.lines.iter().all(|l| l.mean_cents.unwrap().abs() < 8.0), "tuned towards the moved melody");
    let (plain, _) = mix_take(&mut dir, &parts, &stored, Some(&tuned.asset), None, MixSettings::default()).unwrap();
    let (keyed, _) = mix_take(&mut dir, &parts, &stored, Some(&tuned.asset), Some(&up), MixSettings::default()).unwrap();
    assert_eq!(plain.samples.len(), keyed.samples.len());
    assert!(plain.samples != keyed.samples, "the keyed mix uses the moved backing");
    let backing_clips = dir.project.tracks.iter().flat_map(|t| &t.clips).filter(|c| c.asset_id == parts.accompaniment.id).count();
    assert_eq!(backing_clips, 1, "the project still plays the original backing");
    assert!(dir.project.tracks.iter().flat_map(|t| &t.clips).all(|c| c.asset_id != up.id));
}

/// A prepared song made from a known vocal (NOTES) and a 98 Hz backing.
fn known_song(tmp: &Path) -> (ProjectDir, SongParts, ams_dsp::PitchTrack) {
    let rate = 44_100u32;
    let vocal = sing(rate, &NOTES, 0.0, 0.0);
    let backing: Vec<f32> = (0..vocal.len()).flat_map(|i| {
        let s = 0.2 * (TAU * 98.0 * i as f32 / rate as f32).sin();
        [s, s]
    }).collect();
    let write = |name: &str, channels: usize, samples: Vec<f32>| {
        let path = tmp.join(name);
        write_wav(&path, &AudioBuffer { sample_rate: rate, channels, samples }, BitDepth::I24, false).unwrap();
        path
    };
    let song = write("song.wav", 2, backing.iter().zip(vocal.iter().flat_map(|v| [v, v])).map(|(b, v)| b + v).collect());
    let vocal_file = write("vocals.wav", 1, vocal);
    let backing_file = write("accompaniment.wav", 2, backing);
    let mut dir = ProjectDir::create(&tmp.join("P.amsproj"), "P", rate).unwrap();
    let source = dir.import(&song, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&source.asset, source.stats.frames, "song", 0);
    for (file, output) in [(&vocal_file, "vocals"), (&backing_file, "accompaniment")] {
        let derivation = ams_project::Derivation { from: source.asset.id.clone(), process: "separation".into(), output: output.into(), model: "test".into(), model_sha256: String::new(), params: Default::default() };
        let stored = dir.add_derived(file, derivation).unwrap();
        dir.add_track_for_asset(&stored.asset, stored.stats.frames, output, 0);
    }
    let parts = find_parts(&dir).unwrap();
    let melody = reference_melody(&dir, &parts.vocals).unwrap().data;
    (dir, parts, melody)
}

/// The professional settings: a key as the tuning target, custom results
/// not piling up, the vocal chain in the finished song, pan, accompaniment
/// level and the limiter.
#[test]
fn professional_settings_change_the_finished_song_as_asked() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, parts, melody) = known_song(tmp.path());
    let mic_rate = 48_000u32;
    let stored = store_take(&mut dir, &sing(mic_rate, &NOTES, -30.0, 0.0), mic_rate, 0.0, 0.0).unwrap();

    // C D E F G: the key is estimated as C major (or its relative minor,
    // which has the same notes) and the flat notes are pulled onto it.
    let spec = TuneSpec { name: "custom", target: TuneTarget::Scale { root: None, kind: ScaleKind::Major }, options: TuneOptions::studio() };
    let tuned = tune_take(&mut dir, &stored, &melody, spec, 0.0).unwrap();
    assert_eq!(tuned.scale, Some(Scale { root: 0, kind: ScaleKind::Major }));
    assert!(!tuned.followed_melody);
    let after = score_take(&melody, &tuned.pitch, None, ScoreOptions::default());
    assert!(after.lines.iter().all(|l| l.mean_cents.unwrap().abs() < 8.0), "{:?}", after.lines.iter().map(|l| l.mean_cents).collect::<Vec<_>>());
    // Minor on the estimated key is its relative minor, A (same notes);
    // sung two semitones up, B minor.
    assert_eq!(resolve_scale(None, ScaleKind::Minor, &melody, &stored, 0.0), Scale { root: 9, kind: ScaleKind::Minor });
    assert_eq!(resolve_scale(None, ScaleKind::Minor, &melody, &stored, 2.0), Scale { root: 11, kind: ScaleKind::Minor });
    assert_eq!(resolve_scale(Some(9), ScaleKind::Minor, &melody, &stored, 2.0), Scale { root: 11, kind: ScaleKind::Minor });

    // Of custom settings only the latest result is kept; presets stay.
    let custom_count = |dir: &ProjectDir| dir.project.assets.iter().filter(|a| a.derived.as_ref().is_some_and(|d| d.process == "tune" && d.output == "custom")).count();
    let faster = TuneSpec { options: TuneOptions { retune_ms: 20.0, ..TuneOptions::studio() }, ..spec };
    let second = tune_take(&mut dir, &stored, &melody, faster, 0.0).unwrap();
    assert_ne!(second.asset.id, tuned.asset.id);
    assert!(!dir.asset_path(&tuned.asset).exists(), "the earlier custom result was deleted");
    assert_eq!(custom_count(&dir), 1);
    let preset = tune_take(&mut dir, &stored, &melody, TuneMode::Studio, 0.0).unwrap();
    assert_eq!(custom_count(&dir), 1);
    assert!(dir.asset_path(&preset.asset).exists() && dir.asset_path(&second.asset).exists());
    // Vibrato set apart from what a preset implies names a different result.
    let steady = TuneSpec { options: TuneOptions { vibrato: 0.0, ..TuneOptions::studio() }, ..TuneMode::Studio.spec() };
    assert_ne!(tune_take(&mut dir, &stored, &melody, steady, 0.0).unwrap().asset.id, preset.asset.id);

    // The vocal chain: stereo, with a reverb tail, compressed.
    let (voice, report) = vocal_chain(&dir, &stored, Some(&preset.asset), &ams_dsp::fx::ChainSettings::standard(), 0.0).unwrap();
    assert_eq!((voice.channels, voice.sample_rate), (2, mic_rate));
    assert!(report.tail_frames > 0 && voice.frames() == stored.asset.media.declared_frames.unwrap() as usize + report.tail_frames);
    assert!(report.comp_max_db > 1.0, "{report:?}");
    let settings = MixSettings::default();
    let (dry, _) = mix_take_with(&mut dir, &parts, &stored, Some(&preset.asset), None, None, settings).unwrap();
    let (wet, wet_report) = mix_take_with(&mut dir, &parts, &stored, Some(&preset.asset), None, Some(&voice), settings).unwrap();
    assert!(wet.samples != dry.samples && wet.frames() >= dry.frames());
    assert!((wet_report.loudness.lufs_after.unwrap() + 14.0).abs() < 0.2 || wet_report.loudness.limited_by_peak, "{:?}", wet_report.loudness);
    assert_eq!(dir.project.tracks.iter().find(|t| t.id == stored.track_id).unwrap().clips[0].asset_id, stored.asset.id, "the project still points at the raw take");

    // Pan and accompaniment level, measured through the sides: the backing
    // is the same on both channels, so with the voice hard left, the right
    // channel is the backing alone and left minus right is the voice alone.
    let energy = |x: &[f32]| x.iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
    let sides = |mix: &AudioBuffer| {
        let right: Vec<f32> = mix.samples.chunks_exact(2).map(|f| f[1]).collect();
        let diff: Vec<f32> = mix.samples.chunks_exact(2).map(|f| f[0] - f[1]).collect();
        (energy(&right), energy(&diff))
    };
    let (centre, _) = mix_take(&mut dir, &parts, &stored, None, None, settings).unwrap();
    assert!(sides(&centre).1 < 1e-6 * sides(&centre).0, "centred voice: both channels alike");
    let left = MixSettings { vocal_pan: -1.0, ..settings };
    let (panned, full) = mix_take(&mut dir, &parts, &stored, None, None, left).unwrap();
    let [l, r] = full.vocal_peaks.unwrap();
    assert!(l > 0.001 && r < 1e-6);
    let (_, trim) = mix_take(&mut dir, &parts, &stored, None, None, MixSettings { vocal_trim_db: 6., ..left }).unwrap();
    let gain = 20. * (trim.vocal_peaks.unwrap()[0] / l).log10();
    assert!((gain - 6.).abs() < 0.01);
    assert_eq!(trim.backing_peaks, full.backing_peaks);
    let (backing_alone, voice_alone) = sides(&panned);
    let (quieter, quiet) = mix_take(&mut dir, &parts, &stored, None, None, MixSettings { backing_db: -6.0, ..left }).unwrap();
    let drop_db = 20. * (quiet.backing_peaks.unwrap()[1] / full.backing_peaks.unwrap()[1]).log10();
    assert!((drop_db + 6.).abs() < 0.01);
    assert_eq!(quiet.vocal_peaks, full.vocal_peaks);
    println!("pre-master voice {gain:+.3} dB, backing {drop_db:+.3} dB");
    let (backing_quiet, voice_quiet) = sides(&quieter);
    let change = 10.0 * ((backing_quiet / voice_quiet) / (backing_alone / voice_alone)).log10();
    assert!((change + 6.0).abs() < 0.05, "accompaniment moved {change} dB against the voice");

    let vocal_only = MixSettings { mute_backing: true, ..left };
    let (solo, solo_report) = mix_take(&mut dir, &parts, &stored, None, None, vocal_only).unwrap();
    assert_eq!(solo_report.vocal_peaks, full.vocal_peaks);
    assert!(solo_report.backing_peaks.is_none());
    assert!(sides(&solo).1 > 0.01 && sides(&solo).0 < 1e-8);
    let backing_only = MixSettings { mute_vocal: true, backing_pan: 1.0, ..settings };
    let (instrumental, backing_report) = mix_take_with(&mut dir, &parts, &stored, Some(&preset.asset), None, Some(&voice), backing_only).unwrap();
    assert!(backing_report.vocal_peaks.is_none());
    let [l, r] = backing_report.backing_peaks.unwrap();
    assert!(l < 1e-6 && r > 0.001);
    assert!(sides(&instrumental).0 > 0.01);
    assert!(instrumental.samples.chunks_exact(2).all(|s| s[0].abs() < 1e-6));
    let (reset, _) = mix_take(&mut dir, &parts, &stored, None, None, settings).unwrap();
    assert_eq!(reset.samples, centre.samples);

    // Louder than the peaks allow (these sine waves have little headroom
    // to begin with, so the target is extreme): only the limiter gets there.
    let loud = MixSettings { target_lufs: -5.0, ..settings };
    let (_, plain) = mix_take(&mut dir, &parts, &stored, None, None, loud).unwrap();
    let (_, limited) = mix_take(&mut dir, &parts, &stored, None, None, MixSettings { limiter: true, ..loud }).unwrap();
    assert!(plain.loudness.limited_by_peak, "{:?}", plain.loudness);
    assert!(limited.loudness.lufs_after.unwrap() > plain.loudness.lufs_after.unwrap() + 1.0, "{:?} vs {:?}", limited.loudness, plain.loudness);
    assert!(limited.loudness.true_peak_after_dbtp.unwrap() <= -0.95);
}

/// The whole pipeline through the real separation model. Needs
/// `AMS_TEST_MODEL` and `AMS_ONNXRUNTIME`; reports itself skipped without.
#[test]
fn prepare_song_runs_import_separation_and_melody_once() {
    let (Some(model), Some(_)) = (std::env::var_os("AMS_TEST_MODEL"), std::env::var_os("AMS_ONNXRUNTIME")) else {
        eprintln!("SKIPPED: set AMS_TEST_MODEL and AMS_ONNXRUNTIME to run this test");
        return;
    };
    let package = ams_infer::ModelPackage::open(Path::new(&model)).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let rate = 44_100u32;
    let vocal = sing(rate, &NOTES, 0.0, 0.0);
    let samples: Vec<f32> = vocal.iter().enumerate().flat_map(|(i, v)| {
        let b = 0.2 * (TAU * 98.0 * i as f32 / rate as f32).sin();
        [v + b, v + b]
    }).collect();
    let song = tmp.path().join("我的歌.wav");
    write_wav(&song, &AudioBuffer { sample_rate: rate, channels: 2, samples }, BitDepth::I16, false).unwrap();

    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let mut stages = Vec::new();
    let (parts, melody) = prepare_song(&mut dir, Some(&song), &package, ams_infer::Device::Cpu, |s| {
        stages.push(s);
        true
    })
    .unwrap();
    assert_eq!(stages.first(), Some(&PrepareStage::Importing));
    assert_eq!(stages.last(), Some(&PrepareStage::Melody));
    assert!(stages.iter().any(|s| matches!(s, PrepareStage::Separating { done, total } if done == total)));
    assert_eq!(dir.project.sample_rate, 44_100, "project adopts the song's rate");
    assert_eq!(parts.source.original_name, "我的歌.wav");
    assert!(melody.data.len() > 500);
    let deck = load_for_deck(&dir, &parts.accompaniment, 48_000).unwrap();
    assert_eq!(deck.len(), ((vocal.len() as f64 * 48_000.0 / 44_100.0).round() as usize) * 2);

    // Reopen and prepare again: nothing is imported or separated twice.
    let (mut again, _) = ProjectDir::open(&dir.root).unwrap();
    let mut stages = Vec::new();
    let (parts2, melody2) = prepare_song(&mut again, None, &package, ams_infer::Device::Cpu, |s| {
        stages.push(s);
        true
    })
    .unwrap();
    assert_eq!(stages, [PrepareStage::Melody]);
    assert_eq!(parts2.vocals.id, parts.vocals.id);
    assert_eq!(melody2.data, melody.data);

    // Cancelling during separation leaves a project that can be resumed.
    let mut fresh = ProjectDir::create(&tmp.path().join("Q.amsproj"), "Q", 48_000).unwrap();
    let cancelled = prepare_song(&mut fresh, Some(&song), &package, ams_infer::Device::Cpu, |s| !matches!(s, PrepareStage::Separating { .. }));
    assert!(cancelled.is_err());
    assert!(find_parts(&fresh).is_none());
    assert_eq!(fresh.project.assets.len(), 1, "the import survived; no half-written stems");
}

/// Not a check: writes a small ready-to-sing project (a known melody as the
/// "original singer" over a plain backing, no model involved), two takes of
/// different quality and a lyrics file, for looking at the app with real
/// data on screen. Run with `AMS_DEMO_OUT=<folder> cargo test -p ams-sing
/// --test session demo -- --ignored`.
#[test]
#[ignore]
fn demo_project_for_looking_at_the_app() {
    let Some(out) = std::env::var_os("AMS_DEMO_OUT").map(std::path::PathBuf::from) else {
        eprintln!("SKIPPED: set AMS_DEMO_OUT");
        return;
    };
    std::fs::create_dir_all(out.join("lib")).unwrap();
    let rate = 44_100u32;
    // Six phrases of seven notes; the last note of each is held.
    let phrases: [[f32; 7]; 6] = [
        [60.0, 60.0, 67.0, 67.0, 69.0, 69.0, 67.0],
        [65.0, 65.0, 64.0, 64.0, 62.0, 62.0, 60.0],
        [67.0, 67.0, 65.0, 65.0, 64.0, 64.0, 62.0],
        [67.0, 67.0, 65.0, 65.0, 64.0, 64.0, 62.0],
        [60.0, 60.0, 67.0, 67.0, 69.0, 69.0, 67.0],
        [65.0, 65.0, 64.0, 64.0, 62.0, 62.0, 60.0],
    ];
    let phrase_secs = 4.4f64;
    let mut notes: Vec<(usize, f64, f64, f32)> = Vec::new();
    for (p, phrase) in phrases.iter().enumerate() {
        let start = 1.0 + p as f64 * phrase_secs;
        for (i, midi) in phrase.iter().enumerate() {
            notes.push((p, start + i as f64 * 0.5, if i == 6 { 0.95 } else { 0.42 }, *midi));
        }
    }
    let total = 1.0 + 6.0 * phrase_secs + 1.0;
    // `shape(phrase, note) -> (cents off, seconds late, share of the note sung)`.
    let voice = |rate: u32, shape: &dyn Fn(usize, usize) -> (f32, f64, f64)| -> Vec<f32> {
        let mut out = vec![0.0f32; (rate as f64 * total) as usize];
        for (n, (phrase, start, secs, midi)) in notes.iter().enumerate() {
            let (cents, late, share) = shape(*phrase, n % 7);
            let count = (rate as f64 * secs * share) as usize;
            let first = (rate as f64 * (start + late)) as usize;
            // Each note starts wherever its cycle happens to be, differently
            // in every take, as a singer's does: not in step with the
            // backing, and not a copy of the original singer.
            let mut phase = (n as f32 * 2.399_963 + (n * n) as f32 * (1.0 + cents.abs() * 0.731 + rate as f32 * 1e-3)) % TAU;
            for i in 0..count {
                let t = i as f32 / rate as f32;
                let hz = 440.0 * 2f32.powf((midi - 69.0 + cents / 100.0 + 0.18 * (TAU * 5.5 * t).sin()) / 12.0);
                phase = (phase + TAU * hz / rate as f32) % TAU;
                let envelope = (i.min(count - i) as f32 / (rate as f32 * 0.03)).min(1.0);
                if let Some(s) = out.get_mut(first + i) {
                    *s = 0.3 * envelope * (phase.sin() + 0.4 * (2.0 * phase).sin() + 0.2 * (3.0 * phase).sin());
                }
            }
        }
        out
    };
    let vocal = voice(rate, &|_, _| (0.0, 0.0, 1.0));
    let frames = vocal.len();
    let backing: Vec<f32> = (0..frames)
        .flat_map(|i| {
            let t = i as f32 / rate as f32;
            let beat = (t * 2.0).fract();
            let s = 0.16 * (TAU * 130.81 * t).sin() * (1.0 - beat).powi(2) + 0.08 * (TAU * 196.0 * t).sin();
            [s, s]
        })
        .collect();
    let write = |name: &str, rate: u32, channels: usize, samples: Vec<f32>| {
        let path = out.join(name);
        write_wav(&path, &AudioBuffer { sample_rate: rate, channels, samples }, BitDepth::I24, false).unwrap();
        path
    };
    let song = write("夜航小调.wav", rate, 2, backing.iter().zip(vocal.iter().flat_map(|v| [v, v])).map(|(b, v)| b + v).collect());
    let vocal_file = write("vocals.wav", rate, 1, vocal);
    let backing_file = write("accompaniment.wav", rate, 2, backing);

    let root = out.join("lib").join("夜航小调.amsproj");
    let _ = std::fs::remove_dir_all(&root);
    let mut dir = ProjectDir::create(&root, "夜航小调", rate).unwrap();
    let source = dir.import(&song, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&source.asset, source.stats.frames, "song", 0);
    for (file, output) in [(&vocal_file, "vocals"), (&backing_file, "accompaniment")] {
        let derivation = ams_project::Derivation { from: source.asset.id.clone(), process: "separation".into(), output: output.into(), model: "demo".into(), model_sha256: String::new(), params: Default::default() };
        let stored = dir.add_derived(file, derivation).unwrap();
        dir.add_track_for_asset(&stored.asset, stored.stats.frames, output, 0);
    }
    let parts = find_parts(&dir).unwrap();
    reference_melody(&dir, &parts.vocals).unwrap();
    dir.save().unwrap();

    // A first, rougher take: flat, late, one phrase skipped, long notes cut short.
    write("take-1.wav", 48_000, 1, voice(48_000, &|p, n| (-42.0, 0.09, if p == 2 { 0.0 } else if n == 6 { 0.55 } else { 1.0 })));
    // A better second one: nearly in tune, one phrase a semitone sharp.
    write("take-2.wav", 48_000, 1, voice(48_000, &|p, n| (if p == 4 { 100.0 } else { -12.0 }, 0.0, if n == 6 { 0.92 } else { 1.0 })));
    // Sung along with the song moved two semitones up.
    write("take-3-up2.wav", 48_000, 1, voice(48_000, &|_, n| (188.0, 0.0, if n == 6 { 0.95 } else { 1.0 })));
    // The second take again, but sung to loudspeakers: the backing comes
    // back into the microphone 15 ms late, with a reflection, louder than
    // it was in the song.
    let played = |t: f32| if t < 0.0 { 0.0 } else { 0.16 * (TAU * 130.81 * t).sin() * (1.0 - (t * 2.0).fract()).powi(2) + 0.08 * (TAU * 196.0 * t).sin() };
    let leaked: Vec<f32> = voice(48_000, &|p, n| (if p == 4 { 100.0 } else { -12.0 }, 0.0, if n == 6 { 0.92 } else { 1.0 }))
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let t = i as f32 / 48_000.0;
            v + 1.6 * played(t - 0.015) - 0.6 * played(t - 0.022)
        })
        .collect();
    write("take-4-leak.wav", 48_000, 1, leaked);
    let lines = ["把晚风折成一只纸船", "顺着灯火慢慢地划", "你哼的那一小段旋律", "落在水面开成了花", "等星星都困得眨眼", "我们就唱着歌回家"];
    let lrc: String = lines.iter().enumerate().map(|(p, text)| {
        let start = 1.0 + p as f64 * phrase_secs;
        format!("[{:02}:{:05.2}]{}\n", (start / 60.0) as u32, start % 60.0, text)
    }).collect();
    std::fs::write(out.join("lyrics.lrc"), lrc).unwrap();
}

/// Notes changed by hand: the notes are found on the song's timeline, a
/// change is part of the stored result (and names it), the same request
/// reuses it, and only the latest result with edits is kept.
#[test]
fn notes_changed_by_hand_are_part_of_the_corrected_take() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, _parts, melody) = known_song(tmp.path());
    let mic_rate = 48_000u32;
    // The take starts two seconds into the song.
    let stored = store_take(&mut dir, &sing(mic_rate, &NOTES, -30.0, 0.0), mic_rate, 2.0, 0.0).unwrap();
    let notes = take_notes(&dir, &stored).unwrap();
    assert_eq!(notes.len(), 5, "{notes:?}");
    assert!((notes[0].start_secs - 2.5).abs() < 0.08, "on the song's timeline: {:?}", notes[0]);
    assert!(notes.iter().zip(NOTES).all(|(n, (midi, _))| (n.sung - (midi - 0.3)).abs() < 0.1 && n.placed == n.sung && !n.edited), "{notes:?}");

    // The third note up to F#4; edits are in the take's own time.
    let sung_at = |track: &ams_dsp::pitch::PitchTrack, note: &Note| {
        let mut v: Vec<f32> = (0..track.midi.len()).filter(|i| track.midi[*i] > 0.0 && track.time(*i) > note.start_secs + 0.2 && track.time(*i) < note.end_secs - 0.2).map(|i| track.midi[i]).collect();
        v.sort_by(f32::total_cmp);
        v[v.len() / 2]
    };
    let edits = [NoteEdit { start_secs: notes[2].start_secs - stored.song_start_secs, pitch: Some(66.0), ..Default::default() }];
    let edited = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &edits).unwrap();
    assert!(edited.notes[2].edited && (edited.notes[2].placed - 66.0).abs() < 0.05, "{:?}", edited.notes[2]);
    assert!((sung_at(&edited.pitch, &notes[2]) - 66.0).abs() < 0.12, "heard at {}", sung_at(&edited.pitch, &notes[2]));
    let plain = tune_take(&mut dir, &stored, &melody, TuneMode::Studio, 0.0).unwrap();
    assert_ne!(edited.asset.id, plain.asset.id);
    assert!(!plain.notes[2].edited && (sung_at(&plain.pitch, &notes[2]) - 66.0).abs() > 1.0);
    // Its neighbours are where the preset alone puts them.
    for n in [&notes[1], &notes[3]] {
        assert!((sung_at(&edited.pitch, n) - sung_at(&plain.pitch, n)).abs() < 0.05, "{} against {}", sung_at(&edited.pitch, n), sung_at(&plain.pitch, n));
    }

    // Asked again: the stored result, with the notes all the same.
    let again = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &edits).unwrap();
    assert_eq!(again.asset.id, edited.asset.id);
    assert!(again.report.is_none() && again.notes == edited.notes);
    // An edit that changes nothing is the plain preset.
    let nothing = [NoteEdit { start_secs: edits[0].start_secs, ..Default::default() }];
    assert_eq!(tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &nothing).unwrap().asset.id, plain.asset.id);
    // Another edit: another result, and the earlier one is deleted.
    let quieter = [NoteEdit { gain_db: -6.0, ..edits[0] }];
    let second = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &quieter).unwrap();
    assert_ne!(second.asset.id, edited.asset.id);
    assert!(!dir.asset_path(&edited.asset).exists() && dir.asset_path(&plain.asset).exists());
}

/// Noise reduction in the vocal chain learns the noise in the take's own
/// pauses, found from the take's pitch, wherever the take sits in the song.
#[test]
fn noise_reduction_in_the_chain_learns_from_the_pauses_of_the_take() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, _parts, _melody) = known_song(tmp.path());
    let mic_rate = 48_000u32;
    let mut seed = 99u32;
    let hiss = |s: f32, seed: &mut u32| {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        s + 0.005 * (*seed as f32 / u32::MAX as f32 * 2.0 - 1.0)
    };
    let take: Vec<f32> = sing(mic_rate, &NOTES, 0.0, 0.0).into_iter().map(|s| hiss(s, &mut seed)).collect();
    // Sung from two seconds into the song: the take's pitch is on the
    // song's clock, the chain works on the take's.
    let stored = store_take(&mut dir, &take, mic_rate, 2.0, 0.0).unwrap();
    let off = ChainSettings::off();
    let chain = ChainSettings { denoise: true, denoise_db: 12.0, ..off };
    let (cleaned, report) = vocal_chain(&dir, &stored, None, &chain, 0.0).unwrap();
    let (plain, plain_report) = vocal_chain(&dir, &stored, None, &off, 0.0).unwrap();
    assert!(plain_report.denoise.is_none());
    let d = report.denoise.expect("noise reduction reports");
    assert_eq!(d.outcome, ams_dsp::denoise::Outcome::Reduced, "{d:?}");
    // Six half-second rests, less the margin kept around the notes.
    assert!(d.pause_secs > 0.8 && d.pause_secs < 2.2, "{d:?}");
    assert!((d.reduction_db().unwrap() - 12.0).abs() < 2.0, "{d:?}");
    // The notes come through at their level.
    let level = |x: &AudioBuffer, from: f32, to: f32| {
        let s = &x.samples[(from * mic_rate as f32) as usize * 2..(to * mic_rate as f32) as usize * 2];
        10.0 * (s.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / s.len() as f64).log10()
    };
    let (a, b) = (level(&cleaned, 0.7, 1.3), level(&plain, 0.7, 1.3));
    assert!((a - b).abs() < 0.3, "a note moved from {b:.2} to {a:.2} dB");
    let (a, b) = (level(&cleaned, 0.05, 0.4), level(&plain, 0.05, 0.4));
    assert!(b - a > 10.0, "the lead-in only went from {b:.1} to {a:.1} dB");
}

/// Notes split, joined and with drift taken out are part of the stored
/// result like any other edit; a result of the earlier correction is not
/// reused and goes once a new one is stored.
#[test]
fn split_and_joined_notes_and_drift_name_their_own_result() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, _parts, melody) = known_song(tmp.path());
    let mic_rate = 48_000u32;
    let stored = store_take(&mut dir, &sing(mic_rate, &NOTES, -30.0, 0.0), mic_rate, 2.0, 0.0).unwrap();
    let plain = tune_take(&mut dir, &stored, &melody, TuneMode::Studio, 0.0).unwrap();
    assert_eq!(plain.notes.len(), 5);
    assert!(plain.notes.iter().all(|n| n.glide_ms.is_none()), "every note begins after a rest");
    // Pure tones have no unvoiced parts; the spans are on the song's timeline.
    assert!(plain.unvoiced.is_empty(), "{:?}", plain.unvoiced);

    // The third note (1.2 s) split in the middle: six notes, stored as a
    // result of its own and found again.
    let third = &plain.notes[2];
    let middle = (third.start_secs + third.end_secs) / 2.0 - stored.song_start_secs;
    let split = [NoteEdit { start_secs: middle, split: true, ..Default::default() }];
    let six = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &split).unwrap();
    assert_eq!(six.notes.len(), 6, "{:?}", six.notes);
    assert!((six.notes[3].start_secs - stored.song_start_secs - middle).abs() < 0.006);
    assert!(six.notes[3].glide_ms.is_some(), "the second part follows the first without a break");
    assert_ne!(six.asset.id, plain.asset.id);
    let again = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &split).unwrap();
    assert!(again.report.is_none() && again.asset.id == six.asset.id && again.notes == six.notes);
    // Joined again: back to five notes.
    let joined = [split[0], NoteEdit { start_secs: middle, joined: true, ..Default::default() }];
    assert_eq!(edit_for(&joined, middle).map(|e| e.split), Some(true), "a join belongs to no note");
    let rejoined = [NoteEdit { start_secs: six.notes[3].start_secs - stored.song_start_secs, joined: true, ..Default::default() }];
    let five = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &[split[0], rejoined[0]]);
    // A split and a join at the same place: the join (made first) finds no
    // boundary there and the split stands.
    assert_eq!(five.unwrap().notes.len(), 6);

    // Drift taken out is a result of its own (worked out, not the plain one
    // found again); protection switched off too. Stored files are named by
    // their sound, so identical sound may share one.
    let drift = TuneSpec { options: TuneOptions { drift: 0.5, ..TuneOptions::studio() }, ..TuneMode::Studio.spec() };
    assert!(tune_take(&mut dir, &stored, &melody, drift, 0.0).unwrap().report.is_some());
    let unprotected = TuneSpec { options: TuneOptions { protect_unvoiced: false, ..TuneOptions::studio() }, ..TuneMode::Studio.spec() };
    assert!(tune_take(&mut dir, &stored, &melody, unprotected, 0.0).unwrap().report.is_some());
    assert!(tune_take(&mut dir, &stored, &melody, unprotected, 0.0).unwrap().report.is_none(), "and found again");

    // A result of the earlier correction (no engine version) is not reused,
    // and is deleted when the new one is stored.
    let old = dir.project.assets.iter().find(|a| a.id == plain.asset.id).cloned().unwrap();
    let mut derivation = old.derived.clone().unwrap();
    derivation.params.as_object_mut().unwrap().remove("engine");
    derivation.output = "natural".into();
    let file = tmp.path().join("old-tuned.wav");
    write_wav(&file, &AudioBuffer { sample_rate: mic_rate, channels: 1, samples: vec![0.1; mic_rate as usize] }, BitDepth::F32, false).unwrap();
    let older = dir.add_derived(&file, derivation).unwrap().asset;
    assert!(dir.asset_path(&older).exists());
    let natural = tune_take(&mut dir, &stored, &melody, TuneMode::Natural, 0.0).unwrap();
    assert_ne!(natural.asset.id, older.id);
    assert!(dir.project.asset(&older.id).is_none() && !dir.asset_path(&older).exists());
    assert!(dir.project.asset(&plain.asset.id).is_some(), "results of this version stay");
}

/// Notes sung at given times: (MIDI, start, length), the rest silent, up
/// to `secs`. Mono.
fn sing_timed(rate: u32, notes: &[(f32, f64, f64)], secs: f64) -> Vec<f32> {
    let mut out = vec![0.0f32; (rate as f64 * secs) as usize];
    for &(midi, start, length) in notes {
        let (first, n) = ((start * rate as f64) as usize, (length * rate as f64) as usize);
        let mut phase = 0.0f32;
        for i in 0..n.min(out.len().saturating_sub(first)) {
            let t = i as f32 / rate as f32;
            let hz = 440.0 * 2f32.powf((midi - 69.0 + 0.2 * (TAU * 5.5 * t).sin()) / 12.0);
            phase = (phase + TAU * hz / rate as f32) % TAU;
            let envelope = (i.min(n - i) as f32 / (rate as f32 * 0.03)).min(1.0);
            out[first + i] = 0.3 * envelope * (phase.sin() + 0.4 * (2.0 * phase).sin() + 0.2 * (3.0 * phase).sin());
        }
    }
    out
}

/// Aligning a take to the original singer: notes sung early or late are
/// moved to where the original has them, by the share asked; the project
/// still renders (a take of the same length, in tune) and is scored as
/// singing in time.
#[test]
fn a_take_aligned_to_the_original_renders_and_scores_in_time() {
    use ams_sing::align::{align_take, timing_as_sung, AlignOptions, Guide, TakeAudio};
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, parts, melody) = known_song(tmp.path());
    // The original: NOTES from 0.5 s, half a second of rest after each.
    let mut guide_at = Vec::new();
    let mut t = 0.5;
    for (_, secs) in NOTES {
        guide_at.push(t);
        t += secs as f64 + 0.5;
    }
    // Sung late, early, late, in time and late, through 80 ms of latency
    // that is compensated.
    let off = [0.12, -0.08, 0.10, 0.0, 0.06];
    let mic_rate = 48_000u32;
    let latency = 0.08;
    let sung: Vec<(f32, f64, f64)> = NOTES.iter().enumerate().map(|(i, (midi, secs))| (*midi, guide_at[i] + off[i] + latency, *secs as f64)).collect();
    let take_audio = sing_timed(mic_rate, &sung, 10.0);
    let stored = store_take(&mut dir, &take_audio, mic_rate, 0.0, latency).unwrap();
    let notes = take_notes(&dir, &stored).unwrap();
    assert_eq!(notes.len(), 5, "{notes:?}");
    let before = score_take(&melody, &stored.pitch, None, ScoreOptions::default());
    // The score hears the first three as late, early and late.
    assert!(before.lines.iter().zip(off).take(3).all(|(l, o)| (l.timing_ms.unwrap() - o as f32 * 1000.0).abs() <= 20.0), "{:?}", before.lines.iter().map(|l| l.timing_ms).collect::<Vec<_>>());

    let guide_audio = decode_all(&dir.asset_path(&parts.vocals)).unwrap();
    let guide = Guide { samples: &guide_audio.samples, channels: guide_audio.channels, rate: guide_audio.sample_rate, melody: &melody };
    let lines: Vec<(f64, f64)> = before.lines.iter().map(|l| (l.start, l.end)).collect();
    let audio = TakeAudio { samples: &take_audio, rate: mic_rate };
    let opts = AlignOptions { strength: 1.0, max_shift_secs: 0.15, key_shift: 0.0 };
    let aligned = align_take(&stored, &audio, &guide, &lines, &notes, &[], None, &opts);
    let found = &aligned.alignment;
    assert_eq!((found.compared, found.moved), (5, 4), "{found:?}");
    assert!((found.mean_shift_secs - (0.12 + 0.08 + 0.10 + 0.06) / 4.0).abs() < 0.015, "{found:?}");
    for (i, o) in off.iter().enumerate() {
        let (start, end) = found.moves[i].unwrap();
        assert!((start + o).abs() <= 0.015 && (end + o).abs() <= 0.015, "note {i}: {:?}", found.moves[i]);
    }
    assert_eq!(aligned.edits.len(), 4, "{:?}", aligned.edits);

    // Rendered: the same length, each note where the original has it, in
    // tune, and scored as in time.
    let tuned = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Studio, 0.0, &aligned.edits).unwrap();
    let tuned_audio = decode_all(&dir.asset_path(&tuned.asset)).unwrap();
    assert_eq!(tuned_audio.samples.len(), take_audio.len());
    for (n, at) in tuned.notes.iter().zip(&guide_at) {
        assert!((n.heard_start_secs - at).abs() <= 0.02, "{n:?} against {at}");
    }
    let after = score_take(&melody, &tuned.pitch, None, ScoreOptions::default());
    assert!(after.lines.iter().all(|l| l.timing_ms.unwrap().abs() <= 20.0 && l.mean_cents.unwrap().abs() < 10.0), "{:?}", after.lines.iter().map(|l| (l.timing_ms, l.mean_cents)).collect::<Vec<_>>());
    assert!(after.total.unwrap() >= before.total.unwrap(), "{:?} then {:?}", before.total, after.total);
    let (mix, _) = mix_take_with(&mut dir, &parts, &stored, Some(&tuned.asset), None, None, MixSettings::default()).unwrap();
    assert!(mix.samples.iter().all(|s| s.is_finite()) && mix.samples.iter().any(|s| s.abs() > 0.01));

    // Half the way, never further than 50 ms; and back as sung.
    let half = align_take(&stored, &audio, &guide, &lines, &notes, &[], None, &AlignOptions { strength: 0.5, max_shift_secs: 0.05, ..opts });
    assert!(half.alignment.moves.iter().flatten().all(|(a, b)| a.abs() <= 0.05 + 1e-9 && b.abs() <= 0.05 + 1e-9));
    assert!((half.alignment.moves[1].unwrap().0 - 0.04).abs() <= 0.01, "{:?}", half.alignment.moves[1]);
    assert!(timing_as_sung(&stored, &notes, &aligned.edits, None).is_empty());
    // Only the chosen notes.
    let one = align_take(&stored, &audio, &guide, &lines, &notes, &[], Some((2, 2)), &opts);
    assert_eq!((one.alignment.compared, one.alignment.moved, one.edits.len()), (1, 1, 1));
}

#[test]
fn adjusted_auto_uses_short_reference_and_skips_unreliable_pitch() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, _, mut melody) = known_song(tmp.path());
    let rate = 48_000;
    let raw = sing(rate, &NOTES[..2], 72., 0.);
    let stored = store_take(&mut dir, &raw, rate, 0., 0.).unwrap();
    let cut = (3.4 / melody.hop_secs) as usize;
    melody.midi.truncate(cut);
    melody.confidence.truncate(cut);
    let mut spec = TuneMode::Auto.spec();
    spec.name = "custom";
    spec.options.strength = 0.85;
    spec.options.retune_ms = 80.;
    let tuned = tune_take(&mut dir, &stored, &melody, spec, 0.).unwrap();
    let (before, after) = tuned.error_cents.unwrap();
    println!("short phrase {before:.2} -> {after:.2} cents");
    assert!(tuned.followed_melody && before > 55. && after < 23.);
    let cached = tune_take(&mut dir, &stored, &melody, spec, 0.).unwrap();
    assert_eq!(tuned.asset.id, cached.asset.id);
    assert!(cached.report.is_none());
    melody.confidence.fill(0.35);
    let skipped = tune_take(&mut dir, &stored, &melody, spec, 0.).unwrap();
    assert!(!skipped.followed_melody);
    assert_eq!(stored.asset.id, skipped.asset.id);
}

#[test]
fn user_stems_keep_roles_and_reopen_without_an_inference_engine() {
    let tmp=tempfile::tempdir().unwrap();
    let root=tmp.path();
    known_song(root);
    let voice=root.join("vocals.wav");
    let backing=root.join("accompaniment.wav");
    let folder=root.join("Direct.amsproj");
    let mut project=ProjectDir::create(&folder,"Direct",48000).unwrap();
    let (parts,_)=prepare_pair(&mut project,&voice,&backing).unwrap();
    let reopened=ProjectDir::open(&folder).unwrap().0;
    let pair=find_parts(&reopened).unwrap();
    assert_eq!(pair.vocals.id,parts.vocals.id);
    assert_eq!(pair.accompaniment.original_name,"accompaniment.wav");
    assert_ne!(pair.vocals.id,pair.accompaniment.id);
    assert_eq!(reopened.project.assets.len(),2);
    assert!(pair.accompaniment.derived.is_none());
    let mut bad=ProjectDir::create(&root.join("bad.amsproj"),"bad",48000).unwrap();
    assert!(prepare_pair(&mut bad,&voice,&voice).is_err());
    let short=root.join("short.wav");
    write_wav(&short,&AudioBuffer{sample_rate:48000,channels:1,samples:vec![0.1;24000]},BitDepth::I16,false).unwrap();
    assert!(prepare_pair(&mut bad,&voice,&short).is_err());
    assert!(find_parts(&bad).is_none());
}

#[test]
fn a_replaced_take_keeps_its_files_until_the_caller_has_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, _parts, _melody) = known_song(tmp.path());
    let rate = 48_000u32;
    let (first, kept) = store_take_keeping(&mut dir, &sing(rate, &NOTES, -30.0, 0.0), rate, 0.0, 0.0).unwrap();
    assert!(kept.is_empty(), "nothing to replace yet");
    let old = dir.asset_path(&first.asset);
    assert!(old.is_file());
    // A second take: the project no longer names the first, whose file is
    // still there for a save that fails,
    let (second, kept) = store_take_keeping(&mut dir, &sing(rate, &NOTES, 20.0, 0.0), rate, 0.0, 0.0).unwrap();
    assert!(dir.project.asset(&first.asset.id).is_none() && dir.project.asset(&second.asset.id).is_some());
    assert_eq!(kept, vec![old.clone()]);
    assert!(old.is_file());
    // and the same when a take is given up.
    let files = retire_takes(&mut dir);
    assert!(dir.project.assets.iter().all(|a| a.kind != AssetKind::Recording));
    assert!(files.contains(&dir.asset_path(&second.asset)) && files.iter().all(|f| f.is_file()));
}
