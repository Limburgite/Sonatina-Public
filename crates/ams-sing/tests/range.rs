//! The range of a song and of a singer, on synthetic audio where the right
//! answers are known: the song side through a project (separated vocal,
//! cache), the singer side through the same pitch tracker the live
//! microphone path uses.

use ams_core::AudioBuffer;
use ams_dsp::pitch::{PitchStream, HOP_SECS};
use ams_media::{write_wav, BitDepth};
use ams_project::{AssetKind, Derivation, ProjectDir};
use ams_sing::range::{recommend_key, song_range, take_notes, Fit, RangeTest, TestStep, RANGE_ANALYZER, RANGE_VERSION};
use ams_sing::session::find_parts;
use std::f32::consts::TAU;

/// A voice: `pitch(t)` is the MIDI note at `t` seconds (None = silence),
/// with three harmonics, so the tracker has something like a real voice.
fn voice(rate: u32, secs: f32, pitch: impl Fn(f32) -> Option<f32>) -> Vec<f32> {
    let mut phase = 0.0f32;
    (0..(rate as f32 * secs) as usize)
        .map(|i| {
            let t = i as f32 / rate as f32;
            match pitch(t) {
                Some(midi) => {
                    let hz = 440.0 * 2f32.powf((midi - 69.0) / 12.0);
                    phase = (phase + TAU * hz / rate as f32) % TAU;
                    0.25 * (phase.sin() + 0.5 * (2.0 * phase).sin() + 0.25 * (3.0 * phase).sin())
                }
                None => 0.0,
            }
        })
        .collect()
}

/// Notes (MIDI, seconds) one after another with short rests, with vibrato.
fn melody(rate: u32, notes: &[(f32, f32)]) -> Vec<f32> {
    let mut starts = Vec::new();
    let mut t = 0.3;
    for (m, s) in notes {
        starts.push((t, t + s, *m));
        t += s + 0.12;
    }
    voice(rate, t + 0.3, |x| starts.iter().find(|(a, b, _)| x >= *a && x < *b).map(|(_, _, m)| m + 0.2 * (TAU * 5.5 * x).sin()))
}

#[test]
fn a_songs_range_is_measured_from_its_vocal_and_cached() {
    let tmp = tempfile::tempdir().unwrap();
    let rate = 44_100;
    let mut notes = Vec::new();
    for _ in 0..3 {
        notes.extend([(57.0, 0.6), (60.0, 0.4), (62.0, 0.5), (64.0, 0.8), (62.0, 0.4), (60.0, 0.6)]);
    }
    notes.extend([(69.0, 0.7), (67.0, 0.5), (69.0, 0.8)]);
    let vocal = melody(rate, &notes);
    let write = |name: &str, channels: usize, samples: Vec<f32>| {
        let path = tmp.path().join(name);
        write_wav(&path, &AudioBuffer { sample_rate: rate, channels, samples }, BitDepth::I24, false).unwrap();
        path
    };
    let silence = vec![0.0; vocal.len() * 2];
    // The song itself (stereo, so it is not the same file as its vocal).
    let song = write("song.wav", 2, vocal.iter().flat_map(|v| [*v, *v]).collect());
    let vocal_file = write("vocals.wav", 1, vocal);
    let backing_file = write("accompaniment.wav", 2, silence);
    let mut dir = ProjectDir::create(&tmp.path().join("P.amsproj"), "P", rate).unwrap();
    let source = dir.import(&song, AssetKind::Imported).unwrap();
    for (file, output) in [(&vocal_file, "vocals"), (&backing_file, "accompaniment")] {
        let derivation = Derivation { from: source.asset.id.clone(), process: "separation".into(), output: output.into(), model: "test".into(), model_sha256: String::new(), params: Default::default() };
        dir.add_derived(file, derivation).unwrap();
    }
    let parts = find_parts(&dir).unwrap();

    let range = song_range(&dir, &parts.vocals).unwrap().expect("enough melody");
    // The two climaxes on A4 count; the core is where the verses sit.
    assert!((range.low - 57.0).abs() < 0.3 && (range.high - 69.0).abs() < 0.3, "{range:?}");
    assert!(range.core_low >= range.low && range.core_low <= 60.3 && range.core_high >= 63.7 && range.core_high <= range.high, "{range:?}");
    // Stored with the project's derived data; read back without the audio.
    assert!(dir.cached_analysis::<Option<ams_sing::range::NoteRange>>(&parts.vocals, RANGE_ANALYZER, RANGE_VERSION).is_some());
    std::fs::remove_file(dir.asset_path(&parts.vocals)).unwrap();
    assert_eq!(song_range(&dir, &parts.vocals).unwrap(), Some(range));

    // A C3–G4 singer is told to take it down two semitones.
    let advice = recommend_key((48.0, 67.0), &range, 6);
    assert_eq!((advice.fit, advice.shift, advice.octave), (Fit::High, -2, 0));

    // A take: its held notes, cached beside the recording.
    let take_file = write("take.wav", 1, melody(rate, &[(50.0, 1.0), (53.0, 1.5), (55.0, 0.2)]));
    let take = dir.import(&take_file, AssetKind::Recording).unwrap().asset;
    let held = take_notes(&dir, &take).unwrap();
    let pitches: Vec<f32> = held.iter().map(|n| (n.midi * 10.0).round() / 10.0).collect();
    assert_eq!(pitches.len(), 2, "the 0.2 s note is too short: {held:?}");
    assert!((pitches[0] - 50.0).abs() < 0.3 && (pitches[1] - 53.0).abs() < 0.3, "{held:?}");
    std::fs::remove_file(dir.asset_path(&take)).unwrap();
    assert_eq!(take_notes(&dir, &take).unwrap(), held);

    // As recorded with the microphone turned down: sung at about -55 dBFS,
    // which counts for its score and so for the range.
    let quiet = melody(rate, &[(50.0, 1.0), (53.0, 1.5)]);
    let power = (quiet.iter().map(|x| x * x).sum::<f32>() / quiet.len() as f32).sqrt();
    let quiet_file = write("quiet.wav", 1, quiet.iter().map(|x| x * 0.0019 / power).collect());
    let quiet = dir.import(&quiet_file, AssetKind::Recording).unwrap().asset;
    assert_eq!(take_notes(&dir, &quiet).unwrap().len(), 2);
}

/// The live test on audio, through the microphone path's pitch tracker:
/// hold a comfortable note, glide down and hold, glide up and hold.
#[test]
fn the_range_test_on_a_sung_voice() {
    let rate = 48_000;
    let mut test = RangeTest::new();
    let mut stream = PitchStream::new(rate, HOP_SECS).unwrap();
    let mut frames = Vec::new();
    let mut feed = |test: &mut RangeTest, audio: &[f32]| {
        // In device-sized blocks, as the capture thread hands them over.
        for block in audio.chunks(480) {
            let first = stream.frames_emitted();
            frames.clear();
            stream.push(block, &mut frames);
            for (i, f) in frames.iter().enumerate() {
                test.push(stream.frame_time(first + i as u64), f);
            }
        }
    };
    feed(&mut test, &voice(rate, 2.2, |t| (t > 0.1).then_some(55.0 + 0.25 * (TAU * 5.0 * t).sin())));
    assert_eq!(test.step(), TestStep::Down);
    assert!((test.comfort().unwrap() - 55.0).abs() < 0.15, "{:?}", test.comfort());
    feed(&mut test, &voice(rate, 0.4, |_| None));
    // Glide from G3 down to B♭2 and hold it, then dip to E2 for a moment
    // too short to count.
    feed(&mut test, &voice(rate, 2.9, |t| Some(if t < 1.8 { 55.0 - 5.0 * t } else { 46.0 })));
    feed(&mut test, &voice(rate, 0.3, |_| Some(40.0)));
    feed(&mut test, &voice(rate, 0.5, |_| None));
    let low = test.lowest().expect("the held B♭2").midi;
    assert!((low - 46.0).abs() < 0.15, "{low}");
    test.next();
    // Up from G3 to D#4 and hold it.
    feed(&mut test, &voice(rate, 2.3, |t| Some(if t < 1.2 { 55.0 + 7.0 * t } else { 63.0 })));
    feed(&mut test, &voice(rate, 0.5, |_| None));
    test.next();
    let (lo, hi, comfort) = test.result().unwrap();
    assert!((lo - 46.0).abs() < 0.15 && (hi - 63.0).abs() < 0.15 && (comfort - 55.0).abs() < 0.15, "{lo} {hi} {comfort}");
}

/// Not a check: songs with known melody ranges for looking at the library
/// by eye. `AMS_RANGE_FIXTURES=<library folder> cargo test -p ams-sing
/// --test range -- --ignored` adds them to that library.
#[test]
#[ignore]
fn songs_with_known_ranges_for_the_library() {
    let Some(library) = std::env::var_os("AMS_RANGE_FIXTURES") else { return };
    let library = std::path::PathBuf::from(library);
    let rate = 44_100;
    // A line through `low..=high` that keeps returning to the middle,
    // touching each end a few times.
    let line = |low: f32, high: f32| {
        let mid = ((low + high) / 2.0).round();
        let mut notes = Vec::new();
        for round in 0..3 {
            notes.extend([(mid, 0.6), (mid + 2.0, 0.4), (mid - 1.0, 0.5), (low + round as f32 % 2.0, 0.7), (mid, 0.5), (high - round as f32 % 2.0, 0.7), (mid - 2.0, 0.5)]);
        }
        notes.extend([(low, 0.8), (high, 0.9), (mid, 0.8)]);
        notes
    };
    let songs: [(&str, Option<(f32, f32)>); 6] = [
        ("晚风里的灯", Some((52.0, 64.0))),
        ("高处的云", Some((60.0, 74.0))),
        ("低声说", Some((41.0, 54.0))),
        ("一路向北的长调", Some((44.0, 73.0))),
        ("她的歌", Some((58.0, 76.0))),
        ("只有伴奏的曲子", None),
    ];
    for (name, range) in songs {
        let root = library.join(format!("{name}.amsproj"));
        if root.exists() {
            continue;
        }
        let work = library.join(format!("{name}.wav-tmp"));
        std::fs::create_dir_all(&work).unwrap();
        let vocal = match range {
            Some((low, high)) => melody(rate, &line(low, high)),
            None => vec![0.0; rate as usize * 20],
        };
        let write = |file: &str, channels: usize, samples: Vec<f32>| {
            let path = work.join(file);
            write_wav(&path, &AudioBuffer { sample_rate: rate, channels, samples }, BitDepth::I24, false).unwrap();
            path
        };
        // The song: the voice over a quiet hum, so it is a file of its own.
        let song = write(&format!("{name}.wav"), 2, vocal.iter().enumerate().flat_map(|(i, v)| [*v, *v + 0.01 * (i as f32 * 0.02).sin()]).collect());
        let backing = write("accompaniment.wav", 2, (0..vocal.len()).flat_map(|i| [0.01 * (i as f32 * 0.02).sin(); 2]).collect());
        let vocal_file = write("vocals.wav", 1, vocal);
        let mut dir = ProjectDir::create(&root, name, rate).unwrap();
        let source = dir.import(&song, AssetKind::Imported).unwrap();
        for (file, output) in [(&vocal_file, "vocals"), (&backing, "accompaniment")] {
            let derivation = Derivation { from: source.asset.id.clone(), process: "separation".into(), output: output.into(), model: "fixture".into(), model_sha256: String::new(), params: Default::default() };
            dir.add_derived(file, derivation).unwrap();
        }
        dir.save().unwrap();
        std::fs::remove_dir_all(&work).unwrap();
    }
}
