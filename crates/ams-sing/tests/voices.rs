//! Backing voices in the finished song, on a song whose notes are known.

use ams_core::AudioBuffer;
use ams_dsp::fx::ChainSettings;
use ams_dsp::pitch::{track_pitch, HOP_SECS};
use ams_media::{write_wav, BitDepth};
use ams_project::{AssetKind, ProjectDir};
use ams_sing::reference_melody;
use ams_sing::session::*;
use ams_sing::voices::{harmony_key, with_voices, BackingVoices, Interval, VoiceMix};
use std::f32::consts::TAU;
use std::path::Path;

/// C D E F G with vibrato and rests (as in the session tests), mono.
fn sing(rate: u32, cents_off: f32) -> Vec<f32> {
    let mut out = vec![0.0f32; rate as usize / 2];
    let mut phase = 0.0f32;
    for (midi, secs) in NOTES {
        let n = (rate as f32 * secs) as usize;
        for i in 0..n {
            let t = i as f32 / rate as f32;
            let hz = 440.0 * 2f32.powf((midi - 69.0 + cents_off / 100.0 + 0.2 * (TAU * 5.5 * t).sin()) / 12.0);
            phase = (phase + TAU * hz / rate as f32) % TAU;
            let envelope = (i.min(n - i) as f32 / (rate as f32 * 0.03)).min(1.0);
            out.push(0.3 * envelope * (phase.sin() + 0.4 * (2.0 * phase).sin() + 0.2 * (3.0 * phase).sin()));
        }
        out.extend(std::iter::repeat(0.0).take(rate as usize / 2));
    }
    out
}

const NOTES: [(f32, f32); 5] = [(60.0, 1.0), (62.0, 1.0), (64.0, 1.2), (65.0, 0.8), (67.0, 1.5)];

fn known_song(tmp: &Path) -> (ProjectDir, SongParts, ams_dsp::PitchTrack) {
    let rate = 44_100u32;
    let vocal = sing(rate, 0.0);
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

fn channel(audio: &AudioBuffer, c: usize) -> Vec<f32> {
    audio.samples.chunks_exact(2).map(|f| f[c]).collect()
}

fn lufs(mono: &[f32], rate: u32) -> f64 {
    ams_render::measure(&AudioBuffer { sample_rate: rate, channels: 1, samples: mono.to_vec() }).unwrap().0.unwrap()
}

fn median_midi(x: &[f32], rate: u32) -> f32 {
    let track = track_pitch(x, rate, HOP_SECS).unwrap();
    let mut v: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
    v.sort_by(f32::total_cmp);
    v[v.len() / 2]
}

fn voices_stored(dir: &ProjectDir) -> Vec<String> {
    let mut v: Vec<String> = dir.project.assets.iter().filter_map(|a| a.derived.as_ref().filter(|d| d.process == "voices").map(|d| d.output.clone())).collect();
    v.sort();
    v
}

/// The harmony sings the key's thirds over the corrected take, as loud
/// against it as asked and where it was panned; the lead keeps its level;
/// the voices are made once, replaced when the lead changes and deleted
/// with the take.
#[test]
fn backing_voices_join_the_lead_without_moving_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, parts, melody) = known_song(tmp.path());
    let rate = 48_000u32;
    let stored = store_take(&mut dir, &sing(rate, -30.0), rate, 0.0, 0.0).unwrap();
    let tuned = tune_take(&mut dir, &stored, &melody, TuneMode::Studio, 0.0).unwrap();
    let key = harmony_key(None, None, &melody, Some(&stored.pitch), 0);
    assert_eq!(key, Scale { root: 0, kind: ScaleKind::Major });

    // Lead hard left, harmony hard right, chain off: the right channel is
    // the harmony alone.
    let mix = MixSettings { vocal_pan: -1.0, ..MixSettings::default() };
    let harmony = BackingVoices { harmony: Some((Interval::ThirdAbove, VoiceMix { level_db: -6.0, pan: 1.0 })), ..Default::default() };
    let off = ChainSettings::off();
    let (voice, adjusted) = with_voices(&mut dir, &parts, &stored, Some(&tuned.asset), None, &off, mix, &harmony, key).unwrap();
    let voice = voice.expect("a voice with the harmony in it");
    let (left, right) = (channel(&voice, 0), channel(&voice, 1));
    let mut t = 0.5f32;
    for ((midi, secs), third) in NOTES.iter().zip([64.0, 65.0, 67.0, 69.0, 71.0]) {
        let span = |x: &[f32]| x[((t + 0.2) * rate as f32) as usize..((t + secs - 0.2) * rate as f32) as usize].to_vec();
        let (lead, high) = (median_midi(&span(&left), rate), median_midi(&span(&right), rate));
        assert!((lead - midi).abs() < 0.1, "lead {lead} for {midi}");
        assert!((high - third).abs() < 0.12, "harmony {high} over {midi}, wanted {third}");
        t += secs + 0.5;
    }
    let level = lufs(&right, rate) - lufs(&left, rate);
    assert!((level + 6.0).abs() < 0.3, "harmony {level:.2} dB against the lead");

    // The lead's own level in the mix is what it is without the harmony.
    let (_, alone) = mix_take_with(&mut dir, &parts, &stored, Some(&tuned.asset), None, None, mix).unwrap();
    let (_, together) = mix_take_with(&mut dir, &parts, &stored, Some(&tuned.asset), None, Some(&voice), adjusted).unwrap();
    assert!((alone.vocal_gain_db - together.vocal_gain_db).abs() < 1e-3, "{} vs {}", alone.vocal_gain_db, together.vocal_gain_db);
    // Likewise through the vocal chain.
    let chain = ChainSettings::standard();
    let (lead, _) = vocal_chain(&dir, &stored, Some(&tuned.asset), &chain, 0.0).unwrap();
    let both = BackingVoices { double: Some(VoiceMix { level_db: -8.0, pan: 0.3 }), ..harmony };
    let (voice, adjusted) = with_voices(&mut dir, &parts, &stored, Some(&tuned.asset), Some(lead.clone()), &chain, MixSettings::default(), &both, key).unwrap();
    let voice = voice.unwrap();
    assert!(voice.frames() >= lead.frames());
    let (_, alone) = mix_take_with(&mut dir, &parts, &stored, Some(&tuned.asset), None, Some(&lead), MixSettings::default()).unwrap();
    let (_, together) = mix_take_with(&mut dir, &parts, &stored, Some(&tuned.asset), None, Some(&voice), adjusted).unwrap();
    assert!((alone.vocal_gain_db - together.vocal_gain_db).abs() < 1e-3, "{} vs {}", alone.vocal_gain_db, together.vocal_gain_db);
    // Nothing asked for: nothing changes.
    let (same, unchanged) = with_voices(&mut dir, &parts, &stored, Some(&tuned.asset), Some(lead.clone()), &chain, MixSettings::default(), &BackingVoices::default(), key).unwrap();
    assert_eq!((same.unwrap().samples == lead.samples, unchanged), (true, MixSettings::default()));

    // Made once each, then found again.
    assert_eq!(voices_stored(&dir), ["double", "third-above"]);
    let count = dir.project.assets.len();
    with_voices(&mut dir, &parts, &stored, Some(&tuned.asset), None, &off, mix, &both, key).unwrap();
    assert_eq!(dir.project.assets.len(), count, "reused, not made again");
    // Another lead (a different correction): the harmony made from the old
    // one is replaced, not kept beside it.
    let natural = tune_take(&mut dir, &stored, &melody, TuneMode::Natural, 0.0).unwrap();
    let old: Vec<_> = dir.project.assets.iter().filter(|a| a.derived.as_ref().is_some_and(|d| d.process == "voices")).cloned().collect();
    with_voices(&mut dir, &parts, &stored, Some(&natural.asset), None, &off, mix, &both, key).unwrap();
    assert_eq!(voices_stored(&dir), ["double", "third-above"]);
    assert!(old.iter().all(|a| !dir.asset_path(a).exists() && dir.project.asset(&a.id).is_none()));
    // Another interval is kept beside the first (switching back is quick).
    let below = BackingVoices { harmony: Some((Interval::ThirdBelow, VoiceMix { level_db: -6.0, pan: 0.0 })), ..Default::default() };
    with_voices(&mut dir, &parts, &stored, Some(&natural.asset), None, &off, mix, &below, key).unwrap();
    assert_eq!(voices_stored(&dir), ["double", "third-above", "third-below"]);
    // A note changed by hand: a new lead. Its fifth is made; the voices of
    // the natural correction stay, as that correction is still there.
    let edit = |pitch: f32| [NoteEdit { start_secs: 0.5, pitch: Some(pitch), ..Default::default() }];
    let edited = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Natural, 0.0, &edit(61.0)).unwrap();
    let fifth = BackingVoices { harmony: Some((Interval::FifthAbove, VoiceMix { level_db: -6.0, pan: 0.0 })), ..Default::default() };
    with_voices(&mut dir, &parts, &stored, Some(&edited.asset), None, &off, mix, &fifth, key).unwrap();
    assert_eq!(voices_stored(&dir), ["double", "fifth-above", "third-above", "third-below"]);
    let orphan: Vec<_> = dir.project.assets.iter().filter(|a| a.derived.as_ref().is_some_and(|d| d.output == "fifth-above")).cloned().collect();
    // Changed again: that correction is replaced, so the fifth made from
    // it can never be used again and goes, even with the voices off.
    let again = tune_take_edited(&mut dir, &stored, &melody, TuneMode::Natural, 0.0, &edit(59.0)).unwrap();
    assert!(dir.project.asset(&edited.asset.id).is_none(), "one hand-edited correction at a time");
    with_voices(&mut dir, &parts, &stored, Some(&again.asset), None, &off, mix, &BackingVoices::default(), key).unwrap();
    assert_eq!(voices_stored(&dir), ["double", "third-above", "third-below"]);
    assert!(orphan.iter().all(|a| !dir.asset_path(a).exists()));

    // They go with the take.
    let files: Vec<_> = dir.project.assets.iter().filter(|a| a.derived.as_ref().is_some_and(|d| d.process == "voices")).map(|a| dir.asset_path(a)).collect();
    discard_takes(&mut dir);
    assert!(voices_stored(&dir).is_empty());
    assert!(files.iter().all(|f| !f.exists()));
}
