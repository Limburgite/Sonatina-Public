//! Self-check screens of the song-writing page (`--screen write-…`): each
//! state the page can be in, staged without a worker or a GPU, so that it
//! can be looked at in every language. The form keeps what
//! `--write-caption` and `--write-lyrics` put in it.

use super::*;
use super::takes::{insert_tag, toggle_style};
use ams_infer::compose::Tier;

/// The card the screens pretend to have (the one this was built on).
fn card() -> WorkerInfo {
    WorkerInfo {
        name: "ace-music-flash".into(),
        version: "1-flash".into(),
        torch: "2.10.0+cu130".into(),
        device: "cuda".into(),
        gpu: Some("NVIDIA GeForce RTX 5070 Laptop GPU".into()),
        vram_gb: Some(8.0),
        precisions: vec!["int4".into()],
        capabilities: vec!["text2music".into(), "plan".into(), "score".into(), "stream".into()],
        tier: Some(Tier { name: "8gb".into(), lm: "int4".into(), dit: "bf16".into(), render: "staged".into(), vram_gb: Some(7.96), reason: "8 GB: INT4 language model, staged rendering".into(), can_write: Some(true) }),
    }
}

fn plan() -> Plan {
    Plan { bpm: Some(92.0), key: Some("A minor".into()), time_signature: Some("4".into()), duration: Some(180.0), language: Some("zh".into()), caption: None }
}

impl Writer {
    /// Stage the state `screen` names (`write-running`, `write-streaming`,
    /// …); other screens are left alone.
    pub fn show(&mut self, screen: Option<&str>) {
        let Some(name) = screen.and_then(|s| s.strip_prefix("write-")) else { return };
        if matches!(name, "smart" | "language") { return; }
        self.staged = true;
        let request = SongRequest { duration: 180.0, ..self.request() };
        let song = |stage: Option<Stage>, plan: Option<Plan>, secs: f64| Running {
            original: None,
            title: title_of(&request),
            request: request.clone(),
            out: PathBuf::from("staged.wav"),
            sent: stage.is_some(),
            stage,
            started: Instant::now(),
            stopping: None,
            plan,
            first_sound: None,
            shown_secs: Some(secs),
            version: None,
            retake: None,
        };
        let listen = |secs: f64, at: f64, playing: bool| {
            let mut player = StreamPlayer::with_rate(48_000, 48_000, None);
            if secs > 0.0 {
                player.feed_frames(vec![0.0; (secs * 48_000.0) as usize * 2]);
                player.settle(Duration::from_secs(5));
                player.seek(at);
            }
            if playing {
                player.show_playing();
            }
            Listen { path: PathBuf::from("staged.wav"), player, done: false }
        };
        match name {
            "setup" => {
                self.setup = Setup {
                    python: Err(Missing::Runtime { looked: Vec::new() }),
                    models: Err(Missing::Model { dir: PathBuf::new(), files: vec![String::new(); 11] }),
                    cuda: false,
                };
            }
            "nogpu" => self.known = Some(WorkerInfo { device: "cpu".into(), gpu: None, vram_gb: None, tier: None, ..card() }),
            "smallgpu" => {
                let tier = Tier { name: "small".into(), vram_gb: Some(3.0), reason: "NVIDIA GeForce GTX 1050, 3.0 GB, compute 6.1: songs need a GPU with at least 4 GB".into(), can_write: Some(false), ..Default::default() };
                self.known = Some(WorkerInfo { gpu: Some("NVIDIA GeForce GTX 1050".into()), vram_gb: Some(3.0), tier: Some(tier), ..card() });
            }
            "broken" => self.engine = Engine::Broken("PyTorch: No module named 'torch'".into()),
            "starting" => {
                self.engine = Engine::Starting;
                self.running = Some(song(None, None, 4.0));
            }
            "plan" => {
                self.engine = Engine::Ready(card());
                self.running = Some(song(Some(Stage::Plan { attempt: 1, tokens: 48 }), None, 11.0));
                self.listen = Some(listen(0.0, 0.0, false));
            }
            "running" => {
                self.engine = Engine::Ready(card());
                self.running = Some(song(Some(Stage::Music { step: 1860, of: 4500, seconds: 74.4 }), Some(plan()), 63.0));
                self.listen = Some(listen(0.0, 0.0, false));
            }
            "render" => {
                self.engine = Engine::Ready(card());
                self.running = Some(song(Some(Stage::Diffusion { step: 21, of: 64, window: 2, windows: 4 }), Some(plan()), 212.0));
                self.listen = Some(listen(41.6, 0.0, false));
            }
            "streaming" => {
                self.engine = Engine::Ready(card());
                self.running = Some(song(Some(Stage::Decode { step: 5, of: 8, window: 2, windows: 4 }), Some(plan()), 238.0));
                self.listen = Some(listen(83.2, 31.0, true));
            }
            "stopping" => {
                self.engine = Engine::Ready(card());
                let mut running = song(Some(Stage::Music { step: 1860, of: 4500, seconds: 74.4 }), Some(plan()), 63.0);
                running.stopping = Some(Instant::now());
                self.running = Some(running);
                self.listen = Some(listen(0.0, 0.0, false));
            }
            "ready" => self.engine = Engine::Ready(card()),
            "cancelled" => {
                self.engine = Engine::Ready(card());
                self.said.push((false, tr("已停止，没有留下文件。").to_string()));
            }
            "failed" => {
                self.engine = Engine::Ready(card());
                self.said.push((true, tr("显存不够，没有写完。可以缩短时长再试，或先关掉其他占用显卡的程序。").to_string()));
            }
            "disk" => self.said.push((true, tf!("磁盘空间不足：写这首歌约需 {need} MB，当前仅剩 {free} MB。", need = 152, free = 87))),
            "crashed" => {
                self.engine = Engine::Crashed("RuntimeError: CUDA error: an illegal memory access was encountered".into());
                self.said.push((true, tr("作曲程序意外退出了，可以再试一次。").to_string()));
            }
            "done" => {
                self.engine = Engine::Ready(card());
                if let Some(draft) = self.drafts.first() {
                    self.said.push((false, tf!("生成完成 · {title} · 时长 {length} · 耗时 {time}", title = draft.title, length = clock(draft.secs), time = clock(draft.took))));
                }
            }
            "styles" => {
                // Chips on and off, one turned into "not", tags in the lyrics.
                let mut caption = String::new();
                for word in [tr("流行"), tr("温暖"), tr("女声")] {
                    caption = toggle_style(&caption, word, &tf!("不要{x}", x = word));
                }
                for _ in 0..2 {
                    caption = toggle_style(&caption, tr("鼓"), &tf!("不要{x}", x = tr("鼓")));
                }
                self.caption = caption;
                self.style_tab = 2;
                self.lyrics = insert_tag(&self.lyrics, None, "chorus").0;
                self.versions = 3;
            }
            "variations" | "version-running" => {
                self.engine = Engine::Ready(card());
                let batch = "staged-batch".to_string();
                let base = SongRequest { duration: 64.0, ..request.clone() };
                let made = |n: u32, keep: bool| Draft {
                    path: drafts_folder(Path::new(".")).join(format!("staged-{n}.wav")),
                    title: title_of(&base),
                    request: base.clone(),
                    seed: 20261212 + n as i64,
                    secs: 64.0,
                    took: 52.0,
                    made: "2026-12-13".into(),
                    model: compose::MODEL_NAME.into(),
                    plan: Some(Plan { duration: Some(64.0), ..plan() }),
                    score: None,
                    how: None,
                    version: Some(Version { batch: batch.clone(), number: n, of: 3 }),
                    keep,
                    retake: None,
                };
                if name == "variations" {
                    self.drafts = vec![made(3, false), made(2, true), made(1, false)];
                } else {
                    self.drafts = vec![made(1, false)];
                    let mut running = song(Some(Stage::Decode { step: 3, of: 8, window: 1, windows: 1 }), Some(Plan { duration: Some(64.0), ..plan() }), 31.0);
                    running.version = Some(Version { batch: batch.clone(), number: 2, of: 3 });
                    self.running = Some(running);
                    self.batch = Some(Batch { id: batch, request: base, total: 3, next: 3 });
                    self.listen = Some(listen(20.5, 6.0, true));
                }
            }
            "retake" | "compare" | "retaking" => {
                self.engine = Engine::Ready(card());
                let original = Draft {
                    path: drafts_folder(Path::new(".")).join("staged.wav"),
                    title: title_of(&request),
                    request: request.clone(),
                    seed: 20261213,
                    secs: 125.0,
                    took: 96.0,
                    made: "2026-12-13".into(),
                    model: compose::MODEL_NAME.into(),
                    plan: Some(Plan { duration: Some(125.0), ..plan() }),
                    score: None,
                    how: None,
                    version: None,
                    keep: false,
                    retake: None,
                };
                match name {
                    "retake" => {
                        self.pick = Some(Pick::staged(&original.path, original.secs, 42.24));
                        self.drafts = vec![original];
                    }
                    "compare" => {
                        let take = Draft {
                            path: drafts_folder(Path::new(".")).join("staged-retake.wav"),
                            seed: 4004,
                            retake: Some(RetakeOf { of: "staged.wav".into(), at: 42.24, kept: false }),
                            ..original.clone()
                        };
                        self.drafts = vec![take, original];
                    }
                    _ => {
                        let mut running = song(Some(Stage::Music { step: 2100, of: 3125, seconds: 84.0 }), Some(Plan { duration: Some(125.0), ..plan() }), 24.0);
                        running.retake = Some(RetakeFrom { from: original.path.clone(), at: 42.24 });
                        running.title = original.title.clone();
                        self.running = Some(running);
                        self.listen = Some(listen(42.24, 12.0, false));
                        self.drafts = vec![original];
                    }
                }
            }
            "advanced" => {
                self.advanced = true;
                self.bpm = Some(92);
                self.key = Some("A minor".into());
                self.meter = Some("4".into());
                self.seed = Some(20261213);
                self.score = true;
                self.duration = 0.0;
            }
            _ => {}
        }
    }
}
