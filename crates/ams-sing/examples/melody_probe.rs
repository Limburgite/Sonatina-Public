//! The reference melody of stem files, for measuring it from a script:
//! each line of standard input is `<vocals.wav>|<accompaniment.wav>` (the
//! second may be empty: then the vocals are treated as a solo voice), each
//! line of standard output the melody as JSON (`hop`, `offset`, `midi`).
//! Goes through a scratch project, so it is the melody the app would use.

use ams_project::{AssetKind, Derivation, ProjectDir};
use ams_sing::reference_melody;
use std::io::BufRead;
use std::path::Path;

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("request");
        let (vocals, backing) = line.trim().split_once('|').expect("vocals|accompaniment");
        let temp = tempfile::tempdir().expect("scratch folder");
        let mut dir = ProjectDir::create(&temp.path().join("probe.amsproj"), "probe", 44_100).expect("project");
        let asset = if backing.is_empty() {
            dir.import(Path::new(vocals), AssetKind::Imported).expect("vocals").asset
        } else {
            let meta = |output: &str| Derivation {
                from: "probe".into(), process: "separation".into(), output: output.into(),
                model: "probe".into(), model_sha256: String::new(), params: Default::default(),
            };
            let asset = dir.add_derived(Path::new(vocals), meta("vocals")).expect("vocals").asset;
            dir.add_derived(Path::new(backing), meta("accompaniment")).expect("accompaniment");
            asset
        };
        let melody = reference_melody(&dir, &asset).expect("melody").data;
        println!("{}", serde_json::json!({ "hop": melody.hop_secs, "offset": melody.offset_secs, "midi": melody.midi, "confidence": melody.confidence }));
    }
}
