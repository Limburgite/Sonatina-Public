use super::*;
use ams_infer::compose::{Models, Precision, Tier};

#[test]
fn titles_come_from_the_first_sung_line() {
    let request = SongRequest { caption: "warm acoustic pop".into(), lyrics: "[verse]\n\n江上的灯慢慢漂远\n第二句".into(), ..Default::default() };
    assert_eq!(title_of(&request), "江上的灯慢慢漂远");
    let instrumental = SongRequest { instrumental: true, ..request.clone() };
    assert_eq!(title_of(&instrumental), "warm acoustic pop");
    let long = SongRequest { caption: "an extremely long description of a song, with many words".into(), ..Default::default() };
    assert_eq!(title_of(&long), "an extremely long");
}

#[test]
fn titles_in_letters_are_whole_words() {
    let title = |words: &str| title_of(&SongRequest { lyrics: format!("[verse]\n{words}\n"), ..Default::default() });
    for (line, wanted) in [
        ("I still remember the light in your window tonight", "I still remember the light in your"),
        ("Über den Dächern wird es langsam still und dunkel", "Über den Dächern wird es langsam"),
        ("비가 그친 역 앞에서 너를 기다리던 그 밤이 생각나", "비가 그친 역 앞에서 너를 기다리던 그"),
        ("雨の上がった駅のホームで君を待っていた夜", "雨の上がった駅のホームで君を待ってい"),
        ("À bientôt, mon amour !", "À bientôt, mon amour"),
        ("江上的灯慢慢漂远", "江上的灯慢慢漂远"),
    ] {
        assert_eq!(title(line), wanted);
    }
}

/// What the text model is asked for and what the song model is told, for a
/// language that was picked and for one that is only to be seen.
#[test]
fn the_language_of_a_song_is_picked_named_or_read_from_its_words() {
    let library = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(library.path());
    for (caption, wanted) in [
        ("夜のドライブに合うシティポップ", "日本語"), ("비 오는 밤, 잔잔한 발라드", "한국어"), ("warm acoustic pop, sung in German", "Deutsch"),
        ("温暖的民谣，用日语唱", "日本語"), ("一首韩语歌，雨夜", "한국어"), ("eine Ballade auf Deutsch", "Deutsch"), ("雨后的车站，民谣", "简体中文"), ("雨後的車站，民謠", "繁體中文"),
    ] {
        writer.caption = caption.into();
        assert_eq!(writer.words_language().0, wanted, "{caption}");
    }
    writer.caption = "雨后的车站".into();
    for (code, name) in LANGUAGES {
        writer.language = code.to_string();
        assert_eq!(writer.words_language().0, name);
    }
    for (words, told) in [
        ("駅のホームに風が吹く\n君の声を覚えている", "ja"), ("비가 그친 역 앞에서\n너를 기다리던 그 밤", "ko"),
        ("I still remember the light in your window\nAnd the rain is falling on the street", "en"),
        ("Ich höre noch, was du mir sagst\nUnd die Straße ist so still und der Regen fällt", "de"),
        ("雨停在旧车站的门口", "zh"), ("雨停在舊車站的門口", "zh"),
    ] {
        writer.lyrics = words.into();
        writer.language.clear();
        assert_eq!(writer.request().language, told, "{words}");
        writer.language = told.into();
        assert_eq!(writer.request().language, told);
    }
}

#[test]
fn a_draft_used_again_keeps_its_language() {
    let library = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(library.path());
    for (language, words, wanted) in [
        ("ja", "駅のホームに風が吹く", "ja"), ("ko", "비가 그친 역 앞에서", "ko"), ("en", "The rain is falling", "en"), ("de", "Der Regen fällt", "de"),
        ("zh", "雨停在旧车站的门口", "zh"), ("zh", "雨停在舊車站的門口", "zh-hant"), ("zh", "我哋喺車站度等\n佢仲未嚟", "yue"), ("unknown", "Der Regen fällt", ""),
    ] {
        let request = SongRequest { language: language.into(), lyrics: words.into(), ..Default::default() };
        let draft = Draft { path: "x.wav".into(), title: "x".into(), request, seed: 5, secs: 30.0, took: 12.0, made: "2026-12-06".into(), model: "x".into(), plan: None, score: None, how: None, version: None, keep: false, retake: None };
        writer.reuse(&draft);
        assert_eq!((writer.language.as_str(), writer.lyrics.as_str()), (wanted, words));
    }
}

#[test]
fn saved_lyrics_leave_out_section_tags() {
    assert_eq!(sung_lines("[verse]\n江上的灯慢慢漂远\n  第二句  \n\n\n[chorus]\n副歌一句\n[outro]\n"), "江上的灯慢慢漂远\n第二句\n\n副歌一句");
    assert_eq!(sung_lines("[instrumental]"), "");
}

#[test]
fn plans_and_progress_read_as_a_musician_would() {
    let plan = Plan { bpm: Some(92.0), key: Some("E♭ minor".into()), time_signature: Some("6".into()), duration: Some(125.0), language: None, caption: None };
    assert_eq!(plan_line(&plan), format!("92 BPM · {} · 6/8 · 2:05", key_label("E♭ minor")));
    assert_eq!(short_gpu("NVIDIA GeForce RTX 5070 Laptop GPU"), "RTX 5070 Laptop GPU");
    // Rendering moves on across windows, never backwards.
    let mut last = 0.0;
    for window in 1..=3u32 {
        for step in 1..=16u32 {
            let (_, f) = stage_text(Some(Stage::Diffusion { step: 16 * (window - 1) + step, of: 48, window, windows: 3 }));
            assert!(f.unwrap() >= last);
            last = f.unwrap();
        }
        for step in 1..=4 {
            let (_, f) = stage_text(Some(Stage::Decode { step, of: 4, window, windows: 3 }));
            assert!(f.unwrap() >= last);
            last = f.unwrap();
        }
    }
    assert!((last - 1.0).abs() < 1e-6);
    assert!(stage_text(Some(Stage::Plan { attempt: 1, tokens: 3 })).1.is_none(), "no made-up percentage");
}

/// Python for the stand-in worker of ams-infer's tests, which is set up
/// as the program to run.
fn stand_in() -> Option<PathBuf> {
    let python = std::env::var_os("AMS_TEST_PYTHON").map(PathBuf::from).or_else(|| {
        let ok = std::process::Command::new("python").arg("--version").output().ok()?.status.success();
        ok.then(|| PathBuf::from("python"))
    });
    if python.is_none() {
        eprintln!("skipped: no Python (set AMS_TEST_PYTHON)");
    }
    std::env::set_var("AMS_FLASH_WORKER", Path::new(env!("CARGO_MANIFEST_DIR")).join("../ams-infer/tests/fake_flash.py"));
    python
}

/// A page that starts song models, alone in the test program: there is one
/// place for a song model, and the tests run side by side.
struct Alone(Writer, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl std::ops::Deref for Alone {
    type Target = Writer;
    fn deref(&self) -> &Writer { &self.0 }
}
impl std::ops::DerefMut for Alone {
    fn deref_mut(&mut self) -> &mut Writer { &mut self.0 }
}

/// A writer whose setup is the stand-in, in a library of its own.
fn writer(python: PathBuf, library: &Path) -> Alone {
    let place = crate::model_queue::alone_in_tests();
    let mut writer = Writer::new(library);
    writer.setup = Setup { python: Ok(python), models: Ok(Models { dir: library.to_path_buf(), complete: vec![Precision::Int4], present: vec![Precision::Int4] }), cuda: true };
    // The stand-in bypasses lyric generation. Do not depend on a real
    // installation or this machine's default for the AI switch.
    writer.ai_words = true;
    writer.caption = "warm acoustic pop".into();
    writer.duration = 2.0;
    Alone(writer, place)
}

fn pump_while(writer: &mut Writer, busy: impl Fn(&Writer) -> bool) -> Vec<(bool, String)> {
    let mut said = Vec::new();
    let until = Instant::now() + Duration::from_secs(20);
    while busy(writer) && Instant::now() < until {
        said.extend(writer.pump());
        std::thread::sleep(Duration::from_millis(5));
    }
    said
}

/// Traditional words go to the model in Simplified, line for line; the
/// draft, its title, its files and the form keep them as the user wrote
/// them.
#[test]
fn the_model_reads_simplified_and_the_user_traditional() {
    let words = "[verse]\n頭髮被風吹亂了\n皇后只有一隻船\n\n[chorus]\n唱著歌 乾杯";
    let request = |lyrics: &str, caption: &str, language: &str| SongRequest { lyrics: lyrics.into(), caption: caption.into(), language: language.into(), ..Default::default() };
    let sent = for_model(&request(words, "溫柔女聲，鋼琴", "zh"));
    assert_eq!(sent.lyrics, "[verse]\n头发被风吹乱了\n皇后只有一只船\n\n[chorus]\n唱着歌 干杯");
    assert_eq!(sent.lyrics.lines().count(), words.lines().count());
    assert_eq!(sent.caption, "温柔女声，钢琴");
    assert_eq!(for_model(&request(words, "饒舌，薩克斯風，中國風", "zh")).caption, "说唱，萨克斯，中国风");
    // Nothing else is touched: Simplified, Japanese, English, Cantonese.
    for (lyrics, caption, language) in [("头发乱了", "民谣", "zh"), ("愛の国\n会社國", "静かなピアノ", "ja"), ("愛 國 會", "ピアノ", "ja"), ("Lanterns", "warm pop", "en"), ("我哋喺呢裏唱歌\n佢唔知道", "warm pop", "zh")] {
        let request = request(lyrics, caption, language);
        assert_eq!(for_model(&request), request);
    }

    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.caption = "echo 溫柔女聲".into();
    writer.lyrics = words.into();
    writer.score = true;
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    let said = pump_while(&mut writer, |w| w.running());
    let draft = writer.drafts.first().unwrap_or_else(|| panic!("{said:?}")).clone();
    assert_eq!(draft.plan.as_ref().and_then(|p| p.caption.clone()).as_deref(), Some(format!("echo 温柔女声\n{}", sent.lyrics).as_str()), "what the model got");
    assert_eq!((draft.title.as_str(), draft.request.lyrics.as_str(), draft.request.caption.as_str()), ("頭髮被風吹亂了", words, "echo 溫柔女聲"));
    assert!(draft.score.as_ref().unwrap().contains("w: 唱著歌 乾杯"), "{:?}", draft.score);
    let kept = std::fs::read_to_string(draft.path.with_extension("json")).unwrap();
    assert!(kept.contains("頭髮被風吹亂了") && draft.path.file_name().unwrap().to_string_lossy().starts_with("頭髮被風吹亂了"));
    assert!(std::fs::read_to_string(draft.path.with_extension("abc")).unwrap().contains("唱著歌"));
    writer.reuse(&draft);
    assert_eq!((writer.lyrics.as_str(), writer.language.as_str()), (words, "zh-hant"));
    assert_eq!(writer.request().language, "zh");
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    names.sort();
    names
}

/// Opening the page and the status strip only look at files: no worker.
#[test]
fn nothing_starts_until_a_song_is_asked_for() {
    let library = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(library.path());
    let ctx = egui::Context::default();
    for _ in 0..3 {
        writer.seen();
        let _ = writer.status();
        let _ = writer.blocked();
        writer.tidy(&ctx);
        assert!(writer.pump().is_empty());
    }
    assert!(writer.composer.is_none() && writer.worker_pid().is_none() && matches!(writer.engine, Engine::Off));
}

#[test]
fn the_status_says_what_is_missing_and_nothing_more() {
    let library = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(library.path());
    writer.setup = Setup { python: Err(Missing::Runtime { looked: vec![PathBuf::from("C:/somewhere")] }), models: Ok(Models { dir: library.path().into(), complete: vec![Precision::Int4], present: vec![] }), cuda: true };
    assert_eq!(writer.status(), (false, tr("未找到作曲运行环境。").to_string()));
    writer.setup.python = Ok(PathBuf::from("python"));
    writer.setup.models = Err(Missing::Model { dir: library.path().into(), files: vec!["a".into(), "b".into()] });
    let (ok, text) = writer.status();
    assert!(!ok && text == tf!("作曲模型不完整，缺少 {n} 个文件。", n = 2) && !text.contains("ace-music"));
    writer.setup.models = Ok(Models { dir: library.path().into(), complete: vec![Precision::Int4], present: vec![] });
    writer.setup.cuda = false;
    assert_eq!(writer.status().0, writer.setup.can_compute());
    writer.known = Some(WorkerInfo { device: "cpu".into(), tier: Some(Tier { name: "cpu".into(), can_write: Some(true), ..Default::default() }), ..Default::default() });
    assert_eq!(writer.ready_to_write(), writer.setup.can_compute());
    writer.known = None;
    writer.setup.cuda = true;
    assert_eq!(writer.status(), (true, tr("模型就绪").to_string()));
    // A worker that found no usable GPU is remembered after it ended.
    writer.known = Some(WorkerInfo { device: "cpu".into(), ..Default::default() });
    assert!(!writer.status().0 && writer.cannot_write());
    // One that tells its tier decides for itself.
    writer.known = Some(WorkerInfo { device: "cpu".into(), tier: Some(Default::default()), ..Default::default() });
    assert!(writer.status().0);
    // A card too small for any tier (stage 3 says so in its tier).
    writer.known = Some(WorkerInfo { device: "cuda".into(), tier: Some(Tier { name: "small".into(), can_write: Some(false), ..Default::default() }), ..Default::default() });
    assert_eq!(writer.status(), (false, tr("这块显卡的显存不够写歌。").to_string()));
    assert_eq!(writer.blocked(), Some(tr("这块显卡的显存不够写歌。").to_string()));
}

/// The page's writer against the stand-in worker of ams-infer's tests.
#[test]
fn a_song_becomes_a_draft_with_its_plan() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.lyrics = "[verse]\n江上的灯慢慢漂远".into();
    writer.score = true;
    let ctx = egui::Context::default();
    // Asked before the program is up: it starts, then writes.
    writer.generate(library.path(), &ctx).unwrap();
    assert!(writer.running() && writer.worker_pid().is_some());
    let said = pump_while(&mut writer, |w| w.running());
    assert!(!writer.running(), "the song did not finish");
    assert_eq!(writer.drafts.len(), 1, "messages: {said:?}");
    let draft = &writer.drafts[0];
    assert_eq!((draft.title.as_str(), draft.request.language.as_str(), draft.request.duration), ("江上的灯慢慢漂远", "zh", 2.0));
    assert!(draft.model.starts_with("ACE Music v1 Flash"));
    assert_eq!(draft.plan.as_ref().and_then(|p| p.bpm), Some(96.0));
    assert!(draft.score.is_some() && draft.how.as_ref().map_or(false, |h| h.precision == "int4" && h.timing.first_audio.is_some()));
    assert!(draft.path.is_file() && draft.path.starts_with(drafts_folder(library.path())));
    assert_eq!(scan_drafts(library.path()).len(), 1, "kept for next time");
    assert!(said.iter().all(|(error, _)| !error), "{said:?}");
    // Nobody listened: the stream is gone with its memory.
    assert!(writer.listen.is_none());
    assert_eq!(files_in(&drafts_folder(library.path())), ["江上的灯慢慢漂远.abc", "江上的灯慢慢漂远.json", "江上的灯慢慢漂远.take", "江上的灯慢慢漂远.wav"]);

    // The worker stays for the next song; released, it is gone.
    assert!(writer.alive());
    writer.release();
    assert!(writer.composer.is_none() && matches!(writer.engine, Engine::Off) && !writer.cannot_write());
}

#[test]
fn a_song_can_be_heard_while_it_is_written() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.caption = "loud".into();
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    // Listening from the first sound on (no device here: marked as playing).
    pump_while(&mut writer, |w| !w.running.as_ref().map_or(false, |r| r.first_sound.is_some()) && w.running());
    let listen = writer.listen.as_ref().expect("a stream to listen to");
    listen.player.show_playing();
    pump_while(&mut writer, |w| w.running());
    let listen = writer.listen.as_ref().expect("kept to the end while playing");
    assert!(listen.done);
    assert!(listen.player.settle(Duration::from_secs(10)));
    assert!(listen.player.complete() && (listen.player.available_secs() - writer.drafts[0].secs).abs() < 0.01);
    assert!(listen.player.limited(), "the stream went over full scale and was turned down");
    // The stream file is removed once read; the song is the worker's file.
    assert_eq!(files_in(&drafts_folder(library.path())).len(), 3, "the song, its record and its take");
    let audio = ams_media::decode_all(&writer.drafts[0].path).unwrap();
    let peak = audio.samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    assert!((peak - 1.0).abs() < 0.01, "the worker scaled the file to full scale: {peak}");
}

#[test]
fn stop_works_in_every_stage() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.score = true;
    let ctx = egui::Context::default();
    for stage in ["load", "plan", "score", "music", "text", "render", "decode"] {
        let wait = if stage == "render" { "diffusion" } else { stage };
        writer.caption = format!("wait:{wait}");
        writer.generate(library.path(), &ctx).unwrap();
        pump_while(&mut writer, |w| w.running.as_ref().map_or(false, |r| r.stage.as_ref().map(stage_name) != Some(stage)));
        assert_eq!(writer.running.as_ref().and_then(|r| r.stage.as_ref().map(stage_name)), Some(stage));
        writer.stop();
        let said = pump_while(&mut writer, |w| w.running());
        assert!(!writer.running(), "{stage}: did not stop");
        assert!(said.contains(&(false, tr("已停止，没有留下文件。").to_string())), "{stage}: {said:?}");
        assert!(files_in(&drafts_folder(library.path())).is_empty(), "{stage}: files left");
        assert!(writer.listen.is_none());
    }
    // Stopped while the worker is still starting: nothing to wait for.
    writer.release();
    writer.caption = "pop".into();
    writer.generate(library.path(), &ctx).unwrap();
    writer.stop();
    assert!(!writer.running());
    assert!(!writer.starting() && writer.worker_pid().is_none());
    assert_eq!(writer.drafts.len(), 0);
}

#[test]
fn unanswered_startup_retires_worker_and_allows_a_clean_retry() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    let ctx = egui::Context::default();
    writer.versions = 3;
    writer.generate(library.path(), &ctx).unwrap();
    assert!(writer.starting() && writer.batch.is_some());
    writer.running.as_mut().unwrap().started = Instant::now() - START_GRACE;
    writer.tidy(&ctx);
    assert!(!writer.running() && !writer.starting() && writer.worker_pid().is_none());
    assert!(!writer.next_due && writer.batch.is_none());
    assert!(writer.pump().iter().any(|(err,_)| *err));
    writer.versions = 1;
    writer.generate(library.path(), &ctx).unwrap();
    let said = pump_while(&mut writer, |w| w.running());
    assert_eq!(writer.drafts.len(), 1, "{said:?}");
}

/// The model before is still on its way out: the window goes on, the song
/// begins as soon as it has gone, and is given up when it does not go.
#[test]
fn a_song_waits_for_the_model_before_it() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    let ctx = egui::Context::default();
    let before = crate::model_queue::song(Duration::from_secs(20)).expect("free");
    let start = Instant::now();
    writer.generate(library.path(), &ctx).unwrap();
    assert!(start.elapsed() < Duration::from_millis(400), "the window stands still");
    for _ in 0..5 { assert!(writer.pump().is_empty()); }
    assert!(writer.starting() && writer.running() && writer.worker_pid().is_none());
    drop(before);
    let said = pump_while(&mut writer, |w| w.running());
    assert_eq!(writer.drafts.len(), 1, "{said:?}");
    writer.release();
    // Stopped while it waits: nothing is started afterwards.
    let before = crate::model_queue::song(Duration::from_secs(20)).expect("it has gone");
    writer.generate(library.path(), &ctx).unwrap();
    writer.stop();
    drop(before);
    writer.pump();
    assert!(!writer.running() && writer.worker_pid().is_none() && matches!(writer.engine, Engine::Off));
    // It never goes.
    let _before = crate::model_queue::song(Duration::from_secs(20)).expect("free");
    writer.versions = 3;
    writer.generate(library.path(), &ctx).unwrap();
    writer.waiting = Some(Instant::now() - PLACE_GRACE);
    assert!(matches!(writer.pump().as_slice(), [(true, _)]));
    assert!(!writer.running() && writer.batch.is_none() && writer.worker_pid().is_none());
}

#[test]
fn a_stop_that_is_not_answered_ends_the_worker() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.caption = "hang".into();
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    pump_while(&mut writer, |w| !w.running.as_ref().map_or(false, |r| r.sent));
    writer.stop();
    writer.tidy(&ctx);
    assert!(writer.running(), "it is given time");
    writer.running.as_mut().unwrap().stopping = Some(Instant::now() - STOP_GRACE);
    let started = Instant::now();
    writer.tidy(&ctx);
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!writer.running() && writer.composer.is_none() && matches!(writer.engine, Engine::Off));
    assert_eq!(writer.pump().len(), 1);
}

#[test]
fn a_crash_leaves_nothing_and_the_next_song_starts_afresh() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.caption = "crash".into();
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    let said = pump_while(&mut writer, |w| w.running());
    assert!(said.contains(&(true, tr("作曲程序意外退出了，可以再试一次。").to_string())), "{said:?}");
    assert!(matches!(&writer.engine, Engine::Crashed(log) if log.contains("boom")));
    assert!(files_in(&drafts_folder(library.path())).is_empty(), "the unfinished file and the stream are cleared");
    assert!(!writer.cannot_write(), "a crash does not block the next song");
    writer.caption = "after the crash".into();
    writer.generate(library.path(), &ctx).unwrap();
    pump_while(&mut writer, |w| w.running());
    assert_eq!(writer.drafts.len(), 1);
}

#[test]
fn failures_are_told_plainly() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    let ctx = egui::Context::default();
    for (caption, text) in [("oom", tr("显存不够，没有写完。可以缩短时长再试，或先关掉其他占用显卡的程序。")), ("full", tr("磁盘已满，这首歌未能写完。请释放空间后再试。"))] {
        writer.caption = caption.into();
        writer.generate(library.path(), &ctx).unwrap();
        let said = pump_while(&mut writer, |w| w.running());
        assert_eq!(said, [(true, text.to_string())]);
        assert!(files_in(&drafts_folder(library.path())).is_empty());
    }
    assert!(!writer.cannot_write());
}

#[test]
fn the_worker_ends_itself_when_left_idle() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.idle = Duration::from_millis(600);
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    pump_while(&mut writer, |w| w.running());
    assert_eq!(writer.drafts.len(), 1);
    let said = pump_while(&mut writer, |w| w.composer.is_some());
    assert!(writer.composer.is_none() && matches!(writer.engine, Engine::Off), "it said goodbye");
    assert!(said.is_empty(), "a normal end, not a crash: {said:?}");
    assert!(writer.ready_to_write());
    // The next song starts a new one.
    writer.generate(library.path(), &ctx).unwrap();
    pump_while(&mut writer, |w| w.running());
    assert_eq!(writer.drafts.len(), 2);
}

#[test]
fn drafts_are_found_again() {
    let dir = tempfile::tempdir().unwrap();
    let folder = drafts_folder(dir.path());
    std::fs::create_dir_all(&folder).unwrap();
    let path = unused_path(&folder, "夜航: 小调?", "wav");
    assert_eq!(path.file_name().unwrap().to_string_lossy(), "夜航_ 小调_.wav");
    std::fs::write(&path, b"RIFF").unwrap();
    let draft = Draft { path: path.clone(), title: "夜航".into(), request: SongRequest { caption: "pop".into(), ..Default::default() }, seed: 5, secs: 30.0, took: 12.0, made: "2026-12-06".into(), model: "x".into(), plan: None, score: None, how: None, version: None, keep: false, retake: None };
    std::fs::write(path.with_extension("json"), serde_json::to_vec(&draft).unwrap()).unwrap();
    assert_eq!(unused_path(&folder, "夜航: 小调?", "wav").file_name().unwrap().to_string_lossy(), "夜航_ 小调_ (2).wav");
    // A song written with the first song-writing model (ACE-Step 1.5).
    let old = folder.join("江上.wav");
    std::fs::write(&old, b"RIFF").unwrap();
    std::fs::write(
        old.with_extension("json"),
        r#"{"title":"江上","request":{"caption":"folk","lyrics":"江上","instrumental":false,"language":"zh","duration":60.0,"seed":9},"seed":9,"secs":60.0,"took":80.0,"made":"2026-12-01","model":"ACE-Step 1.5.0"}"#,
    )
    .unwrap();
    let found = scan_drafts(dir.path());
    assert_eq!(found.len(), 2);
    let old = found.iter().find(|d| d.title == "江上").unwrap();
    assert_eq!((old.model.as_str(), old.secs, old.plan.is_none()), ("ACE-Step 1.5.0", 60.0, true));
    let new = found.iter().find(|d| d.title == "夜航").unwrap();
    assert_eq!((new.path.clone(), new.seed, new.request.caption.as_str()), (path, 5, "pop"));
}

#[test]
fn leftovers_of_an_old_crash_are_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let folder = drafts_folder(dir.path());
    std::fs::create_dir_all(&folder).unwrap();
    let old = folder.join("a.wav.pcm");
    std::fs::write(&old, b"x").unwrap();
    let file = std::fs::File::options().write(true).open(&old).unwrap();
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(7200)).unwrap();
    drop(file);
    std::fs::write(folder.join("b.wav.part"), b"x").unwrap();
    let _ = Writer::new(dir.path());
    assert_eq!(files_in(&folder), ["b.wav.part"], "only old ones: another window may be writing");
}

#[test]
fn the_terms_are_asked_once_per_revision() {
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(dir.path());
    assert!(!writer.terms_accepted());
    writer.accept_terms(dir.path());
    assert!(Writer::new(dir.path()).terms_accepted());
    std::fs::write(terms_path(dir.path()), r#"{"revision":"2026-01-01"}"#).unwrap();
    assert!(!Writer::new(dir.path()).terms_accepted(), "a revised policy is asked again");
    assert!(terms_text().contains("ACE Music v1 Flash"));
    assert!(flash_about().contains("https://acemusic.ai") && flash_about().contains("ACE Music v1 Flash"));
}

#[test]
fn every_staged_screen_is_settled() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["setup", "nogpu", "broken", "starting", "plan", "running", "render", "streaming", "stopping", "ready", "cancelled", "failed", "disk", "crashed", "done", "advanced", "terms", "smallgpu", "styles", "variations", "version-running", "retake", "compare", "retaking"] {
        let mut writer = Writer::new(dir.path());
        writer.caption = "warm acoustic pop".into();
        writer.show(Some(&format!("write-{name}")));
        assert!(writer.settled() && writer.composer.is_none(), "{name}");
    }
    let mut writer = Writer::new(dir.path());
    writer.show(Some("write-streaming"));
    let listen = writer.listen.as_ref().unwrap();
    assert!((listen.player.available_secs() - 83.2).abs() < 0.01 && (listen.player.position_secs() - 31.0).abs() < 0.01);
}

use super::takes::{insert_tag, mark_of, peaks, retake_point, toggle_style, Mark};

#[test]
fn style_chips_edit_the_description_and_leave_the_rest_alone() {
    let not = |w: &str| format!("no {w}");
    // Added at the end with the description's own separator.
    assert_eq!(toggle_style("", "pop", &not("pop")), "pop");
    assert_eq!(toggle_style("warm acoustic song", "pop", &not("pop")), "warm acoustic song, pop");
    assert_eq!(toggle_style("温暖的原声歌", "流行", "不要流行"), "温暖的原声歌，流行");
    assert_eq!(toggle_style("夜の歌", "ピアノ", "ピアノなし"), "夜の歌、ピアノ");
    assert_eq!(toggle_style("warm, ", "pop", &not("pop")), "warm, pop");
    // On, then "not", then gone; the user's words around it stay as written.
    let on = "warm acoustic song, pop, female vocal";
    assert_eq!(mark_of(on, "Pop", &not("pop")), Mark::On);
    let off = toggle_style(on, "pop", &not("pop"));
    assert_eq!(off, "warm acoustic song, no pop, female vocal");
    assert_eq!(mark_of(&off, "pop", &not("pop")), Mark::Not);
    assert_eq!(toggle_style(&off, "pop", &not("pop")), "warm acoustic song, female vocal");
    assert_eq!(toggle_style("no drums, warm", "drums", &not("drums")), "warm");
    assert_eq!(toggle_style("温暖，不要鼓", "鼓", "不要鼓"), "温暖");
    // A word inside the user's own phrase is not a chip.
    assert_eq!(mark_of("温暖的原声流行", "流行", "不要流行"), Mark::Off);
    assert_eq!(mark_of("electric guitar", "guitar", "no guitar"), Mark::Off);
}

#[test]
fn section_tags_go_in_at_the_cursor_on_lines_of_their_own() {
    assert_eq!(insert_tag("", None, "verse"), ("[verse]\n".to_string(), 8));
    // After a section: a blank line first; the cursor ends on the new section's first line.
    let (text, at) = insert_tag("[verse]\n江上的灯", None, "chorus");
    assert_eq!(text, "[verse]\n江上的灯\n\n[chorus]\n");
    assert_eq!(at, text.chars().count());
    // In the middle of a line the rest of the line follows the tag.
    let (text, at) = insert_tag("一二三四", Some(2), "bridge");
    assert_eq!(text, "一二\n\n[bridge]\n三四");
    assert_eq!(text.chars().nth(at), Some('三'));
    // Before an existing line break no blank line is added after the tag.
    let (text, at) = insert_tag("a\n\nb", Some(3), "outro");
    assert_eq!(text, "a\n\n[outro]\nb");
    assert_eq!(text.chars().nth(at), Some('b'));
    // A cursor past the end counts as the end.
    assert_eq!(insert_tag("x", Some(99), "intro").0, "x\n\n[intro]\n");
}

#[test]
fn retake_points_snap_to_the_models_grid_inside_the_song() {
    assert_eq!(retake_point(42.3, 125.0), Some(42.24));
    assert_eq!(retake_point(0.2, 125.0), Some(1.04));
    assert_eq!(retake_point(200.0, 125.0), Some(124.0));
    assert_eq!(retake_point(5.03, 10.0), Some(4.96));
    assert_eq!(retake_point(1.0, 2.0), None);
    assert_eq!(retake_point(f64::NAN, 60.0), None);
    let picks: Vec<f64> = (0..1000).map(|i| retake_point(i as f64 * 0.0137 + 1.0, 30.0).unwrap()).collect();
    assert!(picks.iter().all(|p| ((p / 0.08).round() * 0.08 - p).abs() < 1e-9 && (1.0..=29.0).contains(p)));
}

#[test]
fn a_waveform_is_the_loudest_sample_of_each_stretch() {
    let mut stereo = vec![0.0f32; 2 * 1000];
    stereo[2 * 10] = -0.5;
    stereo[2 * 999 + 1] = 0.8;
    stereo[2 * 500] = f32::NAN;
    let p = peaks(&stereo, 2, 10);
    assert_eq!(p.len(), 10);
    assert_eq!((p[0], p[5], p[9]), (0.5, 0.0, 0.8));
    assert!(peaks(&[], 2, 10).is_empty());
    assert_eq!(peaks(&[0.25; 6], 2, 10).len(), 10, "more columns than samples still draws");
}

/// Pump, starting the next version whenever one is due (as the window does).
fn pump_versions(writer: &mut Writer, library: &Path, ctx: &egui::Context) -> Vec<(bool, String)> {
    let mut said = Vec::new();
    let until = Instant::now() + Duration::from_secs(30);
    while (writer.running() || writer.next_due) && Instant::now() < until {
        said.extend(writer.pump());
        if writer.next_due {
            writer.next_version(library, ctx).unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    said
}

#[test]
fn versions_are_written_one_after_another_by_one_worker() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.versions = 3;
    writer.seed = Some(70);
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    pump_while(&mut writer, |w| w.worker_pid().is_none() || !w.running.as_ref().map_or(false, |r| r.sent));
    let pid = writer.worker_pid();
    let said = pump_versions(&mut writer, library.path(), &ctx);
    assert_eq!(writer.drafts.len(), 3, "{said:?}");
    assert_eq!(writer.worker_pid(), pid, "the worker stayed loaded between versions");
    let versions: Vec<(u32, u32, i64)> = writer.drafts.iter().map(|d| (d.version.as_ref().unwrap().number, d.version.as_ref().unwrap().of, d.seed)).collect();
    assert_eq!(versions, [(3, 3, 72), (2, 3, 71), (1, 3, 70)]);
    let batch = writer.drafts[0].version.as_ref().unwrap().batch.clone();
    assert!(writer.drafts.iter().all(|d| d.version.as_ref().unwrap().batch == batch) && writer.batch.is_none());
    // Every song keeps what a retake needs.
    assert!(writer.drafts.iter().all(|d| compose::take_file(&d.path).is_file()));
    // Mark one; the rest of the batch goes in one step, and stays gone.
    writer.set_keep(1, true);
    let unmarked = writer.unmarked(&batch);
    assert_eq!(unmarked.len(), 2);
    for path in &unmarked {
        remove_draft_files(path);
    }
    writer.drafts.retain(|d| !unmarked.contains(&d.path));
    let again = scan_drafts(library.path());
    assert_eq!(again.len(), 1);
    assert!(again[0].keep && again[0].version.as_ref().map(|v| v.number) == Some(2));
    assert_eq!(files_in(&drafts_folder(library.path())).len(), 3, "wav, json and take of the kept one");
}

#[test]
fn a_stop_drops_the_versions_not_yet_written() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.versions = 4;
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    // The first is written; the second is stopped while it is written.
    pump_while(&mut writer, |w| w.drafts.is_empty());
    assert!(writer.next_due);
    writer.next_version(library.path(), &ctx).unwrap();
    writer.stop();
    let said = pump_versions(&mut writer, library.path(), &ctx);
    assert!(!writer.running() && !writer.next_due && writer.batch.is_none(), "{said:?}");
    assert_eq!(writer.drafts.len(), 1);
    assert!(said.contains(&(false, tr("已停止，没有留下文件。").to_string())));
}

#[test]
fn a_retake_keeps_the_start_and_is_kept_or_discarded() {
    let Some(python) = stand_in() else { return };
    let library = tempfile::tempdir().unwrap();
    let mut writer = writer(python, library.path());
    writer.duration = 3.0;
    let ctx = egui::Context::default();
    writer.generate(library.path(), &ctx).unwrap();
    pump_while(&mut writer, |w| w.running());
    let original = writer.drafts[0].clone();
    assert!(compose::take_file(&original.path).is_file());
    assert_eq!(writer.retake_refusal(&original), None);
    writer.retake(library.path(), &ctx, 0, 1.53).unwrap();
    assert!(writer.running.as_ref().map_or(false, |r| r.retake.as_ref().map(|t| t.at) == Some(1.52)));
    let said = pump_while(&mut writer, |w| w.running());
    assert_eq!(writer.drafts.len(), 2, "{said:?}");
    let take = writer.drafts[0].clone();
    let of = take.retake.clone().expect("marked as a retake");
    assert_eq!((of.of.as_str(), of.at, of.kept), (original.path.file_name().unwrap().to_str().unwrap(), 1.52, false));
    assert_ne!(take.seed, original.seed);
    assert_eq!((take.title.as_str(), take.request.caption.as_str()), (original.title.as_str(), original.request.caption.as_str()));
    // The sound before the point is the original's, after it the new take's.
    let a = ams_media::decode_all(&original.path).unwrap();
    let b = ams_media::decode_all(&take.path).unwrap();
    let cut = (1.52 * 48_000.0) as usize * 2;
    assert_eq!(a.samples[..cut], b.samples[..cut]);
    assert_ne!(a.samples[cut + 4800..cut + 9600], b.samples[cut + 4800..cut + 9600]);
    // A retake can itself be retaken.
    assert!(compose::take_file(&take.path).is_file() && writer.retake_refusal(&take).is_none());
    // Kept: remembered with the draft.
    writer.drafts[0].retake.as_mut().unwrap().kept = true;
    let kept = writer.drafts[0].clone();
    writer.save_record(&kept);
    assert!(scan_drafts(library.path()).iter().any(|d| d.retake.as_ref().map_or(false, |r| r.kept)));
    // Discarded: its files go, the original's stay.
    remove_draft_files(&take.path);
    assert_eq!(files_in(&drafts_folder(library.path())).len(), 3);
    assert!(original.path.is_file() && compose::take_file(&original.path).is_file());
    // A song written before takes were kept cannot be retaken.
    std::fs::remove_file(compose::take_file(&original.path)).unwrap();
    writer.drafts.retain(|d| d.path == original.path);
    assert!(writer.retake_refusal(&writer.drafts[0]).is_some());
    assert!(writer.retake(library.path(), &ctx, 0, 1.0).is_err() && !writer.running());
}

/// Run separately from the stand-in tests which set AMS_FLASH_WORKER.
#[test]
#[ignore = "requires installed Flash models, CUDA and its Python runtime"]
fn real_worker_stop_crash_restart_and_idle() {
    assert!(std::env::var_os("AMS_FLASH_WORKER").is_none());
    ams_engine::silent_output_only();
    let library = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut w = Writer::new(library.path());
    w.caption = "Warm acoustic folk, fingerpicked guitar".into();
    w.instrumental = true;
    w.seed = Some(417);
    w.idle = Duration::from_secs(3);
    let mut first_pid = None;
    for action in ["cancel", "crash", "retry"] {
        w.duration = if action == "retry" { 10.0 } else { 60.0 };
        w.generate(library.path(), &ctx).unwrap();
        let pid = w.worker_pid().unwrap();
        match action {
            "cancel" => first_pid = Some(pid),
            "crash" => assert_eq!(first_pid, Some(pid)),
            _ => assert_ne!(first_pid, Some(pid)),
        }
        let start = Instant::now();
        let mut acted = false;
        while w.running() {
            assert!(start.elapsed().as_secs() < 240);
            for msg in w.pump() { println!("{action} {msg:?}"); }
            w.tidy(&ctx);
            if !acted && w.running.as_ref().is_some_and(|r| matches!(r.stage,Some(Stage::Diffusion {..})) || r.first_sound.is_some()) {
                acted = true;
                if action == "cancel" { w.stop(); }
                if action == "crash" { w.composer.as_mut().unwrap().kill(); }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        println!("{action}: {:?} pid {pid}", start.elapsed());
        if action != "retry" {
            assert!(acted && w.drafts.is_empty());
            assert!(files_in(&drafts_folder(library.path())).is_empty());
        }
    }
    assert_eq!(w.drafts.len(), 1);
    let until = Instant::now() + Duration::from_secs(25);
    while w.composer.is_some() && Instant::now() < until {
        w.pump();
        std::thread::sleep(Duration::from_millis(80));
    }
    assert!(w.composer.is_none() && matches!(w.engine, Engine::Off));
}

#[test]
fn manual_words_survive_instrumental_preview_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = writer(PathBuf::from("python"), dir.path());
    w.caption.clear();
    w.lyrics = "[verse]\n窗前有棵树\n树上有只鸟\n\n[chorus]\n飞向远方".into();
    let words = w.lyrics.clone();
    assert!(w.blocked().is_none());
    let req = w.request();
    assert!(!req.instrumental && !req.caption.is_empty());
    assert_eq!(req.language, "zh");
    assert_eq!(req.lyrics, words);
    w.caption = "流行女声，95 BPM".into();
    assert_eq!(w.request().bpm, Some(95));
    w.caption = "BPM：120，流行".into();
    assert_eq!(w.request().bpm, Some(120));
    w.bpm = Some(88);
    assert_eq!(w.request().bpm, Some(88));
    w.instrumental = true;
    assert!(w.request().instrumental && w.request().lyrics.is_empty());
    w.instrumental = false;
    w.lyric_draft = Some("新歌词".into());
    assert_eq!(w.request().lyrics, words);
    let draft = w.lyric_draft.take().unwrap();
    w.adopt_words(draft);
    assert_eq!(w.request().lyrics, "新歌词");
    w.undo_words();
    assert_eq!(w.request().lyrics, words);
    w.lyrics.clear();
    w.adopt_words("临时".into());
    w.undo_words();
    assert!(w.lyrics.is_empty());
}

#[test]
fn short_duration_hint_respects_words_and_tempo() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = writer(PathBuf::from("python"), dir.path());
    w.lyrics = "[verse]\n窗前有一棵大树\n".repeat(8);
    w.bpm = Some(95);
    w.duration = 40.;
    assert!(w.short_for_words());
    w.duration = 60.;
    assert!(!w.short_for_words());
    w.duration = 0.;
    assert!(!w.short_for_words());
    w.duration = 10.;
    w.instrumental = true;
    assert!(!w.short_for_words());
    w.instrumental = false;
    w.lyrics = "[verse]\n[chorus]".repeat(10);
    assert!(!w.short_for_words());
}

#[test]
#[ignore = "requires local lyric model and isolated library"]
fn lyric_button_preview_apply_undo_and_cancel() {
    use egui::{Event, PointerButton, Modifiers};
    assert!(std::env::var_os("AMS_LIBRARY").is_some());
    let ctx = egui::Context::default();
    let mut app = App::new(crate::app::Launch { lang:Some("zh-Hans".into()), ..Default::default() });
    theme::setup(&ctx, crate::lang::current());
    app.writer.accept_terms(&app.env.library.clone());
    app.writer.caption = "夏夜海岸的风和灯塔，中文民谣".to_owned();
    app.writer.duration = 25.0;
    app.writer.lyrics = "手写主歌".to_owned();
    let row = Rect::from_min_size(pos2(20.,40.),vec2(600.,34.));
    let frame = |app: &mut App, events| {
        let input = egui::RawInput { events, screen_rect:Some(Rect::from_min_size(Pos2::ZERO,vec2(760.,420.))), ..Default::default() };
        let mut next = 0.;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.ai_switch(ui, row, 35., true);
                app.lyric_assistant(ui, row, 210., true);
                app.lyric_language(ui, row, 360., true);
                let label = if app.writer.lyric_draft.is_some() { tr("采用歌词") } else { tr("生成词稿") };
                next = 210. + widgets::pill_width(ui.painter(),label,false,26.) + 24.;
            });
        });
        next
    };
    let click_at = |app: &mut App, pos: Pos2| {
        frame(app, vec![Event::PointerMoved(pos)]);
        for pressed in [true,false] {
            frame(app,vec![Event::PointerButton { pos, button:PointerButton::Primary, pressed, modifiers:Modifiers::NONE }]);
        }
    };
    let click = |app: &mut App, x| click_at(app,pos2(x,row.center().y));
    frame(&mut app,vec![]);
    click(&mut app,108.);
    assert!(!app.writer.ai_words);
    click(&mut app,230.);
    assert!(app.writer.lyric_job.is_none());
    app.writer.caption = "只写歌词".into();
    app.start_smart(&ctx);
    assert!(app.writer.smart.is_none() && app.writer.lyric_job.is_none());
    assert_eq!(app.writer.request().lyrics,"手写主歌");
    click(&mut app,550.);
    frame(&mut app,vec![]);
    click_at(&mut app,pos2(550.,213.));
    assert_eq!(app.writer.request().language,"en");
    click(&mut app,550.);
    frame(&mut app,vec![]);
    click_at(&mut app,pos2(550.,97.));
    assert!(app.writer.language.is_empty());
    assert_eq!(app.writer.request().language,"zh");
    click(&mut app,47.);
    assert!(app.writer.ai_words);
    app.writer.caption = "夏夜海岸的风和灯塔，中文民谣".to_owned();
    click(&mut app,230.);
    assert!(app.writer.lyric_job.is_some());
    let until = Instant::now()+Duration::from_secs(120);
    while app.writer.lyric_job.is_some() && Instant::now()<until {
        std::thread::sleep(Duration::from_millis(100));
        frame(&mut app,vec![]);
    }
    let draft = app.writer.lyric_draft.clone().expect("model preview");
    assert!(draft.contains("[verse]") && draft.chars().count()>10);
    assert_eq!(app.writer.request().lyrics,"手写主歌");
    click(&mut app,230.);
    assert_eq!(app.writer.request().lyrics,draft);
    let next = frame(&mut app,vec![]);
    click(&mut app,next);
    assert_eq!(app.writer.request().lyrics,"手写主歌");
    click(&mut app,230.);
    let next = frame(&mut app,vec![]);
    click(&mut app,next);
    assert!(app.writer.lyric_job.is_none() && app.writer.lyric_draft.is_none());
    assert_eq!(app.writer.request().lyrics,"手写主歌");
    click(&mut app,230.);
    assert!(app.writer.lyric_job.is_some());
    click(&mut app,108.);
    assert!(!app.writer.ai_words && app.writer.lyric_job.is_none());
    assert_eq!(app.writer.request().lyrics,"手写主歌");
}

#[test]
fn disabling_lyrics_cancels_pending_draft_and_never_submits_empty_vocals() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = writer(PathBuf::from("python"), dir.path());
    assert_eq!(Writer::new(dir.path()).ai_words, crate::lyric_tools::has_lyricist());
    assert!(w.ai_words);
    w.caption = "中文民谣".into();
    w.lyrics = "手写主歌".into();
    w.lyric_draft = Some("待确认的新词".into());
    w.set_ai_words(false);
    assert!(w.lyric_draft.is_none() && w.blocked().is_none());
    assert_eq!(w.request().lyrics,"手写主歌");
    w.lyrics.clear();
    assert!(w.blocked().is_some());
    assert!(w.generate(dir.path(), &egui::Context::default()).is_err());
    assert!(!w.running());
    w.instrumental = true;
    assert!(w.blocked().is_none() && w.request().instrumental);
    w.instrumental = false;
    w.set_ai_words(true);
    assert!(w.blocked().is_none() && w.missing_words());
}

#[test]
#[ignore = "requires installed offline lyric tools, Flash files and an isolated AMS_LIBRARY"]
fn smart_town_lyrics_recover_and_open_terms() {
    assert!(std::env::var_os("AMS_LIBRARY").is_some());
    let ctx = egui::Context::default();
    let mut app = App::new(crate::app::Launch { lang:Some("zh-Hans".into()), ..Default::default() });
    let caption = "描述中国北方一个资源枯竭的小镇";
    app.writer.caption = caption.into();
    app.writer.terms = None;
    app.writer.ai_words = true;
    app.writer.duration = 60.;
    app.writer.versions = 1;
    app.error("unrelated error");
    app.clear_lyric_error();
    assert!(app.message.is_some());
    app.error(tr("本地模型未返回有效结果。"));
    app.start_smart(&ctx);
    // The terms first, then the work that was asked for.
    assert!(app.writer.smart.is_none() && matches!(app.ask, Some(Ask::FlashTerms)));
    app.ask = None;
    app.writer.accept_terms(&app.env.library.clone());
    assert_eq!(app.writer.pending.take(), Some(Pending::Smart));
    app.start_smart(&ctx);
    let until = Instant::now()+Duration::from_secs(240);
    let mut writing = false;
    while let Some(job) = &app.writer.smart {
        assert!(Instant::now()<until);
        writing |= job.writing;
        app.poll_smart(&ctx);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(writing && app.message.is_none(), "{:?}", app.message);
    let req = app.writer.request();
    assert_eq!(req.caption,caption);
    assert!(!req.instrumental && req.lyrics.contains("[chorus]"));
    assert_eq!(req.language,"zh");
    assert_eq!(req.duration,60.);
    assert_eq!(app.writer.versions,1);
    let lines = sung_lines(&req.lyrics).lines().filter(|l| !l.trim().is_empty()).count();
    println!("smart town: {} lines, duration {} s, language {}", lines, req.duration, req.language);
    assert_eq!(lines,8);
    // The terms were agreed to: the song itself follows at once.
    assert!(app.writer.running() && app.ask.is_none());
    app.writer.running = None;
    app.writer.release();

    // A separate opt-in variant lets the real worker finish one, without
    // spending a real allowance or connecting audio devices.
    if std::env::var_os("AMS_TEST_SMART_AUDIO").is_some() {
        assert!(std::env::var_os("AMS_FLASH_WORKER").is_none());
        ams_engine::silent_output_only();
        let dir = tempfile::tempdir().unwrap();
        app.writer.seed = Some(417);
        app.writer.generate(dir.path(), &ctx).unwrap();
        let deadline = Instant::now() + Duration::from_secs(360);
        while app.writer.running() && Instant::now() < deadline {
            for msg in app.writer.pump() { println!("smart audio: {msg:?}"); }
            app.writer.tidy(&ctx);
            std::thread::sleep(Duration::from_millis(50));
        }
        let draft = app.writer.drafts.first().expect("completed WAV");
        assert_eq!(draft.request.lyrics, req.lyrics);
        assert!(draft.path.starts_with(dir.path()));
        let audio = ams_media::decode_all(&draft.path).unwrap();
        assert_eq!((audio.channels, audio.sample_rate), (2,48000));
        assert!(audio.samples.iter().all(|x| x.is_finite()));
        let peak = audio.samples.iter().fold(0.0f32, |m,x| m.max(x.abs()));
        assert!(peak > 0.001 && peak <= 1.001, "peak {peak}");
        println!("smart audio: {:.2}s, peak {peak}, {:?}", draft.secs, draft.how.as_ref().map(|m| (m.precision.as_str(),m.render.as_str(),m.peak_vram_gb)));
        app.writer.release();
    }
}

/// The score of a Japanese song keeps its kanji.
#[test]
fn a_japanese_score_is_not_made_chinese() {
    let lyrics = "[verse]\n夢の歌、夜の東京\n會いたい";
    assert_eq!(like_words("w: 会 社\nw: 声 が 聞 こ え る", lyrics), "w: 会 社\nw: 声 が 聞 こ え る");
}

/// The real models one after the other, in every order the page allows, for
/// `scripts/watch_models.py`, which looks at the processes from outside.
#[test]
#[ignore = "requires the song model, the recogniser, the lyric model and AMS_TEST_VOCALS"]
fn heavy_models_follow_each_other() {
    use crate::lyric_tools::Task;
    let dir = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut w = Writer::new(dir.path());
    let wait = |task: Task| loop {
        if let Some(result) = task.poll() { break result; }
        std::thread::sleep(Duration::from_millis(20));
    };
    let words = |idle| Task::write(ctx.clone(), "雨夜的车站，民谣".into(), "中文".into(), None, 60., idle);
    let song = |w: &mut Writer, load: bool| {
        let place = crate::model_queue::song(Duration::from_secs(20)).expect("no job left");
        w.start(&ctx, place);
        let model = w.composer.as_mut().expect("started");
        loop {
            match model.wait(Duration::from_secs(120)).expect("an answer") {
                Event::Ready(info) => {
                    w.engine = Engine::Ready(info);
                    if !load { break; }
                    model.load().unwrap();
                }
                Event::Loaded => break,
                Event::Failed { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
    };
    let step = |what: &str| println!("STEP {what}");
    step("song model loaded, then words");
    song(&mut w, true);
    let idle = w.take_idle_worker();
    let task = words(idle);
    assert!(crate::lyric_tools::model_busy() && crate::model_queue::song(Duration::ZERO).is_none());
    println!("{}", wait(task).unwrap());
    step("song model let go, words at once");
    song(&mut w, false);
    w.release();
    wait(words(None)).unwrap();
    step("words cancelled, words again at once");
    let task = words(None);
    std::thread::sleep(Duration::from_millis(2500));
    drop(task);
    wait(words(None)).unwrap();
    step("words cancelled, song model at once");
    let task = words(None);
    std::thread::sleep(Duration::from_millis(1500));
    drop(task);
    assert!(crate::model_queue::song(Duration::from_millis(200)).is_none());
    while crate::lyric_tools::model_busy() { std::thread::sleep(Duration::from_millis(1)); }
    song(&mut w, true);
    step("recognition with the song model in memory, cancelled, words at once");
    let voice = PathBuf::from(std::env::var_os("AMS_TEST_VOCALS").unwrap());
    let idle = w.yield_for_asr();
    let task = Task::recognize(ctx.clone(), voice.clone(), "zh", None, idle);
    std::thread::sleep(Duration::from_secs(3));
    assert!(task.poll().is_none(), "still listening");
    drop(task);
    wait(words(None)).unwrap();
    step("words, plan and recognition asked for together");
    let tasks = [words(None), Task::plan(ctx.clone(), "雨夜的车站".into(), None), Task::recognize(ctx.clone(), voice, "zh", None, None)];
    for task in tasks { wait(task).unwrap(); }
    step("done");
}
