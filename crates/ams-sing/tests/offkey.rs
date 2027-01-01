//! Off-key takes through the correction exactly as the app runs it, for
//! takes whose intended notes are known. First the benchmark: it writes what
//! came out for a script to judge. Ignored; needs `AMS_OFFKEY` (a job
//! file, see `Job`), and for songs to be separated first `AMS_TEST_MODEL`
//! and `AMS_ONNXRUNTIME`. Then what has to hold on a small made-up song.

use ams_dsp::PitchTrack;
use ams_media::decode_all;
use ams_project::{AssetKind, Derivation, ProjectDir};
use ams_sing::reference_melody;
use ams_sing::session::*;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[derive(Deserialize)]
struct Job {
    /// The song: an original vocal and an accompaniment.
    vocals: PathBuf,
    backing: PathBuf,
    /// Where its project is kept between runs.
    project: PathBuf,
    /// Mix the two and separate them again: the guide as the app gets it.
    #[serde(default)]
    separate: bool,
    /// name, recording, karaoke key change.
    takes: Vec<(String, PathBuf, f32)>,
    /// name, "melody" or "none", what to tune to, tuning preset or strength.
    runs: Vec<Run>,
    out: PathBuf,
}

#[derive(Deserialize)]
struct Run {
    name: String,
    guide: bool,
    /// auto, natural, studio, electronic.
    mode: String,
    /// "" (the mode's own), "scale", "chromatic" or a root and kind ("9 minor").
    #[serde(default)]
    target: String,
    #[serde(default)]
    strength: Option<f32>,
    /// Only these takes; none: all.
    #[serde(default)]
    only: Vec<String>,
}

fn prepare(job: &Job) {
    if job.project.exists() {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let staged = work.path().join("p.amsproj");
    let mut dir = ProjectDir::create(&staged, "p", 44_100).unwrap();
    let (voice, music) = (decode_all(&job.vocals).unwrap(), decode_all(&job.backing).unwrap());
    let samples = (0..music.frames().min(voice.frames()) * 2).map(|i| 0.7 * (music.samples[i] + voice.samples[i / 2 * voice.channels])).collect();
    let song = work.path().join("song.wav");
    ams_media::write_wav(&song, &ams_core::AudioBuffer { sample_rate: 44_100, channels: 2, samples }, ams_media::BitDepth::F32, false).unwrap();
    if job.separate {
        let package = ams_infer::ModelPackage::open(Path::new(&std::env::var_os("AMS_TEST_MODEL").expect("AMS_TEST_MODEL"))).unwrap();
        prepare_song(&mut dir, Some(&song), &package, ams_infer::Device::Cpu, |_| true).unwrap();
    } else {
        let source = dir.import(&song, AssetKind::Imported).unwrap();
        dir.add_track_for_asset(&source.asset, source.stats.frames, "song", 0);
        for (file, output) in [(&job.vocals, "vocals"), (&job.backing, "accompaniment")] {
            let derivation = Derivation { from: source.asset.id.clone(), process: "separation".into(), output: output.into(), model: "test".into(), model_sha256: String::new(), params: Default::default() };
            let stored = dir.add_derived(file, derivation).unwrap();
            dir.add_track_for_asset(&stored.asset, stored.stats.frames, output, 0);
        }
        reference_melody(&dir, &find_parts(&dir).unwrap().vocals).unwrap();
    }
    dir.save().unwrap();
    copy(&staged, &job.project);
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn spec(run: &Run) -> TuneSpec {
    let mut spec = TuneMode::from_key(&run.mode).expect("mode").spec();
    match run.target.as_str() {
        "" => {}
        "chromatic" => spec.target = TuneTarget::Chromatic,
        "scale" => spec.target = TuneTarget::Scale { root: None, kind: ScaleKind::Major },
        named => {
            let (root, kind) = named.split_once(' ').unwrap();
            spec.target = TuneTarget::Scale { root: Some(root.parse().unwrap()), kind: ScaleKind::from_key(kind).unwrap() };
        }
    }
    if let Some(strength) = run.strength {
        spec.options.strength = strength;
    }
    if !run.target.is_empty() || run.strength.is_some() {
        spec.name = "custom";
    }
    spec
}

#[test]
#[ignore = "a benchmark: needs AMS_OFFKEY"]
fn off_key_takes() {
    let jobs: Vec<Job> = serde_json::from_slice(&std::fs::read(std::env::var_os("AMS_OFFKEY").expect("AMS_OFFKEY")).unwrap()).unwrap();
    for job in &jobs {
        prepare(job);
        std::fs::create_dir_all(&job.out).unwrap();
    }
    let all: Vec<(&Job, usize)> = jobs.iter().flat_map(|j| (0..j.takes.len()).map(move |t| (j, t))).collect();
    let next = AtomicUsize::new(0);
    let threads = std::env::var("AMS_OFFKEY_THREADS").ok().and_then(|n| n.parse().ok()).unwrap_or(4usize);
    let failed = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| loop {
                let Some((job, t)) = all.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                let (name, wav, key_shift) = &job.takes[*t];
                let runs: Vec<&Run> = job.runs.iter().filter(|r| r.only.is_empty() || r.only.contains(name)).collect();
                if runs.is_empty() {
                    continue;
                }
                let work = tempfile::tempdir().unwrap();
                let root = work.path().join("p.amsproj");
                copy(&job.project, &root);
                let (mut dir, _) = ProjectDir::open(&root).unwrap();
                let parts = find_parts(&dir).unwrap();
                let melody = reference_melody(&dir, &parts.vocals).unwrap().data;
                let none = PitchTrack { midi: vec![0.0; melody.len()], confidence: vec![0.0; melody.len()], ..melody.clone() };
                let audio = decode_all(wav).unwrap();
                let mono: Vec<f32> = audio.samples.chunks_exact(audio.channels).map(|f| f[0]).collect();
                let take = store_take(&mut dir, &mono, audio.sample_rate, 0.0, 0.0).unwrap();
                for run in runs {
                    let guide = if run.guide { &melody } else { &none };
                    let started = std::time::Instant::now();
                    let tuned = match tune_take(&mut dir, &take, guide, spec(run), *key_shift) {
                        Ok(tuned) => tuned,
                        Err(e) => {
                            failed.lock().unwrap().push(format!("{name} {}: {e}", run.name));
                            continue;
                        }
                    };
                    let secs = started.elapsed().as_secs_f64();
                    let stem = job.out.join(format!("{name}~{}", run.name));
                    let bytes: Vec<u8> = tuned.pitch.midi.iter().flat_map(|m| m.to_le_bytes()).collect();
                    std::fs::write(stem.with_extension("f32"), bytes).unwrap();
                    if std::env::var_os("AMS_OFFKEY_AUDIO").is_some() {
                        std::fs::copy(dir.asset_path(&tuned.asset), stem.with_extension("wav")).unwrap();
                    }
                    let notes: Vec<[f64; 4]> = tuned.notes.iter().map(|n| [n.start_secs, n.end_secs, n.sung as f64, n.placed as f64]).collect();
                    let report = tuned.report.as_ref();
                    let about = serde_json::json!({
                        "offset": tuned.pitch.offset_secs, "hop": tuned.pitch.hop_secs, "notes": notes, "secs": secs,
                        "error_cents": tuned.error_cents, "followed": tuned.followed_melody,
                        "scale": tuned.scale.map(|s| (s.root, s.kind.key())),
                        "skipped_secs": report.map(|r| r.skipped_secs), "corrected_secs": report.map(|r| r.corrected_secs),
                    });
                    std::fs::write(stem.with_extension("json"), about.to_string()).unwrap();
                }
            });
        }
    });
    let failed = failed.into_inner().unwrap();
    assert!(failed.is_empty(), "{failed:#?}");
}

const RATE: u32 = 44_100;
/// Three lines in G major: note and seconds, a pause between the lines.
const LINES: [&[(f32, f64)]; 3] = [
    &[(62.0, 0.4), (67.0, 0.4), (69.0, 0.3), (71.0, 0.6), (69.0, 0.3), (67.0, 0.4), (64.0, 0.4), (62.0, 0.8)],
    &[(67.0, 0.4), (71.0, 0.4), (72.0, 0.3), (74.0, 0.7), (72.0, 0.3), (71.0, 0.4), (66.0, 0.4), (67.0, 0.8)],
    &[(64.0, 0.4), (66.0, 0.3), (67.0, 0.5), (72.0, 0.4), (71.0, 0.4), (69.0, 0.4), (66.0, 0.3), (67.0, 1.0)],
];

/// The tune as somebody sings it, `off(line, note)` semitones away and
/// `late` seconds behind; also where each note is and what was meant.
fn sung(off: impl Fn(usize, usize) -> f32, late: f64) -> (Vec<f32>, Vec<(f64, f64, f32)>) {
    let (mut out, mut meant, mut at, mut phase) = (vec![0.0f32; (14.5 * RATE as f64) as usize], Vec::new(), 1.0 + late, 0.0f32);
    for (l, line) in LINES.iter().enumerate() {
        for (i, (midi, secs)) in line.iter().enumerate() {
            let (from, n) = ((at * RATE as f64) as usize, (secs * RATE as f64) as usize);
            for k in 0..n {
                let t = k as f32 / RATE as f32;
                let hz = ams_dsp::pitch::midi_to_hz(midi + off(l, i) + 0.2 * (std::f32::consts::TAU * 5.5 * t).sin());
                phase = (phase + std::f32::consts::TAU * hz / RATE as f32) % std::f32::consts::TAU;
                let edge = (k.min(n - k) as f32 / (0.02 * RATE as f32)).min(1.0);
                out[from + k] = 0.3 * edge * (phase.sin() + 0.4 * (2.0 * phase).sin() + 0.2 * (3.0 * phase).sin());
            }
            meant.push((at, at + secs, *midi));
            at += secs;
        }
        at += 0.7;
    }
    (out, meant)
}

/// A song with that tune over G, C and D chords.
fn song(at: &Path) -> (ProjectDir, ams_dsp::PitchTrack) {
    song_through(at, &[0.0])
}

/// The same with the tune once for each of `keys`, semitones up.
fn song_through(at: &Path, keys: &[f32]) -> (ProjectDir, ams_dsp::PitchTrack) {
    let voice = keys.iter().flat_map(|up| sung(|_, _| *up, 0.0).0).collect::<Vec<f32>>();
    let once = voice.len() / keys.len();
    let chords: [[f32; 4]; 4] = [[43.0, 59.0, 62.0, 67.0], [48.0, 60.0, 64.0, 67.0], [50.0, 57.0, 62.0, 66.0], [43.0, 59.0, 62.0, 67.0]];
    let backing = (0..voice.len()).flat_map(|i| {
        let t = i as f64 / RATE as f64;
        let up = keys[i / once];
        let v = chords[(t / 1.2) as usize % 4].iter().map(|m| 0.06 * (std::f64::consts::TAU * ams_dsp::pitch::midi_to_hz(*m + up) as f64 * t).sin() as f32).sum::<f32>();
        [v, v]
    }).collect();
    let file = |name: &str, channels, samples| {
        let path = at.join(name);
        ams_media::write_wav(&path, &ams_core::AudioBuffer { sample_rate: RATE, channels, samples }, ams_media::BitDepth::F32, false).unwrap();
        path
    };
    let job = Job { vocals: file("v.wav", 1, voice), backing: file("b.wav", 2, backing), project: at.join("song.amsproj"), separate: false, takes: Vec::new(), runs: Vec::new(), out: PathBuf::new() };
    prepare(&job);
    let (dir, _) = ProjectDir::open(&job.project).unwrap();
    let melody = reference_melody(&dir, &find_parts(&dir).unwrap().vocals).unwrap().data;
    (dir, melody)
}

/// Cents from the note meant to where each note ends up.
fn errors(tuned: &TunedTake, meant: &[(f64, f64, f32)]) -> Vec<f32> {
    meant.iter().map(|(from, to, midi)| {
        let mut heard: Vec<f32> = (0..tuned.pitch.len()).filter(|i| {
            let t = tuned.pitch.time(*i);
            t > from + 0.08 && t < to - 0.05 && tuned.pitch.midi[*i] > 0.0
        }).map(|i| tuned.pitch.midi[i]).collect();
        heard.sort_by(f32::total_cmp);
        heard.get(heard.len() / 2).map_or(f32::NAN, |m| (m - midi) * 100.0)
    }).collect()
}

fn right(errors: &[f32]) -> usize {
    errors.iter().filter(|e| e.abs() <= 35.0).count()
}

/// With the original singer: late, in another key, a line of its own wrong
/// height, notes wrong by a semitone; each ends where the original is.
#[test]
fn with_the_original_every_way_of_being_off_ends_on_its_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, melody) = song(tmp.path());
    let wrong = [0.9f32, -0.6, 0.2, -1.1, 0.7, -0.3, 1.0, -0.8];
    let takes: [(&str, Vec<f32>, f64); 5] = [
        ("late", vec![0.0; 24], 0.35),
        ("early and flat", vec![-0.5; 24], -0.45),
        ("four semitones low", vec![-4.0; 24], 0.1),
        ("one line two semitones low", (0..24).map(|i| if i / 8 == 1 { -2.0 } else { 0.0 }).collect(), 0.1),
        ("all over the place", (0..24).map(|i| wrong[(i * 5 + i / 8) % 8]).collect(), 0.1),
    ];
    for (name, off, late) in takes {
        let (x, meant) = sung(|l, i| off[l * 8 + i], late);
        let take = store_take(&mut dir, &x, RATE, 0.0, 0.0).unwrap();
        for mode in [TuneMode::Natural, TuneMode::Studio, TuneMode::Auto] {
            let tuned = tune_take(&mut dir, &take, &melody, mode.spec(), 0.0).unwrap();
            let errors = errors(&tuned, &meant);
            assert!(tuned.followed_melody && right(&errors) >= 23, "{name}, {mode:?}: {errors:.0?}");
            // And that is what the singer is told.
            let found = &tuned.found;
            let moved: Vec<i32> = found.moved().iter().map(|m| m.1).collect();
            match name {
                "four semitones low" => assert_eq!((found.moved_whole(), moved.as_slice()), (Some(-4), [-4; 3].as_slice())),
                "one line two semitones low" => assert_eq!((found.moved_whole(), moved.as_slice()), (None, [-2].as_slice())),
                _ => {}
            }
            assert!(found.lines.len() == 3 && found.own_lines().is_empty() && found.key == Some(Scale { root: 7, kind: ScaleKind::Major }), "{name}: {found:?}");
        }
    }
}

/// A line that is not the original's melody is left as it was sung, and the
/// report says so; the lines around it are corrected.
#[test]
fn a_line_of_another_melody_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, melody) = song(tmp.path());
    let other = [67.0f32, 62.3, 64.0, 65.3, 70.2, 73.4, 72.0, 61.6];
    let off = |l: usize, i: usize| if l == 1 { other[i] - LINES[1][i].0 } else { -0.4 };
    let (x, meant) = sung(off, 0.1);
    let take = store_take(&mut dir, &x, RATE, 0.0, 0.0).unwrap();
    let tuned = tune_take(&mut dir, &take, &melody, TuneMode::Auto.spec(), 0.0).unwrap();
    let errors = errors(&tuned, &meant);
    assert!(right(&errors[..8]) == 8 && right(&errors[16..]) == 8, "{errors:.0?}");
    for (i, e) in errors[8..16].iter().enumerate() {
        assert!((e - 100.0 * off(1, i)).abs() < 12.0, "note {i} moved: {errors:.0?}");
    }
    assert!(tuned.report.as_ref().unwrap().skipped_secs > 2.5, "{:?}", tuned.report);
}

/// Without it, a singer off by the same amount throughout is put on the
/// song's notes whatever is chosen, up to more than a semitone; a single
/// wrong note stays one note.
#[test]
fn without_the_original_a_steady_offset_is_taken_out() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, _) = song(tmp.path());
    let none = ams_dsp::PitchTrack::default();
    let scale = |root| TuneTarget::Scale { root, kind: ScaleKind::Major };
    for off in [0.0f32, -0.5, 0.5, -0.8, 0.8, -1.2, 1.2] {
        let (x, meant) = sung(|_, i| off + if i % 2 == 0 { 0.07 } else { -0.07 }, 0.1);
        let take = store_take(&mut dir, &x, RATE, 0.0, 0.0).unwrap();
        for (name, target) in [("fallback", TuneTarget::Melody), ("estimated key", scale(None)), ("G major", scale(Some(7))), ("chromatic", TuneTarget::Chromatic)] {
            let spec = TuneSpec { target, ..TuneMode::Studio.spec() };
            let tuned = tune_take(&mut dir, &take, &none, spec, 0.0).unwrap();
            let errors = errors(&tuned, &meant);
            assert!(!tuned.followed_melody && right(&errors) >= 23, "{off:+} {name}: {errors:.0?}");
        }
    }
}

/// With the original: a second voice in the song's key, thirds above it or
/// sixths below, stays a second voice, its own small errors put right.
#[test]
fn a_second_voice_beside_the_original_stays_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, melody) = song(tmp.path());
    const G: [f32; 7] = [7.0, 9.0, 11.0, 12.0, 14.0, 16.0, 18.0];
    let interval = |midi: f32, steps: i32| {
        let at = G.iter().position(|g| (midi - g).rem_euclid(12.0) == 0.0).unwrap() as i32 + steps;
        G[at.rem_euclid(7) as usize] + 12.0 * at.div_euclid(7) as f32 - G[(at - steps) as usize]
    };
    for steps in [2, -5] {
        let (x, meant) = sung(|l, i| interval(LINES[l][i].0, steps) + if i % 2 == 0 { 0.2 } else { -0.2 }, 0.1);
        let own: Vec<(f64, f64, f32)> = meant.iter().map(|(a, b, m)| (*a, *b, m + interval(*m, steps))).collect();
        let take = store_take(&mut dir, &x, RATE, 0.0, 0.0).unwrap();
        for mode in [TuneMode::Natural, TuneMode::Studio, TuneMode::Auto] {
            let tuned = tune_take(&mut dir, &take, &melody, mode.spec(), 0.0).unwrap();
            let errors = errors(&tuned, &own);
            assert!(errors.iter().filter(|e| e.abs() < 21.0).count() >= 23, "{steps} steps, {mode:?}: {errors:.0?}");
            assert!(tuned.found.own_lines().len() == 3 && tuned.found.moved().is_empty(), "{:?}", tuned.found);
        }
    }
}

/// Without it: the last part of a song is a semitone or two higher and sung
/// so. Nothing is out of tune, and nothing is moved.
#[test]
fn without_the_original_a_change_of_key_is_heard() {
    let none = ams_dsp::PitchTrack::default();
    for up in [1.0f32, 2.0] {
        let tmp = tempfile::tempdir().unwrap();
        let (mut dir, _) = song_through(tmp.path(), &[0.0, 0.0, up]);
        let (mut x, mut meant) = (Vec::new(), Vec::new());
        for key in [0.0, 0.0, up] {
            let at = x.len() as f64 / RATE as f64;
            let (part, notes) = sung(|_, i| key + if i % 2 == 0 { 0.1 } else { -0.1 }, 0.1);
            x.extend(part);
            meant.extend(notes.into_iter().map(|(a, b, m)| (a + at, b + at, m + key)));
        }
        // The recording begins later than the song.
        let from = 0.9f64;
        let take = store_take(&mut dir, &x[(from * RATE as f64) as usize..], RATE, from, 0.0).unwrap();
        for (name, target) in [("fallback", TuneTarget::Melody), ("estimated key", TuneTarget::Scale { root: None, kind: ScaleKind::Major }), ("G major", TuneTarget::Scale { root: Some(7), kind: ScaleKind::Major })] {
            let tuned = tune_take(&mut dir, &take, &none, TuneSpec { target, ..TuneMode::Studio.spec() }, 0.0).unwrap();
            let errors = errors(&tuned, &meant);
            assert!(errors.iter().all(|e| e.abs() < 25.0), "{up:+} {name}: {errors:.0?}");
        }
    }
}

/// Without it: a take three semitones up is a take in another key, not one
/// full of mistakes. It is put right there and the singer is told so; the
/// harmony is built there too.
#[test]
fn without_the_original_a_take_in_its_own_key_keeps_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut dir, _) = song(tmp.path());
    let none = ams_dsp::PitchTrack::default();
    let (x, meant) = sung(|_, i| 3.0 + if i % 2 == 0 { 0.12 } else { -0.12 }, 0.1);
    let own: Vec<(f64, f64, f32)> = meant.iter().map(|(a, b, m)| (*a, *b, m + 3.0)).collect();
    let take = store_take(&mut dir, &x, RATE, 0.0, 0.0).unwrap();
    let tuned = tune_take(&mut dir, &take, &none, TuneSpec { target: TuneTarget::Melody, ..TuneMode::Studio.spec() }, 0.0).unwrap();
    let errors = errors(&tuned, &own);
    assert!(errors.iter().all(|e| e.abs() < 16.0), "{errors:.0?}");
    let b_flat = Scale { root: 10, kind: ScaleKind::Major };
    assert_eq!((tuned.found.key, tuned.found.own_key, tuned.found.heard), (Some(b_flat), Some(3), true));
    assert_eq!(ams_sing::voices::harmony_key(None, tuned.found.key, &none, Some(&take.pitch), 0), b_flat);
}
