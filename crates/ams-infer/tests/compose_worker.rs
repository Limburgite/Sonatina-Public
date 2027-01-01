//! The song-writing client against a stand-in worker (tests/fake_flash.py)
//! that speaks the Flash worker's protocol. Needs a Python:
//! `AMS_TEST_PYTHON`, or `python` on PATH; without one these tests say so
//! and pass.

use ams_infer::compose::{leftovers, Composer, Event, FailKind, Load, SongRequest, Stage};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn python() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AMS_TEST_PYTHON") {
        return Some(PathBuf::from(path));
    }
    let found = std::process::Command::new("python").arg("--version").output().ok()?.status.success();
    found.then(|| PathBuf::from("python"))
}

fn fake() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fake_flash.py")
}

/// The stand-in, with these of its flags switched on (`REFUSE`, `TIER`).
fn start_flagged(dir: &Path, flags: &[&str], idle: Option<Duration>) -> Option<Composer> {
    let Some(python) = python() else {
        eprintln!("skipped: no Python (set AMS_TEST_PYTHON)");
        return None;
    };
    let script = if flags.is_empty() {
        fake()
    } else {
        // As git may have checked it out on Windows.
        let mut text = std::fs::read_to_string(fake()).unwrap().replace("\r\n", "\n");
        for flag in flags {
            text = text.replace(&format!("\n{flag} = False\n"), &format!("\n{flag} = True\n"));
        }
        let script = dir.join(format!("fake_{}.py", flags.join("_")));
        std::fs::write(&script, text).unwrap();
        script
    };
    Some(Composer::start_with(&python, &script, dir, &dir.join("worker.log"), idle, || {}).unwrap())
}

fn start(dir: &Path) -> Option<Composer> {
    start_flagged(dir, &[], None)
}

fn next(composer: &mut Composer) -> Event {
    composer.wait(Duration::from_secs(20)).expect("the worker went quiet")
}

fn ready(composer: &mut Composer) {
    match next(composer) {
        Event::Ready(info) => assert!(info.has_gpu() && info.gpu.as_deref() == Some("Fake GPU"), "{info:?}"),
        other => panic!("unexpected {other:?}"),
    }
}

fn request(caption: &str) -> SongRequest {
    SongRequest { caption: caption.into(), language: "en".into(), duration: 2.0, seed: Some(7), stream: true, ..Default::default() }
}

/// Events until the song ends (done, cancelled, failed or the worker gone).
fn until_end(composer: &mut Composer) -> (Vec<Event>, Event) {
    let mut seen = Vec::new();
    loop {
        match next(composer) {
            end @ (Event::Done(_) | Event::Cancelled | Event::Failed { .. } | Event::Exited { .. }) => return (seen, end),
            other => seen.push(other),
        }
    }
}

#[test]
fn writes_a_song_with_its_plan_score_and_sound() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start(dir.path()) else { return };
    ready(&mut composer);
    assert!(composer.info().unwrap().tier.is_none(), "no tier from a worker that does not tell");

    let out = dir.path().join("songs").join("one.wav");
    composer.generate(&SongRequest { abc: true, ..request("warm acoustic pop") }, &out).unwrap();
    assert!(composer.busy());
    assert!(composer.generate(&request("again"), &out).is_err(), "one song at a time");
    let (seen, end) = until_end(&mut composer);
    let Event::Done(result) = end else { panic!("{end:?}") };

    // Every stage, in order.
    let mut order: Vec<&str> = Vec::new();
    for event in &seen {
        let name = match event {
            Event::Stage(Stage::Loading(Load::Lm)) => "load lm",
            Event::Stage(Stage::Plan { .. }) => "plan",
            Event::Plan(_) => "the plan",
            Event::Stage(Stage::Score { .. }) => "score",
            Event::Score(_) => "the score",
            Event::Stage(Stage::Music { .. }) => "music",
            Event::Stage(Stage::Loading(Load::Dit)) => "load dit",
            Event::Stage(Stage::Loading(Load::Decoder)) => "load decoder",
            Event::Stage(Stage::Loading(Load::Done)) => "loaded",
            Event::Stage(Stage::Text { .. }) => "text",
            Event::Stage(Stage::Diffusion { .. }) => "diffusion",
            Event::Stage(Stage::Decode { .. }) | Event::Pcm(_) => "decode",
            other => panic!("unexpected {other:?}"),
        };
        if order.last() != Some(&name) {
            order.push(name);
        }
    }
    assert_eq!(order, ["load lm", "plan", "the plan", "score", "the score", "music", "load dit", "load decoder", "loaded", "text", "diffusion", "decode"]);
    let Some(Event::Plan(plan)) = seen.iter().find(|e| matches!(e, Event::Plan(_))) else { panic!() };
    assert_eq!((plan.bpm, plan.key.as_deref(), plan.time_signature.as_deref()), (Some(96.0), Some("A minor"), Some("4")));
    let windows: Vec<(u32, u32)> = seen.iter().filter_map(|e| if let Event::Stage(Stage::Diffusion { window, windows, .. }) = e { Some((*window, *windows)) } else { None }).collect();
    assert_eq!((windows.first(), windows.last()), (Some(&(1, 2)), Some(&(2, 2))));

    // The stream grows and holds what it says.
    let samples: Vec<u64> = seen.iter().filter_map(|e| if let Event::Pcm(p) = e { Some(p.samples) } else { None }).collect();
    assert_eq!(samples.len(), 4);
    assert!(samples.windows(2).all(|w| w[0] < w[1]));
    let stream = leftovers(&out)[1].clone();
    assert_eq!(std::fs::metadata(&stream).unwrap().len(), samples.last().unwrap() * 8, "stereo float32 frames");

    assert_eq!((result.seed, result.file.as_path(), result.secs), (7, out.as_path(), 2.0));
    assert_eq!((result.plan.bpm, result.score.is_some(), result.windows, result.precision.as_str()), (Some(96.0), true, 2, "int4"));
    assert_eq!(result.peaks_gib.get("decode"), Some(&(4.4, 5.6)));
    assert!(out.is_file() && !leftovers(&out)[0].exists());
    assert!(!composer.busy());
}

#[test]
fn the_tier_is_read_when_the_worker_tells() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start_flagged(dir.path(), &["TIER"], None) else { return };
    ready(&mut composer);
    let tier = composer.info().unwrap().tier.clone().unwrap();
    assert_eq!((tier.name.as_str(), tier.lm.as_str(), tier.render.as_str()), ("8gb", "int4", "staged"));
}

#[test]
fn cancel_works_in_every_stage_and_the_worker_carries_on() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start(dir.path()) else { return };
    ready(&mut composer);
    for stage in ["load", "plan", "score", "music", "text", "diffusion", "decode"] {
        let out = dir.path().join(format!("{stage}.wav"));
        composer.generate(&SongRequest { abc: true, ..request(&format!("wait:{stage}")) }, &out).unwrap();
        loop {
            let event = next(&mut composer);
            let here = match &event {
                Event::Stage(Stage::Loading(_)) => "load",
                Event::Stage(Stage::Plan { .. }) => "plan",
                Event::Stage(Stage::Score { .. }) => "score",
                Event::Stage(Stage::Music { .. }) => "music",
                Event::Stage(Stage::Text { .. }) => "text",
                Event::Stage(Stage::Diffusion { .. }) => "diffusion",
                Event::Stage(Stage::Decode { .. }) => "decode",
                Event::Done(_) | Event::Cancelled | Event::Failed { .. } | Event::Exited { .. } => panic!("{stage}: ended with {event:?}"),
                _ => "",
            };
            if here == stage {
                composer.cancel();
                break;
            }
        }
        let started = Instant::now();
        let (_, end) = until_end(&mut composer);
        assert_eq!(end, Event::Cancelled, "{stage}");
        assert!(started.elapsed() < Duration::from_secs(5), "{stage}: stopping took {:?}", started.elapsed());
        assert!(!out.exists() && leftovers(&out).iter().all(|f| !f.exists()), "{stage}: files left");
    }
    let out = dir.path().join("after.wav");
    composer.generate(&request("after cancelling"), &out).unwrap();
    assert!(matches!(until_end(&mut composer).1, Event::Done(_)));
    assert!(out.is_file());
}

#[test]
fn a_crash_is_reported_with_the_log_and_the_next_song_starts_afresh() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start(dir.path()) else { return };
    ready(&mut composer);
    let out = dir.path().join("x.wav");
    composer.generate(&request("crash"), &out).unwrap();
    let (seen, end) = until_end(&mut composer);
    match end {
        Event::Exited { log } => assert!(log.contains("boom"), "log was: {log}"),
        other => panic!("unexpected {other:?}"),
    }
    assert!(seen.iter().any(|e| matches!(e, Event::Pcm(_))), "it had published sound");
    // What a dead worker leaves behind is the client's to clear.
    assert!(leftovers(&out).iter().all(|f| f.exists()));
    assert!(composer.exited() && !composer.busy());
    assert!(composer.generate(&request("more"), &dir.path().join("y.wav")).is_err());

    let Some(mut fresh) = start(dir.path()) else { return };
    ready(&mut fresh);
    fresh.generate(&request("again"), &dir.path().join("z.wav")).unwrap();
    assert!(matches!(until_end(&mut fresh).1, Event::Done(_)));
}

#[test]
fn a_worker_killed_from_outside_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start(dir.path()) else { return };
    ready(&mut composer);
    composer.generate(&request("wait:music"), &dir.path().join("k.wav")).unwrap();
    while !matches!(next(&mut composer), Event::Stage(Stage::Music { .. })) {}
    let pid = composer.pid().to_string();
    let killed = if cfg!(windows) {
        std::process::Command::new("taskkill").args(["/PID", &pid, "/F"]).output()
    } else {
        std::process::Command::new("kill").args(["-9", &pid]).output()
    };
    assert!(killed.unwrap().status.success());
    assert!(matches!(until_end(&mut composer).1, Event::Exited { .. }));
    assert!(composer.exited());
}

#[test]
fn an_unanswered_cancel_ends_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start(dir.path()) else { return };
    ready(&mut composer);
    composer.generate(&request("hang"), &dir.path().join("h.wav")).unwrap();
    composer.cancel();
    assert!(composer.wait(Duration::from_millis(300)).is_none(), "the stuck worker said nothing");
    let started = Instant::now();
    composer.kill();
    assert!(started.elapsed() < Duration::from_secs(2), "killing took {:?}", started.elapsed());
    assert!(composer.exited() && !composer.busy());
    assert!(composer.generate(&request("more"), &dir.path().join("i.wav")).is_err());
}

#[test]
fn the_idle_goodbye_is_a_normal_end() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start_flagged(dir.path(), &[], Some(Duration::from_millis(400))) else { return };
    ready(&mut composer);
    let started = Instant::now();
    assert_eq!(next(&mut composer), Event::Idle);
    assert!(started.elapsed() >= Duration::from_millis(300), "it waited its idle time");
    assert!(composer.exited());
    assert!(composer.generate(&request("late"), &dir.path().join("l.wav")).is_err());
}

#[test]
fn a_song_resets_the_idle_time() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start_flagged(dir.path(), &[], Some(Duration::from_millis(700))) else { return };
    ready(&mut composer);
    std::thread::sleep(Duration::from_millis(400));
    composer.generate(&request("pop"), &dir.path().join("p.wav")).unwrap();
    assert!(matches!(until_end(&mut composer).1, Event::Done(_)), "the worker stayed for the song");
    let done = Instant::now();
    assert_eq!(next(&mut composer), Event::Idle);
    assert!(done.elapsed() >= Duration::from_millis(500), "counted from the end of the song: {:?}", done.elapsed());
}

#[test]
fn memory_and_disk_failures_are_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start(dir.path()) else { return };
    ready(&mut composer);
    composer.generate(&request("oom"), &dir.path().join("o.wav")).unwrap();
    assert!(matches!(until_end(&mut composer).1, Event::Failed { kind: FailKind::OutOfMemory, .. }));
    let out = dir.path().join("f.wav");
    composer.generate(&request("full"), &out).unwrap();
    assert!(matches!(until_end(&mut composer).1, Event::Failed { kind: FailKind::DiskFull, .. }));
    assert!(!out.exists() && leftovers(&out).iter().all(|f| !f.exists()));
    composer.unload().unwrap();
    assert_eq!(next(&mut composer), Event::Unloaded);
    composer.generate(&request("after failing"), &dir.path().join("g.wav")).unwrap();
    assert!(matches!(until_end(&mut composer).1, Event::Done(_)));
}

#[test]
fn a_python_without_pytorch_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start_flagged(dir.path(), &["REFUSE"], None) else { return };
    assert!(matches!(next(&mut composer), Event::Failed { kind: FailKind::Runtime, message } if message.contains("torch")));
    assert!(composer.info().is_none());
    assert!(composer.generate(&request("pop"), &dir.path().join("z.wav")).is_err());
}

#[test]
fn a_stuck_worker_is_ended() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut composer) = start(dir.path()) else { return };
    ready(&mut composer);
    composer.generate(&request("hang"), &dir.path().join("h.wav")).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    drop(composer);
    assert!(started.elapsed() < Duration::from_secs(3), "dropping took {:?}", started.elapsed());
}

#[test]
fn the_built_in_worker_is_written_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = ams_infer::compose::write_script(dir.path()).unwrap();
    assert!(path.ends_with("sonatina_acemusic.py"));
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(ams_infer::compose::write_script(dir.path()).unwrap(), path);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), ams_infer::compose::WORKER_SCRIPT);
}
