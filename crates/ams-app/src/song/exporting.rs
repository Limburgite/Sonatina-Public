//! Interactive mix and MIDI export. The normal song builder supplies the
//! render. The encoder has no access to the destination file; only the UI
//! may publish a finished, still-current result by a same-volume rename.
use super::{midi::{MidiExport, MidiSource}, Recipe, Song};
use crate::{app::App, env::Settings, lang::{self, tr}, theme, widgets};
use ams_core::{AudioBuffer, Error, Result};
use ams_project::Lyrics;
use ams_sing::session::{self, ExportSpec, MixReport};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering::Relaxed}};
use std::thread::JoinHandle;

#[derive(Clone, Copy)]
pub(crate) enum Output {
    Audio(&'static str, ExportSpec),
    Midi(bool),
}

pub(crate) struct ExportJob {
    root: PathBuf,
    path: PathBuf,
    previous: Option<FileStamp>,
    name: String,
    recipe: Option<Recipe>,
    lyrics: Option<Lyrics>,
    output: Output,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<Result<Staged>>>,
}

enum Source {
    Audio(Arc<AudioBuffer>, ExportSpec, MixReport, String, Option<Lyrics>),
    Midi(Box<MidiSource>, PathBuf),
}

enum Report {
    Audio(MixReport, Option<std::io::Result<()>>),
    Midi(MidiExport),
}

struct Staged {
    folder: tempfile::TempDir,
    file: PathBuf,
    report: Report,
}

/// Only the file picked in the dialog may be replaced. If the user
/// picked an unused name, a later arrival must not be overwritten even
/// in the interval between a metadata check and publication.
#[derive(PartialEq, Eq, Debug)]
struct FileStamp {
    size: u64,
    created: Option<std::time::SystemTime>,
    modified: std::time::SystemTime,
}

fn stamp(path: &Path) -> std::io::Result<Option<FileStamp>> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(Some(FileStamp {
            size: m.len(), created: m.created().ok(), modified: m.modified()?,
        })),
        Ok(_) => Err(std::io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn commit(file: PathBuf, to: &Path, previous: Option<&FileStamp>) -> std::io::Result<()> {
    if let Some(expected) = previous {
        if stamp(to)?.as_ref() != Some(expected) {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        std::fs::rename(file, to)
    } else {
        tempfile::TempPath::try_from_path(file)?.persist_noclobber(to).map_err(|e| e.error)
    }
}

fn stopped() -> Error { Error::Invalid("cancelled".into()) }
fn failed() -> Error { Error::Invalid(tr("成品生成失败。").into()) }

impl Staged {
    fn write(parent: PathBuf, source: Source, cancel: &AtomicBool) -> Result<Self> {
        let check = || if cancel.load(Relaxed) { Err(stopped()) } else { Ok(()) };
        check()?;
        let folder = tempfile::Builder::new().prefix(".sonatina-export-").tempdir_in(parent)?;
        let mut file = folder.path().join("render");
        let report = match source {
            Source::Audio(mix, spec, report, name, lyrics) => {
                file.set_extension(spec.format.extension());
                let tags = ams_media::Tags {
                    title: Some(name.clone()), lyrics: lyrics.as_ref().map(ams_sing::to_lrc),
                    ..Default::default()
                };
                session::export_tagged_checked(&mix, &file, spec, &tags, check)?;
                check()?;
                let sidecar = lyrics.map(|l| crate::lyrics_edit::write_lrc(&folder.path().join("lyrics.lrc"), &name, &l));
                Report::Audio(report, sidecar)
            }
            Source::Midi(source, library) => {
                file.set_extension("mid");
                Report::Midi(source.write(&file, &library)?)
            }
        };
        check()?;
        Ok(Self { folder, file, report })
    }

    fn publish(mut self, to: &Path, previous: Option<&FileStamp>) -> Result<Report> {
        if let Err(e) = commit(self.file, to, previous) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(Error::Invalid(tr("目标文件已更改，请重新选择导出位置。").into()));
            }
            return Err(e.into());
        }
        if let Report::Audio(_, Some(result)) = &mut self.report {
            if result.is_ok() {
                // The user selected the audio file only. A matching LRC
                // can be an original lyric sheet, never auto-replace it.
                *result = commit(self.folder.path().join("lyrics.lrc"), &to.with_extension("lrc"), None);
            }
        }
        Ok(self.report)
    }
}

fn parent_of(path: &Path) -> PathBuf {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_owned()
}

// Startup self-checks explicitly wait for a file before reporting their
// result. They use the same staged writes as interactive export, including
// collision protection for the automatically named lyric sheet.
impl Song {
    pub fn export(&mut self, path: &Path, spec: ExportSpec, settings: &Settings) -> Result<(MixReport, Option<std::io::Result<()>>)> {
        let previous = stamp(path)?;
        let name = self.name().to_owned();
        let lyrics = self.dir.project.lyrics.clone();
        let (mix, report) = self.ensure_mix(settings)?;
        let source = Source::Audio(mix.clone(), spec, report.clone(), name, lyrics);
        let done = Staged::write(parent_of(path), source, &AtomicBool::new(false))?;
        match done.publish(path, previous.as_ref())? {
            Report::Audio(report, sidecar) => Ok((report, sidecar)),
            _ => Err(failed()),
        }
    }

    pub fn export_midi(&mut self, path: &Path, with_original: bool, library: &Path, settings: &Settings) -> Result<MidiExport> {
        if self.take.is_none() { return Err(Error::Invalid(tr("还没有演唱录音").into())); }
        let previous = stamp(path)?;
        self.ensure_notes(settings)?;
        let source = Source::Midi(Box::new(self.midi_source(with_original)?), library.to_owned());
        let done = Staged::write(parent_of(path), source, &AtomicBool::new(false))?;
        match done.publish(path, previous.as_ref())? {
            Report::Midi(report) => Ok(report),
            _ => Err(failed()),
        }
    }
}

impl ExportJob {
    pub(crate) fn new(song: &mut Song, settings: &Settings, path: PathBuf, output: Output) -> Result<Self> {
        let previous = stamp(&path)?;
        song.refresh(settings);
        Ok(Self {
            root: song.dir.root.clone(), path, output, previous, recipe: song.wanted.clone(),
            name: song.name().into(), lyrics: song.dir.project.lyrics.clone(),
            cancel: Arc::new(AtomicBool::new(false)), worker: None,
        })
    }

    fn current(&self, song: &Song, settings: &Settings) -> bool {
        if self.root != song.dir.root || self.name != song.name() || self.lyrics != song.dir.project.lyrics {
            return false;
        }
        let (Some(expected), Some(actual)) = (&self.recipe, &song.wanted) else { return false };
        match self.output {
            Output::Midi(with) => with == settings.midi_with_original && expected.same_tuning(actual),
            Output::Audio(_, _) => expected.same_song(actual),
        }
    }

    fn source(&self, song: &Song, library: &Path) -> Result<Option<Source>> {
        match self.output {
            Output::Audio(_, spec) if song.finished_current() => {
                let (mix, report) = song.mix.as_ref().ok_or_else(failed)?;
                Ok(Some(Source::Audio(mix.clone(), spec, report.clone(), self.name.clone(), self.lyrics.clone())))
            }
            Output::Midi(with) if song.tuned_recipe.as_ref().zip(self.recipe.as_ref()).is_some_and(|(a,b)| a.same_tuning(b)) => {
                Ok(Some(Source::Midi(Box::new(song.midi_source(with)?), library.to_owned())))
            }
            _ if song.building() => Ok(None),
            _ => Err(failed()),
        }
    }

    fn poll(&mut self, song: Option<&Song>, settings: &Settings, library: &Path) -> Result<Option<Report>> {
        if !song.is_some_and(|s| self.current(s, settings)) { self.cancel.store(true, Relaxed); }
        if let Some(worker) = &self.worker {
            if !worker.is_finished() { return Ok(None); }
            let staged = self.worker.take().unwrap().join().map_err(|_| failed())?;
            if self.cancel.load(Relaxed) { return Err(stopped()); }
            // Also catch a parameter currently being dragged, before the next refresh.
            if let Some(song) = song {
                if song.recipe(settings) != song.wanted {
                    self.cancel.store(true, Relaxed);
                    return Err(stopped());
                }
            }
            return staged?.publish(&self.path, self.previous.as_ref()).map(Some);
        }
        if self.cancel.load(Relaxed) { return Err(stopped()); }
        if let Some(source) = self.source(song.ok_or_else(failed)?, library)? {
            let parent = parent_of(&self.path);
            let stop = self.cancel.clone();
            self.worker = Some(std::thread::Builder::new().name("export".into()).spawn(move || {
                Staged::write(parent, source, &stop)
            })?);
        }
        Ok(None)
    }

    fn progress(&self, ctx: &egui::Context) {
        let stopping = self.cancel.load(Relaxed);
        let status = if stopping { tr("正在停止…").to_owned() }
            else if self.worker.is_some() { tf!("正在写入文件 · {done} / {total}", done = 1, total = 1) }
            else { tr("正在生成成品…").to_owned() };
        egui::Area::new(egui::Id::new("finish-export"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0., -18.])
            .order(egui::Order::Foreground).show(ctx, |ui| {
                egui::Frame::new().fill(egui::Color32::from_rgb(24, 40, 77))
                    .inner_margin(egui::Margin::symmetric(16, 9)).corner_radius(18.).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(egui::RichText::new(status).font(theme::sans(14.)).color(theme::TEXT));
                            ui.add_space(6.);
                            let w = widgets::pill_width(ui.painter(), tr("取消"), false, 30.);
                            let (area, _) = ui.allocate_exact_size(egui::vec2(w, 30.), egui::Sense::hover());
                            if widgets::pill(ui, "stop-export", area.left_center(), 30., None, tr("取消"),
                                widgets::Pill::Frost, !stopping).0.clicked() {
                                self.cancel.store(true, Relaxed);
                            }
                        });
                    });
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        // Only a confirmed app exit can drop a running task. A codec call
        // may need to finish before its private files can be removed.
        self.cancel.store(true, Relaxed);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

impl App {
    pub(crate) fn poll_export(&mut self, ctx: &egui::Context) {
        let Some(mut job) = self.export_job.take() else { return };
        job.progress(ctx);
        match job.poll(self.song.as_ref(), &self.settings, &self.env.library) {
            Ok(None) => self.export_job = Some(job),
            Err(_) if job.cancel.load(Relaxed) => {
                if self.message.is_none() { self.info(tr("已停止，没有留下文件。")); }
            }
            Err(e) => self.error(match job.output {
                Output::Audio(_, _) => tf!("导出失败：{e}", e = e),
                Output::Midi(_) => tf!("MIDI 导出失败：{e}", e = e),
            }),
            Ok(Some(Report::Midi(done))) => {
                let mut text = tf!("MIDI 已导出到 {file}：{n} 个音。", file = job.path.display(), n = done.notes);
                if done.lyric_lines > 0 {
                    text = format!("{text}{}{}", lang::sentence_gap(), tf!("{n} 句歌词写在每句开头。", n = done.lyric_lines));
                }
                self.info(text);
            }
            Ok(Some(Report::Audio(report, lrc))) => {
                let Output::Audio(label, _) = job.output else { return };
                self.add_work(job.path.clone(), label, report.duration_secs);
                let l = report.loudness;
                let file = job.path.display();
                let loudness = l.lufs_after.map_or("—".into(), |v| format!("{v:.1}"));
                let peak = l.true_peak_after_dbtp.map_or("—".into(), |v| format!("{v:.1}"));
                let target = self.settings.studio.target_lufs;
                let mut text = if l.limited_by_peak {
                    tf!("已导出到 {file}。响度 {loudness} LUFS，真峰值 {peak} dBTP（为避免削波，响度低于目标 {target} LUFS）。", file = file, loudness = loudness, peak = peak, target = format!("{target:.0}"))
                } else {
                    tf!("已导出到 {file}。响度 {loudness} LUFS，真峰值 {peak} dBTP。", file = file, loudness = loudness, peak = peak)
                };
                text = format!("{text}{}{}", lang::sentence_gap(), tr("已收进曲库的「作品」，可以直接在那里播放。"));
                match lrc {
                    Some(Ok(())) => text = format!("{text}{}{}", lang::sentence_gap(), tr("歌词另存成了同名的 .lrc 文件，支持外挂歌词的播放器会一起显示。")),
                    Some(Err(e)) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        text = format!("{text}{}{}", lang::sentence_gap(), tr("同名 LRC 文件已存在，原文件已保留。"));
                    }
                    Some(Err(e)) => text = format!("{text}{}{}", lang::sentence_gap(), tf!("歌词文件没有写成功：{e}", e = e)),
                    None => {}
                }
                self.info(text);
                self.settings.save(&self.env.library);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, time::{Duration, Instant}};

    // The practice fixture supplies a silent deck, a real tracked take and
    // timed lyrics. It has no backing file, so install a measured test mix.
    fn ready(root: &Path) -> (Song, Settings) {
        let (mut song, mut settings) = super::super::practice::tests::song_with_a_take(root);
        if let Some(rx) = song.build.take() { for _ in rx {} }
        settings.use_tune_preset("off");
        song.wanted = song.recipe(&settings);
        song.made = song.wanted.clone();
        song.tuned_recipe = song.wanted.clone();
        song.sung_notes = session::take_notes(&song.dir, song.take.as_ref().unwrap()).unwrap();
        let mut mix = AudioBuffer {
            sample_rate: 44100, channels: 2,
            samples: (0..44100).flat_map(|i| [0.12 * (i as f32 * 0.06).sin(); 2]).collect(),
        };
        let report = MixReport {
            vocal_peaks: None, backing_peaks: None, vocal_gain_db: 0., duration_secs: 1.,
            loudness: ams_render::master(&mut mix, -14., -1., true).unwrap(),
        };
        song.audition.basis = Some(Arc::new(super::super::quick::Basis {
            recipe: song.made.clone().unwrap(),
            tuned: None,
            notes: song.sung_notes.clone(),
            input_gain_db: 0.0,
            vocal_gain_db: 0.0,
            master_db: report.loudness.gain_db, limited_db: 0.0,
        }));
        song.mix = Some((Arc::new(mix), report));
        (song, settings)
    }

    fn wait(mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn new_file_arriving_before_publish_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("queued.wav");
        let target = tmp.path().join("song.wav");
        let initial = stamp(&target).unwrap();
        fs::write(&target, b"saved externally").unwrap();
        fs::write(&file, b"our export").unwrap();
        let err = commit(file, &target, initial.as_ref()).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(target).unwrap(), b"saved externally");
    }

    #[test]
    fn cancelled_preview_stays_stopped_and_retry_uses_the_new_seek() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut song, settings) = ready(tmp.path());
        song.start_preview(&settings).unwrap();
        assert!(song.preview_pending());
        song.stop_preview();
        song.poll_build().unwrap();
        assert!(song.preview.is_none() && !song.preview_pending());
        song.start_preview_at(&settings, 0.37).unwrap();
        wait(|| { song.poll_build().unwrap(); song.preview.is_some() });
        let preview = song.preview.as_ref().unwrap();
        assert_eq!(preview.sample_rate(), song.deck.sample_rate());
        assert!(preview.position_secs() >= 0.36 && preview.is_playing());
        song.stop_preview();
    }

    #[test]
    fn export_cancellation_song_change_and_late_parameter_edit_keep_existing_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (mut song, mut settings) = ready(root);
        settings.midi_with_original = false;
        let path = root.join("recording.wav");
        let lrc = path.with_extension("lrc");
        fs::write(&path, "original audio").unwrap();
        fs::write(&lrc, "original lyrics").unwrap();
        let (_, label, spec) = crate::app::FORMATS.iter().find(|f| f.0 == "wav192").copied().unwrap();
        for change in 0..5 {
            let mut job = ExportJob::new(&mut song, &settings, path.clone(), Output::Audio(label, spec)).unwrap();
            assert!(job.poll(Some(&song), &settings, root).unwrap().is_none());
            assert!(job.worker.is_some());
            wait(|| job.worker.as_ref().unwrap().is_finished());
            assert_eq!(fs::read(&path).unwrap(), b"original audio");
            assert_eq!(fs::read(&lrc).unwrap(), b"original lyrics");
            let mut edits = settings.clone();
            if change == 0 { job.cancel.store(true, Relaxed); }
            if change == 1 { edits.vocal_trim_db += 1.; }
            if change == 3 { fs::write(&path, "another recording saved during export").unwrap(); }
            let result = job.poll((change != 2).then_some(&song), &edits, root);
            if change == 3 {
                assert!(result.is_err());
                assert_eq!(fs::read(&path).unwrap(), b"another recording saved during export");
                assert_eq!(fs::read(&lrc).unwrap(), b"original lyrics");
                fs::write(&path, "original audio").unwrap();
            } else if change == 4 {
                assert!(matches!(result.unwrap(), Some(Report::Audio(_, Some(Err(e)))) if e.kind() == std::io::ErrorKind::AlreadyExists));
                assert!(fs::read(&path).unwrap().starts_with(b"RIFF"));
                assert_eq!(fs::read(&lrc).unwrap(), b"original lyrics");
            } else {
                assert!(result.is_err() && job.cancel.load(Relaxed));
                assert_eq!(fs::read(&path).unwrap(), b"original audio");
                assert_eq!(fs::read(&lrc).unwrap(), b"original lyrics");
            }
            assert!(!fs::read_dir(root).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with(".sonatina-export-")));
        }
        // The launch/self-check export also cannot replace a sidecar.
        let (_, sidecar) = song.export(&path, spec, &settings).unwrap();
        assert_eq!(sidecar.unwrap().unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&lrc).unwrap(), b"original lyrics");
        let other = root.join("new.wav");
        let mut job = ExportJob::new(&mut song, &settings, other.clone(), Output::Audio(label, spec)).unwrap();
        assert!(job.poll(Some(&song), &settings, root).unwrap().is_none());
        wait(|| job.worker.as_ref().unwrap().is_finished());
        assert!(matches!(job.poll(Some(&song), &settings, root).unwrap(), Some(Report::Audio(_, Some(Ok(()))))));
        assert!(fs::read_to_string(other.with_extension("lrc")).unwrap().contains("[ti:practice]"));
        let midi = root.join("notes.mid");
        let mut job = ExportJob::new(&mut song, &settings, midi.clone(), Output::Midi(settings.midi_with_original)).unwrap();
        assert!(job.poll(Some(&song), &settings, root).unwrap().is_none());
        wait(|| job.worker.as_ref().unwrap().is_finished());
        assert!(matches!(job.poll(Some(&song), &settings, root).unwrap(), Some(Report::Midi(_))));
        assert!(fs::read(&midi).unwrap().starts_with(b"MThd"));
    }
}
