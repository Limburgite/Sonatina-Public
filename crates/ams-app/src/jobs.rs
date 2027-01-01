//! Long-running work, off the UI thread, reporting real progress.

use crate::lang::tr;
use ams_core::Analysis;
use ams_dsp::PitchTrack;
use ams_engine::Deck;
use ams_infer::{Device, ModelPackage};
use ams_project::ProjectDir;
use ams_sing::session::{load_for_deck, prepare_song, song_key, Key, PrepareStage, SongParts};
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Instant;

/// Everything the singing screen needs, decoded and ready.
pub struct Loaded {
    pub dir: ProjectDir,
    pub parts: SongParts,
    pub melody: Analysis<PitchTrack>,
    pub rate: u32,
    pub backing: Vec<f32>,
    pub vocals: Vec<f32>,
    /// What the voice is corrected by while singing.
    pub key: Option<Key>,
}

/// What went wrong, in the user's language where that is another program's
/// doing and not a fault of the song or of Sonatina.
pub(crate) fn plain(e: &ams_core::Error) -> String {
    match e {
        e if ams_infer::runtime::not_enough_memory(e) => tr("内存不足，人声分离没有完成。请关闭其他程序后再试。").into(),
        // Held or locked. "Access denied" may be that too, or a folder that
        // may not be written to: that stays in the system's words.
        ams_core::Error::Io(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) => tr("文件正被其他程序占用，请稍后再试。").into(),
        e => e.to_string().replace("invalid argument: ", ""),
    }
}

#[test]
fn a_lack_of_memory_and_a_file_in_use_are_said_plainly() {
    let said = |e| plain(&e);
    assert!(!said(ams_core::Error::Invalid(ams_infer::runtime::NOT_ENOUGH_MEMORY.into())).contains("memory for the model"));
    #[cfg(windows)]
    {
        assert!(!said(std::io::Error::from_raw_os_error(32).into()).contains("os error"));
        // A folder that may not be written to is another matter.
        assert!(said(std::io::Error::from_raw_os_error(5).into()).contains("os error 5"));
    }
    assert_eq!(said(ams_core::Error::Invalid("x".into())), "x");
}

pub enum JobEvent {
    Stage { text: String, progress: Option<(usize, usize)> },
    Done(Box<Loaded>),
    Failed(String),
}

pub struct Job {
    pub title: String,
    pub rx: Receiver<JobEvent>,
    pub cancel: Arc<AtomicBool>,
    pub started: Instant,
    pub stage: String,
    pub progress: Option<(usize, usize)>,
    /// When the first model segment finished, for the time estimate.
    pub separating_since: Option<Instant>,
    pub sidecar: Option<PathBuf>,
    pub words: Option<String>,
}

/// Open (or create) the project at `root`, prepare the song and decode both
/// stems for playback. `song` is only needed for a new project.
pub fn start_prepare(root: PathBuf, song: Option<PathBuf>, package: Option<ModelPackage>, ctx: egui::Context) -> Job {
    start_import(root,song,None,package,ctx)
}

pub fn start_import(root: PathBuf, song: Option<PathBuf>, accompaniment: Option<PathBuf>, package: Option<ModelPackage>, ctx: egui::Context) -> Job {
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancelled = cancel.clone();
    let title = root.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let name = title.clone();
    std::thread::spawn(move || {
        let send = |event: JobEvent| {
            let _ = tx.send(event);
            ctx.request_repaint();
        };
        let run = || -> ams_core::Result<Loaded> {
            let check=|| if cancelled.load(Relaxed) { Err(ams_core::Error::Invalid("cancelled".into())) } else { Ok(()) };
            check()?;
            // Work beside the final path. A partial pair is never visible to
            // the library and retries cannot silently reuse the wrong guide.
            let stage=if accompaniment.is_some() {
                Some(tempfile::Builder::new().prefix(".pair-").tempdir_in(root.parent().unwrap())?)
            } else {None};
            let mut dir = if let Some(stage)=&stage {
                ProjectDir::create(stage.path(),&name,48000)?
            } else if root.join("project.json").exists() || root.join("project.json.bak").exists() {
                ProjectDir::open(&root)?.0
            } else {
                ProjectDir::create(&root, &name, 48_000)?
            };
            let prepared = if let (Some(guide),Some(backing))=(&song,&accompaniment) {
                send(JobEvent::Stage {text:tr("提取原唱旋律…").into(),progress:None});
                ams_sing::session::prepare_pair(&mut dir,guide,backing).map_err(|e|match e {
                    ams_core::Error::Invalid(ref msg) if msg=="Invalid stem pair" =>
                        ams_core::Error::Invalid(tr("请选择不同的原唱和伴奏文件，时长差不得超过 100 毫秒。").into()),
                    other=>other
                })?
            } else { match (ams_sing::session::find_parts(&dir), &package) {
                // Already separated: the model is not needed to open the song.
                (Some(parts), _) => {
                    send(JobEvent::Stage { text: tr("读取参考旋律…").into(), progress: None });
                    let melody = ams_sing::reference_melody(&dir, &parts.vocals)?;
                    (parts, melody)
                }
                (None, Some(package)) => {
                    // Only model inference needs the heavy-worker lock.
                    let _slot = crate::model_queue::ticket().acquire(Some(&cancelled))
                        .ok_or_else(|| ams_core::Error::Invalid("cancelled".into()))?;
                    check()?;
                    prepare_song(&mut dir, song.as_deref(), package, Device::Cpu, |stage| {
                    let (text, progress) = match stage {
                        PrepareStage::Importing => (tr("导入并分析歌曲…").to_string(), None),
                        PrepareStage::Separating { done, total } => (tr("分离人声与伴奏…").to_string(), Some((done, total))),
                        PrepareStage::Melody => (tr("提取原唱旋律…").to_string(), None),
                    };
                    send(JobEvent::Stage { text, progress });
                    !cancelled.load(Relaxed)
                })? },
                (None, None) => return Err(ams_core::Error::Invalid(tr("没有安装人声分离模型，无法准备这首歌").into())),
            }};
            check()?;
            let (parts, melody) = prepared;
            send(JobEvent::Stage { text: tr("载入伴奏与原唱…").into(), progress: None });
            let (rate, _) = Deck::output_format()?;
            let backing = load_for_deck(&dir, &parts.accompaniment, rate)?;
            let vocals = load_for_deck(&dir, &parts.vocals, rate)?;
            let key = song_key(&dir, &melody.data);
            check()?;
            if let Some(stage)=stage {
                if root.exists() { return Err(ams_core::Error::Project(tr("这首歌已经在曲库里。").into())); }
                std::fs::rename(stage.path(),&root)?;
                dir.root=root.clone();
            }
            Ok(Loaded { dir, parts, melody, rate, backing, vocals, key })
        };
        send(JobEvent::Stage { text: tr("打开工程…").into(), progress: None });
        match run() {
            Ok(loaded) => send(JobEvent::Done(Box::new(loaded))),
            Err(e) => send(JobEvent::Failed(plain(&e))),
        }
    });
    Job { title, rx, cancel, started: Instant::now(), stage: String::new(), progress: None, separating_since: None, sidecar: None, words: None }
}

#[test]
fn paired_job_publishes_only_complete_projects_and_reopens_without_model() {
    use ams_core::AudioBuffer;
    use ams_media::{write_wav, BitDepth};
    ams_engine::silent_output_only();
    let tmp=tempfile::tempdir().unwrap();
    let root=tmp.path().join("Pair.amsproj");
    let make=|name:&str,hz:f32| {
        let path=tmp.path().join(name);
        let samples=(0..96000).map(|i|0.15*(i as f32 *hz*std::f32::consts::TAU/48000.).sin()).collect();
        write_wav(&path,&AudioBuffer{sample_rate:48000,channels:1,samples},BitDepth::I16,false).unwrap();
        path
    };
    let guide=make("guide.wav",440.);
    let music=make("backing.wav",185.);
    let ctx=egui::Context::default();
    let finish=|job:Job|loop {
        match job.rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap() {
            JobEvent::Done(item)=>break Ok(item),
            JobEvent::Failed(msg)=>break Err(msg),
            _=>{}
        }
    };
    assert!(finish(start_import(root.clone(),Some(guide.clone()),Some(guide.clone()),None,ctx.clone())).is_err());
    assert!(!root.exists());
    let ready=finish(start_import(root.clone(),Some(guide),Some(music),None,ctx.clone())).unwrap();
    assert!(ready.dir.asset_path(&ready.parts.accompaniment).is_file());
    assert_ne!(ready.backing,ready.vocals);
    let reopened=finish(start_prepare(root,None,None,ctx)).unwrap();
    assert_eq!(ready.vocals,reopened.vocals);
    assert_eq!(ready.backing,reopened.backing);
}
