//! A project file from someone else must not make the program delete or
//! read files outside the project folder. The asset paths are what a crafted `project.json` could say.

use ams_core::MediaInfo;
use ams_project::{Asset, AssetKind, ProjectDir};

fn asset(id: &str, path: &str, kind: AssetKind) -> Asset {
    Asset {
        id: id.into(),
        original_name: "take.wav".into(),
        path: path.into(),
        kind,
        media: MediaInfo { codec: "pcm_f32le".into(), sample_rate: 48_000, channels: 1, bits_per_sample: Some(32), declared_frames: None, lossless: true },
        decoder: "symphonia".into(),
        timing_exact: true,
        added_ms: 0,
        rights_acknowledged: false,
        derived: None,
    }
}

#[test]
fn singing_again_never_deletes_files_outside_the_project() {
    let temp = tempfile::tempdir().unwrap();
    let victim = temp.path().join("victim.txt");
    std::fs::write(&victim, b"someone else's file").unwrap();
    let elsewhere = temp.path().join("other").join("keep.wav");
    std::fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    std::fs::write(&elsewhere, b"another file").unwrap();

    let root = temp.path().join("song.amsproj");
    let mut dir = ProjectDir::create(&root, "song", 48_000).unwrap();
    let absolute = elsewhere.to_string_lossy().into_owned();
    for (i, path) in ["../victim.txt", r"..\victim.txt", absolute.as_str(), "assets/../../victim.txt", "C:victim.txt", "assets/x.wav:stream"].iter().enumerate() {
        dir.project.assets.push(asset(&format!("evil{i}"), path, AssetKind::Recording));
    }
    // A genuine take inside the project is still removed.
    let inside = root.join("assets").join("take.wav");
    std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
    std::fs::write(&inside, b"my take").unwrap();
    dir.project.assets.push(asset("mine", "assets/take.wav", AssetKind::Recording));
    dir.save().unwrap();

    let (mut dir, _) = ProjectDir::open(&root).unwrap();
    assert_eq!(dir.unsafe_assets().len(), 6);
    for a in dir.unsafe_assets() {
        assert!(dir.asset_path(a).starts_with(&root), "{} -> {}", a.path, dir.asset_path(a).display());
        assert!(!dir.asset_path(a).exists(), "an unsafe asset reads as missing");
    }
    ams_sing::session::discard_takes(&mut dir);
    assert_eq!(std::fs::read(&victim).unwrap(), b"someone else's file");
    assert_eq!(std::fs::read(&elsewhere).unwrap(), b"another file");
    assert!(!inside.exists(), "the project's own take goes as before");
    assert!(dir.project.assets.is_empty());
}
