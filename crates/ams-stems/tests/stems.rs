//! Needs `AMS_TEST_MODEL` (an exported model package) and `AMS_ONNXRUNTIME`;
//! reports itself skipped without them.

use ams_core::AudioBuffer;
use ams_infer::{Device, ModelPackage};
use ams_media::{decode_all, write_wav, BitDepth};
use ams_project::{AssetKind, ProjectDir};
use ams_stems::{separate_into_project, StemLayout};
use std::path::Path;

#[test]
fn stems_become_derived_assets_and_are_reused() {
    let (Some(model), Some(_)) = (std::env::var_os("AMS_TEST_MODEL"), std::env::var_os("AMS_ONNXRUNTIME")) else {
        eprintln!("SKIPPED: set AMS_TEST_MODEL and AMS_ONNXRUNTIME to run this test");
        return;
    };
    let package = ModelPackage::open(Path::new(&model)).unwrap();
    let tmp = tempfile::tempdir().unwrap();

    // 9 s at 48 kHz mono-ish stereo: exercises resampling to the model rate
    // and more than one segment.
    let rate = 48_000u32;
    let frames = rate as usize * 9;
    let mut seed = 77u32;
    let samples: Vec<f32> = (0..frames)
        .flat_map(|i| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let t = i as f32 / rate as f32;
            let hit = (seed as f32 / u32::MAX as f32 - 0.5) * (-((t * 2.0) % 1.0) * 15.0).exp();
            let tone = 0.2 * (t * 2.0 * std::f32::consts::PI * 82.4).sin() + 0.15 * (t * 2.0 * std::f32::consts::PI * 392.0).sin();
            [tone + 0.4 * hit, tone + 0.3 * hit]
        })
        .collect();
    let song = tmp.path().join("song.wav");
    write_wav(&song, &AudioBuffer { sample_rate: rate, channels: 2, samples }, BitDepth::I24, false).unwrap();
    let original = std::fs::read(&song).unwrap();

    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", rate).unwrap();
    let imported = dir.import(&song, AssetKind::Imported).unwrap();
    dir.add_track_for_asset(&imported.asset, imported.stats.frames, "song", 4_800);

    let mut ticks = 0;
    let first = separate_into_project(&mut dir, &imported.asset.id, &package, Device::Cpu, 0, StemLayout::VocalsAndAccompaniment, |_| {
        ticks += 1;
        true
    })
    .unwrap();
    let report = first.report.as_ref().expect("the model ran");
    assert_eq!(report.resampled_from, Some(48_000));
    assert_eq!(ticks, report.segments);
    assert_eq!(first.muted_tracks, 1);
    assert_eq!(first.stems.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["vocals", "accompaniment"]);

    // Original untouched; stems are separate derived assets that remember
    // where they came from and inherit the source's (unconfirmed) rights.
    assert_eq!(std::fs::read(dir.asset_path(&imported.asset)).unwrap(), original);
    for stem in &first.stems {
        let asset = dir.project.asset(&stem.asset_id).unwrap();
        assert_eq!(asset.kind, AssetKind::Derived);
        assert!(!asset.rights_acknowledged);
        let d = asset.derived.as_ref().unwrap();
        assert_eq!((d.from.as_str(), d.process.as_str(), d.model.as_str()), (imported.asset.id.as_str(), "separation", package.manifest.id.as_str()));
        assert_eq!(d.output, stem.name);
        assert_eq!(asset.media.sample_rate, 44_100);
        let track = dir.project.tracks.iter().find(|t| t.id == stem.track_id).unwrap();
        assert_eq!(track.clips[0].start, 4_800, "stems sit where the original sits");
        assert!(!track.mute);
    }
    assert!(dir.project.tracks[0].mute, "the original track is muted, not removed");

    // The two stems together are the model's full output, so they add back
    // up to (approximately) the song.
    let a = decode_all(&dir.asset_path(dir.project.asset(&first.stems[0].asset_id).unwrap())).unwrap();
    let b = decode_all(&dir.asset_path(dir.project.asset(&first.stems[1].asset_id).unwrap())).unwrap();
    assert_eq!(a.frames(), (frames as f64 * 44_100.0 / 48_000.0).round() as usize);
    assert_eq!(a.samples.len(), b.samples.len());

    dir.save().unwrap();
    let assets_before = dir.project.assets.len();
    let tracks_before = dir.project.tracks.len();
    let again = separate_into_project(&mut dir, &imported.asset.id, &package, Device::Cpu, 0, StemLayout::VocalsAndAccompaniment, |_| {
        panic!("nothing should run the second time")
    })
    .unwrap();
    assert!(again.report.is_none());
    assert_eq!(dir.project.assets.len(), assets_before);
    assert_eq!(dir.project.tracks.len(), tracks_before);
    assert_eq!(again.stems.iter().map(|s| &s.asset_id).collect::<Vec<_>>(), first.stems.iter().map(|s| &s.asset_id).collect::<Vec<_>>());
}
