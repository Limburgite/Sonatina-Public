use ams_core::AudioBuffer;
use ams_media::{write_wav, BitDepth};
use ams_project::{AssetKind, ProjectDir, Recovery};
use std::fs;
use std::path::Path;

fn tone(path: &Path, rate: u32, secs: f32, freq: f32) {
    let frames = (rate as f32 * secs) as usize;
    let samples = (0..frames)
        .flat_map(|i| {
            let s = 0.25 * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin();
            [s, s]
        })
        .collect();
    write_wav(path, &AudioBuffer { sample_rate: rate, channels: 2, samples }, BitDepth::I16, false).unwrap();
}

#[test]
fn create_import_save_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("song.wav");
    tone(&src, 44_100, 2.0, 440.0);
    let before = fs::read(&src).unwrap();

    let root = tmp.path().join("Demo.amsproj");
    let mut dir = ProjectDir::create(&root, "Demo", 44_100).unwrap();
    let out = dir.import(&src, AssetKind::Imported).unwrap();
    assert!(!out.deduplicated && !out.from_cache);
    assert_eq!(out.decode_errors, 0);
    assert_eq!(out.stats.frames, 88_200);
    assert_eq!(out.asset.media.codec, "pcm_s16le");
    assert!(!out.asset.rights_acknowledged, "import must not imply rights");
    dir.add_track_for_asset(&out.asset, out.stats.frames, "Song", 0);
    dir.save().unwrap();

    // Source untouched, stored copy identical.
    assert_eq!(fs::read(&src).unwrap(), before);
    assert_eq!(fs::read(dir.asset_path(&out.asset)).unwrap(), before);

    let (again, recovery) = ProjectDir::open(&root).unwrap();
    assert_eq!(recovery, Recovery::None);
    assert_eq!(again.project.id, dir.project.id);
    assert_eq!(again.project.tracks.len(), 1);
    assert_eq!(again.project.tracks[0].clips[0].length, 88_200);
    let peaks = again.peaks(&again.project.assets[0]).unwrap();
    assert_eq!(peaks.blocks(), (88_200 + 255) / 256);
}

#[test]
fn identical_files_are_stored_once_and_analysis_is_cached() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.wav");
    let b = tmp.path().join("renamed-copy.wav");
    tone(&a, 48_000, 1.0, 220.0);
    fs::copy(&a, &b).unwrap();
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let first = dir.import(&a, AssetKind::Imported).unwrap();
    let second = dir.import(&b, AssetKind::Imported).unwrap();
    assert!(second.deduplicated && second.from_cache);
    assert_eq!(first.asset.id, second.asset.id);
    assert_eq!(first.stats, second.stats);
    assert_eq!(dir.project.assets.len(), 1);
    let stored: Vec<_> = fs::read_dir(dir.root.join("assets")).unwrap().collect();
    assert_eq!(stored.len(), 1, "no temp files or duplicates left behind");
}

#[test]
fn undecodable_input_is_rejected_and_leaves_nothing_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let junk = tmp.path().join("junk.mp3");
    fs::write(&junk, vec![7u8; 4096]).unwrap();
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    assert!(dir.import(&junk, AssetKind::Imported).is_err());
    assert!(dir.project.assets.is_empty());
    assert_eq!(fs::read_dir(dir.root.join("assets")).unwrap().count(), 0);
}

#[test]
fn corrupt_manifest_recovers_from_backup_then_autosave() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("P.amsproj");
    let mut dir = ProjectDir::create(&root, "v1", 48_000).unwrap();
    dir.project.name = "v2".into();
    dir.save().unwrap(); // backup now holds v1
    dir.project.name = "v3".into();
    dir.autosave().unwrap();

    // Simulate a crash half-way through writing the manifest.
    fs::write(root.join("project.json"), b"{ \"format\": \"ams-proj").unwrap();
    let (opened, recovery) = ProjectDir::open(&root).unwrap();
    assert_eq!(recovery, Recovery::FromBackup);
    assert_eq!(opened.project.name, "v1");

    fs::remove_file(root.join("project.json.bak")).unwrap();
    let (opened, recovery) = ProjectDir::open(&root).unwrap();
    assert!(matches!(recovery, Recovery::FromAutosave(_)));
    assert_eq!(opened.project.name, "v3");

    fs::remove_dir_all(root.join("autosave")).unwrap();
    assert!(ProjectDir::open(&root).is_err());
}

#[test]
fn newer_format_is_refused_and_unknown_fields_survive() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("P.amsproj");
    let dir = ProjectDir::create(&root, "P", 48_000).unwrap();
    drop(dir);
    let manifest = root.join("project.json");
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();

    json["lyrics_track"] = serde_json::json!({ "lines": 3 });
    fs::write(&manifest, serde_json::to_vec(&json).unwrap()).unwrap();
    let (mut dir, _) = ProjectDir::open(&root).unwrap();
    dir.save().unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(saved["lyrics_track"]["lines"], 3);

    json["format_version"] = serde_json::json!(999);
    fs::write(&manifest, serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(ProjectDir::open(&root).is_err(), "must not fall back to an older snapshot");
}

/// Needs FFmpeg (set `AMS_FFMPEG`); reports itself skipped without it.
#[test]
fn ffmpeg_only_assets_get_a_decoded_copy_that_is_rebuilt_on_demand() {
    let Some(tools) = ams_media::ffmpeg::tools() else {
        eprintln!("SKIPPED: FFmpeg not found (set AMS_FFMPEG to run this test)");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let wav = tmp.path().join("song.wav");
    tone(&wav, 48_000, 2.0, 440.0);
    let opus = tmp.path().join("song.opus");
    let out = std::process::Command::new(&tools.ffmpeg)
        .args(["-v", "error", "-y", "-i"])
        .arg(&wav)
        .args(["-c:a", "libopus", "-b:a", "128k"])
        .arg(&opus)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let original = fs::read(&opus).unwrap();

    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", 48_000).unwrap();
    let imp = dir.import(&opus, AssetKind::Imported).unwrap();
    assert_eq!(imp.asset.decoder, "ffmpeg");
    assert_eq!(imp.asset.media.codec, "opus");
    assert_eq!(imp.stats.frames, 96_000);
    assert_eq!(imp.decode_errors, 0);
    // The original is what is stored; the decoded copy lives in the cache.
    assert_eq!(fs::read(dir.asset_path(&imp.asset)).unwrap(), original);
    let cache = dir.root.join("cache");
    let copies = |root: &Path| -> usize {
        fs::read_dir(root)
            .unwrap()
            .flat_map(|d| fs::read_dir(d.unwrap().path()).unwrap())
            .filter(|f| f.as_ref().unwrap().file_name() == "decoded.v1.wav")
            .count()
    };
    assert_eq!(copies(&cache), 1);

    let read_all = |dir: &ProjectDir| -> Vec<f32> {
        let mut reader = dir.open_asset(&imp.asset).unwrap();
        assert_eq!(reader.backend(), ams_media::Backend::Symphonia, "reads go through the decoded copy");
        let mut all = Vec::new();
        while let Some(chunk) = reader.next_chunk().unwrap() {
            all.extend_from_slice(chunk);
        }
        all
    };
    let first = read_all(&dir);
    assert_eq!(first.len(), 96_000 * 2);

    // Clearing the cache loses nothing.
    fs::remove_dir_all(&cache).unwrap();
    let second = read_all(&dir);
    assert!(first == second, "rebuilt copy must be identical");
    assert_eq!(copies(&cache), 1);
    let (stats, _, from_cache) = dir.stats(&imp.asset).unwrap();
    assert!(!from_cache);
    assert_eq!(stats, imp.stats);
}
