//! Song-writing tools for versions, retakes and the writing
//! helpers.
//!
//! - **Versions** (多版本): one request written two to four times, one
//!   after another with different seeds, the worker staying loaded between
//!   them. Each version is a draft as soon as it is done; marked ones are
//!   kept and the rest of the batch can go in one step.
//! - **Retake from a point** (从这里重写): the audio before a point picked
//!   on the song's waveform is kept and the rest is written again with a
//!   new seed (the worker's `retake`,. The plan, the
//!   lyrics and the length are the song's own: Flash keeps them in the
//!   prefix the kept music was written under, so they cannot change, and a
//!   song cannot be made longer. The new take is compared with the original
//!   at the same position (A/B on one deck, sample-aligned) and kept or
//!   discarded.
//! - **Helpers**: section tags put into the lyrics at the cursor, and style
//!   chips that write words (or "not" words) into the description, which
//!   stays the text the model gets and the user can edit.

use super::*;
use crate::lang::tk;
use crate::works::Player;
use ams_dsp::{to_stereo, StreamResampler};
use ams_engine::{Deck, DeckTrack};
use std::sync::{mpsc, Arc};

/// Section tags, as the model reads them, and the name shown on the chip.
pub(super) const TAGS: [(&str, &str); 7] =
    [("intro", tk("前奏")), ("verse", tk("主歌")), ("pre-chorus", tk("导歌")), ("chorus", tk("副歌")), ("bridge", tk("桥段")), ("interlude", tk("间奏")), ("outro", tk("尾奏"))];

/// Style chips by kind. Each chip's word (in the interface language) goes
/// into the description; a second click turns it into its "not" form.
pub(super) const STYLES: [(&str, &[&str]); 5] = [
    (tk("风格"), &[tk("流行"), tk("摇滚"), tk("民谣"), tk("电子"), tk("嘻哈"), tk("R&B"), tk("爵士"), tk("古典"), tk("国风"), tk("乡村"), tk("放克"), tk("Lo-fi")]),
    (tk("情绪"), &[tk("欢快"), tk("温暖"), tk("忧伤"), tk("激昂"), tk("平静"), tk("梦幻"), tk("浪漫"), tk("紧张")]),
    (tk("乐器"), &[tk("钢琴"), tk("木吉他"), tk("电吉他"), tk("弦乐"), tk("合成器"), tk("鼓"), tk("贝斯"), tk("萨克斯"), tk("古筝"), tk("铜管")]),
    (tk("演唱"), &[tk("女声"), tk("男声"), tk("童声"), tk("合唱"), tk("说唱"), tk("和声")]),
    (tk("速度感"), &[tk("慢板"), tk("中速"), tk("快板"), tk("律动感强"), tk("舒缓")]),
];

/// How many versions one request can be written in.
pub(super) const MOST_VERSIONS: u32 = 4;
/// Songs shorter than this cannot be retaken (a point at least a second
/// from either end), and the point snaps to this step (two frames).
const RETAKE_EDGE: f64 = 1.0;
const RETAKE_STEP: f64 = 0.08;
/// The comparison starts this long before the point.
pub(super) const COMPARE_LEAD: f64 = 4.0;
/// Columns of the picker's waveform.
const PEAK_BINS: usize = 400;

/// A style chip's place in the description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Off,
    On,
    Not,
}

/// The parts of a description: the byte ranges between separators.
fn parts(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in text.char_indices().chain([(text.len(), ',')]) {
        if matches!(c, ',' | '，' | '、' | ';' | '；' | '\n') {
            let piece = &text[start..i];
            let lead = piece.len() - piece.trim_start().len();
            let (a, b) = (start + lead, start + lead + piece.trim().len());
            if a < b {
                out.push((a, b));
            }
            start = i + c.len_utf8();
        }
    }
    out
}

fn find_part(text: &str, words: &str) -> Option<(usize, usize)> {
    parts(text).into_iter().find(|&(a, b)| text[a..b].to_lowercase() == words.to_lowercase())
}

/// The separator a description uses: Chinese and Japanese ones for text
/// in those scripts, a comma and a space otherwise.
fn separator(text: &str) -> &'static str {
    if text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30ff}')) {
        "、"
    } else if text.chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}')) {
        "，"
    } else {
        ", "
    }
}

/// `word` as a label: some of the words also stand on other keys, with a
/// capital, and one row should look like one. The description gets them as
/// they are.
fn capital(word: &str) -> String {
    let mut rest = word.chars();
    rest.next().map_or_else(String::new, |first| first.to_uppercase().chain(rest).collect())
}

#[test]
fn a_label_begins_with_a_capital() {
    assert_eq!(["folk", "électronique", "R&B", "国风", "팝", ""].map(capital), ["Folk", "Électronique", "R&B", "国风", "팝", ""]);
}

/// Where `word` stands in the description (its "not" form is `not`).
pub(super) fn mark_of(caption: &str, word: &str, not: &str) -> Mark {
    if find_part(caption, not).is_some() {
        Mark::Not
    } else if find_part(caption, word).is_some() {
        Mark::On
    } else {
        Mark::Off
    }
}

/// The description after a click on a chip: an absent word is added at
/// the end, a present one becomes its "not" form, and that is taken out.
/// The rest of the text stays as the user wrote it.
pub(super) fn toggle_style(caption: &str, word: &str, not: &str) -> String {
    match mark_of(caption, word, not) {
        Mark::Off => {
            let body = caption.trim_end();
            if body.is_empty() {
                word.to_string()
            } else if body.ends_with([',', '，', '、', ';', '；']) {
                format!("{body}{}{word}", if body.ends_with(',') || body.ends_with(';') { " " } else { "" })
            } else {
                format!("{body}{}{word}", separator(&format!("{body}{word}")))
            }
        }
        Mark::On => {
            let (a, b) = find_part(caption, word).unwrap_or((0, 0));
            format!("{}{not}{}", &caption[..a], &caption[b..])
        }
        Mark::Not => {
            let (a, b) = find_part(caption, not).unwrap_or((0, 0));
            // The part and the separator before it (or after it, first).
            let before = caption[..a].trim_end();
            let (cut_from, cut_to) = if let Some(sep) = before.chars().last().filter(|c| matches!(c, ',' | '，' | '、' | ';' | '；' | '\n')) {
                (before.len() - sep.len_utf8(), b)
            } else {
                let after = &caption[b..];
                let skip = after.find(|c: char| !matches!(c, ',' | '，' | '、' | ';' | '；' | ' ')).unwrap_or(after.len());
                (a, b + skip)
            };
            format!("{}{}", &caption[..cut_from], &caption[cut_to..]).trim().to_string()
        }
    }
}

/// Put `[tag]` on a line of its own at `cursor` (a character index; none:
/// the end), after a blank line when a section comes before it. Returns
/// the text and where the cursor goes: the start of the section's first
/// line.
pub(super) fn insert_tag(text: &str, cursor: Option<usize>, tag: &str) -> (String, usize) {
    let chars = text.chars().count();
    let at = cursor.unwrap_or(chars).min(chars);
    let split = text.char_indices().nth(at).map_or(text.len(), |(i, _)| i);
    let (before, after) = text.split_at(split);
    let lead = if before.is_empty() || before.ends_with("\n\n") {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let tail = if after.starts_with('\n') { "" } else { "\n" };
    let insert = format!("{lead}[{tag}]{tail}");
    let cursor = at + insert.chars().count() + if tail.is_empty() { 1 } else { 0 };
    (format!("{before}{insert}{after}"), cursor)
}

/// The point a retake of a song of `secs` starts at for a wish of `at`:
/// on the 80 ms grid the model cuts on, a second or more from either end.
/// None when the song is too short to retake.
pub(super) fn retake_point(at: f64, secs: f64) -> Option<f64> {
    if !(secs >= 2.0 * RETAKE_EDGE + RETAKE_STEP) || !at.is_finite() {
        return None;
    }
    let steps = (at.clamp(RETAKE_EDGE, secs - RETAKE_EDGE) / RETAKE_STEP + 1e-9).floor().max((RETAKE_EDGE / RETAKE_STEP - 1e-9).ceil());
    Some((steps * RETAKE_STEP * 100.0).round() / 100.0)
}

/// The loudest sample of each of `bins` equal stretches of interleaved
/// audio, all channels together (a waveform to draw).
pub(super) fn peaks(samples: &[f32], channels: usize, bins: usize) -> Vec<f32> {
    let channels = channels.max(1);
    let frames = samples.len() / channels;
    if frames == 0 || bins == 0 {
        return Vec::new();
    }
    (0..bins)
        .map(|b| {
            let (from, to) = (b * frames / bins, ((b + 1) * frames / bins).max(b * frames / bins + 1).min(frames));
            samples[from * channels..to * channels].iter().fold(0.0f32, |m, v| if v.is_finite() { m.max(v.abs()) } else { m })
        })
        .collect()
}

/// A time with tenths of a second, for the retake point.
pub(super) fn fine_clock(secs: f64) -> String {
    let tenths = (secs.max(0.0) * 10.0).floor() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// Variations in the making: the request, and which version is next.
pub(super) struct Batch {
    pub id: String,
    pub request: SongRequest,
    pub total: u32,
    /// The version to write next (1-based).
    pub next: u32,
}

/// Where a draft came from, when it is one of several versions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Version {
    pub batch: String,
    pub number: u32,
    pub of: u32,
}

/// A draft that is a retake of another.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetakeOf {
    /// The song's file name in the drafts folder.
    pub of: String,
    /// Seconds: what comes before is the song's, the rest is new.
    pub at: f64,
    /// The user chose to keep it after comparing.
    pub kept: bool,
}

/// The song a retake is written from.
#[derive(Clone)]
pub(super) struct RetakeFrom {
    pub from: PathBuf,
    pub at: f64,
}

/// A point being picked on a draft's waveform.
pub(super) struct Pick {
    pub path: PathBuf,
    pub secs: f64,
    pub at: f64,
    pub peaks: Option<Vec<f32>>,
    loading: Option<mpsc::Receiver<std::result::Result<Vec<f32>, String>>>,
}

impl Pick {
    /// Read the song's waveform off the window's thread.
    pub fn open(path: &Path, secs: f64, at: f64) -> Pick {
        let (tx, rx) = mpsc::channel();
        let file = path.to_path_buf();
        std::thread::spawn(move || {
            let read = ams_media::decode_all(&file).map(|a| peaks(&a.samples, a.channels, PEAK_BINS)).map_err(|e| e.to_string());
            let _ = tx.send(read);
        });
        Pick { path: path.to_path_buf(), secs, at, peaks: None, loading: Some(rx) }
    }

    /// For self-check screens: a waveform made up in place.
    pub fn staged(path: &Path, secs: f64, at: f64) -> Pick {
        let peaks = (0..PEAK_BINS).map(|i| 0.25 + 0.55 * ((i as f32 * 0.21).sin() * 0.5 + 0.5) * (i as f32 / PEAK_BINS as f32 * 3.0).min(1.0)).collect();
        Pick { path: path.to_path_buf(), secs, at, peaks: Some(peaks), loading: None }
    }

    /// Take the waveform in when it is read. An error is returned once.
    pub fn poll(&mut self) -> Option<String> {
        let rx = self.loading.as_ref()?;
        match rx.try_recv() {
            Ok(Ok(peaks)) => {
                self.peaks = Some(peaks);
                self.loading = None;
                None
            }
            Ok(Err(e)) => {
                self.loading = None;
                Some(e)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.loading = None;
                Some("the waveform could not be read".into())
            }
        }
    }
}

/// Every file of a draft: the song, its record, its score and its take.
pub(super) fn remove_draft_files(path: &Path) {
    for file in [path.to_path_buf(), path.with_extension("json"), path.with_extension("abc"), compose::take_file(path)] {
        let _ = std::fs::remove_file(file);
    }
}

/// A song as stereo at the output's rate, for the deck.
pub(super) fn stereo_at(path: &Path, rate: u32) -> ams_core::Result<Vec<f32>> {
    let audio = ams_media::decode_all(path)?;
    let mut stereo = Vec::with_capacity(audio.frames() * 2);
    to_stereo(&audio.samples, audio.channels, &mut stereo);
    if audio.sample_rate != rate {
        let mut resampler = StreamResampler::new(audio.sample_rate, rate, 2)?;
        let mut out = Vec::new();
        resampler.push(&stereo, &mut out)?;
        resampler.finish(&mut out)?;
        stereo = out;
    }
    Ok(stereo)
}

/// A retake and its original on one deck (track 0 the take, track 1 the
/// original), one heard at a time: switching is instant and keeps the
/// position, as an A/B switch on a desk does.
fn compare_player(take: &Path, original: &Path, hear_original: bool) -> ams_core::Result<Player> {
    let (rate, _) = Deck::output_format()?;
    let tracks = vec![
        DeckTrack { name: "take".into(), samples: Arc::new(stereo_at(take, rate)?), gain: if hear_original { 0.0 } else { 1.0 } },
        DeckTrack { name: "original".into(), samples: Arc::new(stereo_at(original, rate)?), gain: if hear_original { 1.0 } else { 0.0 } },
    ];
    let deck = Deck::open(tracks, rate)?;
    Ok(Player { path: take.to_path_buf(), deck })
}

impl Writer {
    /// Start the song asked for on the page: one, or the first of several
    /// versions.
    pub(crate) fn generate(&mut self, library: &Path, ctx: &egui::Context) -> Result<(), String> {
        if !self.ai_words && self.missing_words() {
            return Err(tr("请填写歌词或开启 AI 作词。").into());
        }
        let request = self.request();
        self.pick = None;
        self.batch = None;
        self.next_due = false;
        let versions = if self.preserve_lead { 1 } else { self.versions.clamp(1, MOST_VERSIONS) };
        if versions > 1 {
            let id = format!("{}-{}", works::today_text(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis()));
            self.batch = Some(Batch { id, request: request.clone(), total: versions, next: 1 });
            return self.next_version(library, ctx);
        }
        self.begin_song(library, ctx, request, None)
    }

    /// Write the next version of the batch. A fixed seed counts up from
    /// version to version; otherwise each takes a random one.
    pub(crate) fn next_version(&mut self, library: &Path, ctx: &egui::Context) -> Result<(), String> {
        self.next_due = false;
        let Some(batch) = self.batch.as_mut() else { return Ok(()) };
        if batch.next > batch.total {
            self.batch = None;
            return Ok(());
        }
        let number = batch.next;
        batch.next += 1;
        let request = SongRequest { seed: batch.request.seed.map(|s| s.wrapping_add(i64::from(number - 1))), ..batch.request.clone() };
        let version = Version { batch: batch.id.clone(), number, of: batch.total };
        let started = self.begin_song(library, ctx, request, None);
        match (&started, self.running.as_mut()) {
            (Ok(()), Some(running)) => running.version = Some(version),
            _ => self.batch = None,
        }
        started
    }

    /// The versions not yet written are dropped (a stop, a failure).
    pub(super) fn drop_batch(&mut self) {
        self.batch = None;
        self.next_due = false;
    }

    /// Write the draft at `index` again from `at` seconds on, with a new seed.
    pub(crate) fn retake(&mut self, library: &Path, ctx: &egui::Context, index: usize, at: f64) -> Result<(), String> {
        let Some(draft) = self.drafts.get(index).cloned() else { return Ok(()) };
        let Some(at) = retake_point(at, draft.secs) else { return Err(tr("这首歌太短，不能从中间重写。").to_string()) };
        if !compose::take_file(&draft.path).is_file() {
            return Err(tr("这首歌是早先的版本写的，不能从中间重写。").to_string());
        }
        self.pick = None;
        self.drop_batch();
        let request = SongRequest { seed: None, stream: true, keep: true, precision: None, ..draft.request.clone() };
        self.begin_song(library, ctx, request, Some(RetakeFrom { from: draft.path.clone(), at }))?;
        if let Some(running) = self.running.as_mut() {
            running.title = draft.title.clone();
        }
        Ok(())
    }

    /// Whether the draft at `index` can be retaken now, and if not, why.
    pub(super) fn retake_refusal(&self, draft: &Draft) -> Option<&'static str> {
        if retake_point(draft.secs / 2.0, draft.secs).is_none() {
            Some(tr("这首歌太短，不能从中间重写。"))
        } else if !self.staged && !compose::take_file(&draft.path).is_file() {
            Some(tr("这首歌是早先的版本写的，不能从中间重写。"))
        } else {
            None
        }
    }

    /// Why no retake can be started now, if none can (the description on
    /// the page does not matter: the song has its own).
    pub(super) fn blocked_for_retake(&self) -> Option<String> {
        if !self.setup.can_compute() || self.known.as_ref().map_or(false, |info| !can_write(info)) {
            return Some(no_gpu_text(self.known.as_ref()));
        }
        if !self.setup.ready() {
            return Some(tr("缺少运行环境或模型，还不能写歌。").to_string());
        }
        if let Engine::Broken(_) = &self.engine {
            return Some(tr("作曲运行环境有问题，见上方说明。").to_string());
        }
        None
    }

    /// Mark a draft to keep, or not, and remember it with the draft.
    pub(super) fn set_keep(&mut self, index: usize, keep: bool) {
        let Some(draft) = self.drafts.get_mut(index) else { return };
        draft.keep = keep;
        let draft = draft.clone();
        self.save_record(&draft);
    }

    /// Write a draft's record again (after a mark or a decision).
    pub(super) fn save_record(&mut self, draft: &Draft) {
        if self.staged {
            return;
        }
        match serde_json::to_vec_pretty(draft) {
            Ok(json) => {
                if let Err(e) = ams_core::integrity::write_whole(&draft.path.with_extension("json"), &json) {
                    self.said.push((true, tf!("作曲失败：{e}", e = e)));
                }
            }
            Err(e) => self.said.push((true, tf!("作曲失败：{e}", e = e))),
        }
    }

    /// The drafts of a batch that are not marked to keep.
    pub(super) fn unmarked(&self, batch: &str) -> Vec<PathBuf> {
        self.drafts.iter().filter(|d| d.version.as_ref().map_or(false, |v| v.batch == batch) && !d.keep).map(|d| d.path.clone()).collect()
    }

    /// The batch being written, if `batch` is it.
    pub(super) fn writing_batch(&self, batch: &str) -> bool {
        self.batch.as_ref().map_or(false, |b| b.id == batch) || self.running.as_ref().and_then(|r| r.version.as_ref()).map_or(false, |v| v.batch == batch)
    }
}

/// What the stage-5 parts of the page asked for; carried out after drawing.
pub(super) enum Asked {
    Keep(usize, bool),
    AskPrune(String),
    CancelPrune,
    Prune(String),
    Pick(usize),
    PickAt(f64),
    Audition(PathBuf, f64),
    Retake(usize, f64),
    ClosePick,
    Compare(usize, bool),
    KeepTake(usize),
    DiscardTake(usize),
}

impl App {
    /// Carry out what was asked.
    pub(super) fn takes_asked(&mut self, ctx: &egui::Context, asked: Asked) {
        match asked {
            Asked::Keep(index, keep) => self.writer.set_keep(index, keep),
            Asked::AskPrune(batch) => self.writer.confirm_prune = Some(batch),
            Asked::CancelPrune => self.writer.confirm_prune = None,
            Asked::Prune(batch) => {
                for path in self.writer.unmarked(&batch) {
                    self.forget_draft(&path);
                    remove_draft_files(&path);
                }
                self.writer.confirm_prune = None;
            }
            Asked::Pick(index) => {
                let Some(draft) = self.writer.drafts.get(index) else { return };
                // From where it is playing, or the middle.
                let now = self.player.as_ref().filter(|p| p.path == draft.path).map(|p| p.deck.position_secs()).filter(|t| *t > 0.0);
                let at = retake_point(now.unwrap_or(draft.secs / 2.0), draft.secs).unwrap_or(0.0);
                self.writer.pick = Some(Pick::open(&draft.path, draft.secs, at));
            }
            Asked::PickAt(at) => {
                if let Some(pick) = self.writer.pick.as_mut() {
                    pick.at = retake_point(at, pick.secs).unwrap_or(pick.at);
                }
            }
            Asked::Audition(path, from) => {
                if self.player.as_ref().map_or(true, |p| p.path != path) {
                    self.toggle_work(&path);
                }
                if let Some(player) = &self.player {
                    player.deck.seek(from.max(0.0));
                    player.deck.play();
                }
            }
            Asked::Retake(index, at) => {
                if !self.writer.terms_accepted() {
                    self.writer.pending_retake = Some((index, at));
                    self.ask = Some(Ask::FlashTerms);
                    return;
                }
                if let Err(e) = self.writer.retake(&self.env.library, ctx, index, at) {
                    self.error(e);
                }
            }
            Asked::ClosePick => self.writer.pick = None,
            Asked::Compare(index, original) => {
                let Some(draft) = self.writer.drafts.get(index).cloned() else { return };
                let Some(of) = draft.retake.as_ref() else { return };
                let source = draft.path.with_file_name(&of.of);
                self.writer.hear_original = original;
                if let Some(player) = self.player.as_ref().filter(|p| p.path == draft.path && self.writer.comparing.as_ref() == Some(&draft.path)) {
                    player.deck.set_gain(0, if original { 0.0 } else { 1.0 });
                    player.deck.set_gain(1, if original { 1.0 } else { 0.0 });
                    player.deck.play();
                    return;
                }
                self.writer.pause_listening();
                self.player = None;
                if let Some(song) = self.song.as_mut() {
                    if !song.is_recording() {
                        song.deck.pause();
                    }
                    song.stop_preview();
                }
                match compare_player(&draft.path, &source, original) {
                    Ok(player) => {
                        player.deck.seek((of.at - COMPARE_LEAD).max(0.0));
                        player.deck.play();
                        self.player = Some(player);
                        self.writer.comparing = Some(draft.path.clone());
                    }
                    Err(e) => self.error(tf!("无法播放这个文件：{e}", e = e)),
                }
            }
            Asked::KeepTake(index) => {
                if let Some(draft) = self.writer.drafts.get_mut(index) {
                    if let Some(of) = draft.retake.as_mut() {
                        of.kept = true;
                    }
                    let draft = draft.clone();
                    self.writer.save_record(&draft);
                }
            }
            Asked::DiscardTake(index) => {
                let Some(path) = self.writer.drafts.get(index).map(|d| d.path.clone()) else { return };
                self.forget_draft(&path);
                remove_draft_files(&path);
                self.info(tr("已放弃重写的版本，原版不变。"));
            }
        }
    }

    /// Take a draft off the page (its files are dealt with by the caller):
    /// stop it where it plays.
    pub(super) fn forget_draft(&mut self, path: &Path) {
        if self.player.as_ref().map_or(false, |p| p.path == path) {
            self.player = None;
        }
        if self.writer.listen.as_ref().map_or(false, |l| l.path == path) {
            self.writer.listen = None;
        }
        if self.writer.pick.as_ref().map_or(false, |p| p.path == path) {
            self.writer.pick = None;
        }
        self.writer.drafts.retain(|d| d.path != path);
    }

    /// The style chips under the description: a row of kinds, then the
    /// chips of the kind shown. Clicking a chip writes its word into the
    /// description, again its "not" form, a third time takes it out.
    pub(super) fn style_helper(&mut self, ui: &mut Ui, width: f32, editable: bool) {
        let painter = ui.painter().clone();
        const HEIGHT: f32 = 26.0;
        const GAP: f32 = 6.0;
        let kinds: Vec<&str> = STYLES.iter().map(|(kind, _)| tr(kind)).collect();
        let (row, _) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
        let mut x = row.left();
        for (i, kind) in kinds.iter().enumerate() {
            let on = self.writer.style_tab == i;
            let font = if on { theme::bold(12.5) } else { theme::sans(12.5) };
            let w = widgets::text_width(&painter, kind, font.clone());
            let rect = Rect::from_min_size(pos2(x - 4.0, row.top()), vec2(w + 8.0, row.height()));
            let response = widgets::click(ui, rect, ("write-style-kind", i), true);
            let colour = if on || response.hovered() { TEXT } else { DIM };
            painter.text(pos2(x, row.center().y), Align2::LEFT_CENTER, *kind, font, colour);
            if on {
                painter.line_segment([pos2(x, row.bottom() - 3.0), pos2(x + w, row.bottom() - 3.0)], Stroke::new(1.5_f32, ICE));
            }
            if response.clicked() {
                self.writer.style_tab = i;
            }
            x += w + 18.0;
        }
        ui.add_space(4.0);
        let words = STYLES[self.writer.style_tab.min(STYLES.len() - 1)].1;
        let labels: Vec<(&str, String, Mark)> = words
            .iter()
            .map(|w| {
                let word = tr(w);
                let not = tf!("不要{x}", x = word);
                let mark = mark_of(&self.writer.caption, word, &not);
                (word, not, mark)
            })
            .collect();
        // Lay the chips out in rows.
        let mut places = Vec::new();
        let (mut cx, mut cy) = (0.0_f32, 0.0_f32);
        for (word, not, mark) in &labels {
            let w = widgets::pill_width(&painter, &capital(if *mark == Mark::Not { not } else { word }), false, HEIGHT);
            if cx > 0.0 && cx + w > width {
                cx = 0.0;
                cy += HEIGHT + GAP;
            }
            places.push((cx, cy));
            cx += w + GAP;
        }
        let (area, _) = ui.allocate_exact_size(vec2(width, cy + HEIGHT), Sense::hover());
        let tip = tr("点击一次加入描述，再次点击改为「不要」，第三次点击移除。");
        for (i, ((word, not, mark), (px, py))) in labels.iter().zip(places).enumerate() {
            let (shown, style): (&str, _) = match mark {
                Mark::Off => (word, Pill::Frost),
                Mark::On => (word, Pill::On),
                Mark::Not => (not.as_str(), Pill::Peach),
            };
            let (response, _) = widgets::pill(ui, ("write-style", self.writer.style_tab, i), pos2(area.left() + px, area.top() + py + HEIGHT / 2.0), HEIGHT, None, &capital(shown), style, editable);
            if response.on_hover_text(tip).clicked() && editable {
                self.writer.caption = toggle_style(&self.writer.caption, word, not);
            }
        }
    }

    /// Section tags under the lyrics: one click puts the tag at the cursor.
    pub(super) fn tag_row(&mut self, ui: &mut Ui, width: f32, editable: bool) {
        const HEIGHT: f32 = 26.0;
        const GAP: f32 = 6.0;
        let painter = ui.painter().clone();
        let label = tr("插入段落");
        let label_w = widgets::text_width(&painter, label, theme::sans(12.5)) + 10.0;
        let names: Vec<&str> = TAGS.iter().map(|(_, name)| tr(name)).collect();
        let mut places = Vec::new();
        let (mut cx, mut cy) = (label_w, 0.0_f32);
        for name in &names {
            let w = widgets::pill_width(&painter, name, false, HEIGHT);
            if cx > label_w && cx + w > width {
                cx = label_w;
                cy += HEIGHT + GAP;
            }
            places.push((cx, cy));
            cx += w + GAP;
        }
        let (area, _) = ui.allocate_exact_size(vec2(width, cy + HEIGHT), Sense::hover());
        painter.text(pos2(area.left(), area.top() + HEIGHT / 2.0), Align2::LEFT_CENTER, label, theme::sans(12.5), DIM);
        let id = lyrics_id();
        for (i, ((tag, _), (px, py))) in TAGS.iter().zip(places).enumerate() {
            let (response, _) = widgets::pill(ui, ("write-tag", i), pos2(area.left() + px, area.top() + py + HEIGHT / 2.0), HEIGHT, None, names[i], Pill::Ghost, editable);
            if response.on_hover_text(tf!("在光标处插入 [{tag}]", tag = tag)).clicked() && editable {
                let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                let cursor = state.cursor.char_range().map(|r| r.primary.index);
                let (text, at) = insert_tag(&self.writer.lyrics, cursor, tag);
                self.writer.lyrics = text;
                state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(at))));
                egui::TextEdit::store_state(ui.ctx(), id, state);
                ui.ctx().memory_mut(|m| m.request_focus(id));
            }
        }
    }

    /// How many versions to write: 1 to 4.
    pub(super) fn versions_row(&mut self, ui: &mut Ui, width: f32, editable: bool) {
        let painter = ui.painter().clone();
        let (row, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
        let label = tr("版本");
        let label_w = widgets::text_width(&painter, label, theme::sans(13.5));
        painter.text(pos2(row.left(), row.center().y), Align2::LEFT_CENTER, label, theme::sans(13.5), TEXT);
        let labels = ["1", "2", "3", "4"];
        let chips_w = labels.iter().map(|l| widgets::pill_width(&painter, l, false, 30.0)).sum::<f32>() + 8.0 * 3.0 + 1.0;
        let left = row.left() + label_w + 16.0;
        if let (Some(i), _) = widgets::chips(ui, "write-versions", pos2(left, row.top() + 2.0), chips_w, &labels, self.writer.versions.clamp(1, MOST_VERSIONS) as usize - 1) {
            if editable {
                self.writer.versions = i as u32 + 1;
            }
        }
        let note = tr("每个版本用不同的种子，依次写出，写好一个就能听。");
        let area = Rect::from_min_max(pos2(left + chips_w + 14.0, row.top()), row.max);
        if area.width() > 60.0 {
            let galley = widgets::wrap(&painter, note, theme::sans(12.0), FAINT, area.width());
            if galley.size().y <= area.height() + 2.0 {
                painter.galley(pos2(area.left(), row.center().y - galley.size().y / 2.0), galley, FAINT);
            } else {
                widgets::fit_paragraph(&painter, area, note, 11.5, 10.5, FAINT);
            }
        }
    }

    /// Above the versions of one batch: how many there are and how many
    /// are marked, and the key that keeps only the marked ones.
    pub(super) fn batch_header(&self, ui: &mut Ui, batch: &str, count: usize, asked: &mut Vec<Asked>) {
        let width = ui.available_width() - 8.0;
        let (row, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
        let painter = ui.painter().clone();
        let y = row.center().y;
        let marked = self.writer.drafts.iter().filter(|d| d.version.as_ref().map_or(false, |v| v.batch == batch) && d.keep).count();
        let busy = self.writer.writing_batch(batch);
        if self.writer.confirm_prune.as_deref() == Some(batch) {
            let text = tf!("删除未标记的 {n} 个版本？", n = count - marked);
            painter.text(pos2(row.left() + 4.0, y), Align2::LEFT_CENTER, text, theme::sans(12.5), WARN);
            let mut right = row.right() - 4.0;
            let w = widgets::pill_width(&painter, tr("取消"), false, 26.0);
            right -= w;
            if widgets::pill(ui, ("prune-no", batch), pos2(right, y), 26.0, None, tr("取消"), Pill::Frost, true).0.clicked() {
                asked.push(Asked::CancelPrune);
            }
            let w = widgets::pill_width(&painter, tr("删除"), false, 26.0);
            right -= w + 8.0;
            if widgets::pill(ui, ("prune-yes", batch), pos2(right, y), 26.0, None, tr("删除"), Pill::Peach, true).0.clicked() {
                asked.push(Asked::Prune(batch.to_string()));
            }
            return;
        }
        let head = tf!("{n} 个版本", n = count);
        let head_rect = painter.text(pos2(row.left() + 4.0, y), Align2::LEFT_CENTER, &head, theme::bold(13.0), TEXT);
        let key = tr("只留标记的");
        let key_w = widgets::pill_width(&painter, key, true, 26.0);
        let note = if busy {
            tr("还在写，写好一个就能听。").to_string()
        } else if marked == 0 {
            tr("给喜欢的版本点心形标记。").to_string()
        } else {
            tf!("已标记 {n} 个", n = marked)
        };
        let note_area = Rect::from_min_max(pos2(head_rect.right() + 10.0, row.top()), pos2(row.right() - key_w - 12.0, row.bottom()));
        widgets::fit_paragraph(&painter, note_area, &note, 12.0, 10.5, DIM);
        let enabled = !busy && marked > 0 && marked < count;
        if widgets::pill(ui, ("prune", batch), pos2(row.right() - key_w - 4.0, y), 26.0, Some(&icons::TRASH), key, Pill::Ghost, enabled).0.on_hover_text(tr("删除本组中未标记的版本，保留已标记的版本。")).clicked() {
            asked.push(Asked::AskPrune(batch.to_string()));
        }
    }

    /// The point picker under a draft's card: the song's waveform, the
    /// point (drag or click; the arrow keys move it while the pointer is on
    /// the waveform), and the keys to hear it and to write from it.
    pub(super) fn retake_picker(&self, ui: &mut Ui, area: Rect, index: usize, draft: &Draft, asked: &mut Vec<Asked>) {
        let Some(pick) = self.writer.pick.as_ref() else { return };
        let painter = ui.painter().clone();
        let wave = Rect::from_min_max(pos2(area.left() + 14.0, area.top() + 6.0), pos2(area.right() - 14.0, area.top() + 62.0));
        theme::well(&painter, wave, 8.0);
        let x_of = |t: f64| wave.left() + wave.width() * (t / pick.secs.max(0.1)).clamp(0.0, 1.0) as f32;
        let point_x = x_of(pick.at);
        match &pick.peaks {
            Some(peaks) if !peaks.is_empty() => {
                let step = wave.width() / peaks.len() as f32;
                let mid = wave.center().y;
                for (i, p) in peaks.iter().enumerate() {
                    let x = wave.left() + (i as f32 + 0.5) * step;
                    let h = (p.min(1.0) * (wave.height() / 2.0 - 5.0)).max(0.75);
                    let colour = if x >= point_x { alpha(ICE, 0.85) } else { white(150) };
                    painter.line_segment([pos2(x, mid - h), pos2(x, mid + h)], Stroke::new(step.clamp(1.0, 2.0), colour));
                }
            }
            _ => {
                painter.text(wave.center(), Align2::CENTER_CENTER, tr("正在读取波形…"), theme::sans(12.0), FAINT);
            }
        }
        // What plays now, if this song is playing.
        if let Some(player) = self.player.as_ref().filter(|p| p.path == draft.path) {
            let x = x_of(player.deck.position_secs());
            painter.line_segment([pos2(x, wave.top() + 3.0), pos2(x, wave.bottom() - 3.0)], Stroke::new(1.0_f32, white(200)));
        }
        let response = ui.interact(wave, ui.id().with(("retake-wave", index)), Sense::click_and_drag());
        if let Some(pos) = response.hover_pos() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            painter.line_segment([pos2(pos.x, wave.top() + 3.0), pos2(pos.x, wave.bottom() - 3.0)], Stroke::new(1.0_f32, white(70)));
            let (left, right, shift) = ui.input(|i| (i.key_pressed(egui::Key::ArrowLeft), i.key_pressed(egui::Key::ArrowRight), i.modifiers.shift));
            let step = if shift { RETAKE_STEP } else { 0.5 };
            if left {
                asked.push(Asked::PickAt(pick.at - step));
            } else if right {
                asked.push(Asked::PickAt(pick.at + step + 1e-6));
            }
        }
        if let Some(pos) = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked()) {
            let t = ((pos.x - wave.left()) / wave.width()).clamp(0.0, 1.0) as f64 * pick.secs;
            asked.push(Asked::PickAt(t));
        }
        // The point: a bright line with a handle.
        painter.line_segment([pos2(point_x, wave.top() - 2.0), pos2(point_x, wave.bottom() + 2.0)], Stroke::new(2.0_f32, Color32::WHITE));
        painter.circle_filled(pos2(point_x, wave.top() - 2.0), 4.0, Color32::WHITE);

        let y = wave.bottom() + 24.0;
        let point = tf!("从 {time} 起重写", time = fine_clock(pick.at));
        let point_rect = painter.text(pos2(wave.left(), y), Align2::LEFT_CENTER, point, theme::bold(13.5), TEXT);
        let busy = self.writer.running();
        let mut right = wave.right();
        let go = tr("重写");
        let w = widgets::pill_width(&painter, go, true, 30.0);
        right -= w;
        let blocked = busy || self.writer.blocked_for_retake().is_some();
        let (go_response, _) = widgets::pill(ui, ("retake-go", index), pos2(right, y), 30.0, Some(&icons::WAND), go, Pill::Solid, !blocked);
        if go_response.on_hover_text(self.writer.blocked_for_retake().unwrap_or_else(|| tr("用新种子重写这一点之后的部分。").to_string())).clicked() {
            asked.push(Asked::Retake(index, pick.at));
        }
        let w = widgets::pill_width(&painter, tr("取消"), false, 30.0);
        right -= w + 8.0;
        if widgets::pill(ui, ("retake-close", index), pos2(right, y), 30.0, None, tr("取消"), Pill::Frost, true).0.clicked() {
            asked.push(Asked::ClosePick);
        }
        let listen = tr("试听这里");
        let w = widgets::pill_width(&painter, listen, true, 30.0);
        if right - w - 8.0 > point_rect.right() + 8.0 {
            right -= w + 8.0;
            if widgets::pill(ui, ("retake-listen", index), pos2(right, y), 30.0, Some(&icons::PLAY), listen, Pill::Ghost, true).0.on_hover_text(tr("从这一点前 3 秒开始播放。")).clicked() {
                asked.push(Asked::Audition(draft.path.clone(), pick.at - 3.0));
            }
        } else if widgets::glyph(ui, ("retake-listen", index), pos2(right - 22.0, y), 16.0, &icons::PLAY, true, true, Color32::WHITE, &format!("{listen}\n{}", tr("从这一点前 3 秒开始播放。"))).clicked() {
            asked.push(Asked::Audition(draft.path.clone(), pick.at - 3.0));
        }
        let note = tr("这一点之前保持不变，之后换新种子重写；歌词、长度和速度不变。");
        let note_rect = Rect::from_min_max(pos2(wave.left(), y + 18.0), pos2(wave.right(), area.bottom() - 2.0));
        widgets::fit_paragraph(&painter, note_rect, note, 11.5, 10.5, FAINT);
    }

    /// The row of an undecided retake: A/B against the original, and keep
    /// or discard.
    pub(super) fn compare_row(&self, ui: &mut Ui, card: Rect, y: f32, index: usize, draft: &Draft, asked: &mut Vec<Asked>) {
        let painter = ui.painter().clone();
        let Some(of) = draft.retake.as_ref() else { return };
        let original_there = self.writer.staged || draft.path.with_file_name(&of.of).is_file();
        let comparing = self.writer.comparing.as_ref() == Some(&draft.path) && self.player.as_ref().map_or(false, |p| p.path == draft.path);
        let mut x = card.left() + 46.0;
        for (original, label, tip) in [(true, tr("原版"), tr("听原来的版本（同一位置）")), (false, tr("新版"), tr("听重写的版本（同一位置）"))] {
            let on = comparing && self.writer.hear_original == original;
            let (response, w) = widgets::pill(ui, ("compare", index, original), pos2(x, y), 28.0, None, label, if on { Pill::On } else { Pill::Frost }, !original || original_there);
            if response.on_hover_text(tip).clicked() {
                asked.push(Asked::Compare(index, original));
            }
            x += w + 6.0;
        }
        let mut right = card.right() - 12.0;
        let keep = tr("留下");
        let w = widgets::pill_width(&painter, keep, false, 28.0);
        right -= w;
        if widgets::pill(ui, ("take-keep", index), pos2(right, y), 28.0, None, keep, Pill::Solid, true).0.on_hover_text(tr("留下重写的版本；原版也还在。")).clicked() {
            asked.push(Asked::KeepTake(index));
        }
        let discard = tr("放弃");
        let w = widgets::pill_width(&painter, discard, false, 28.0);
        right -= w + 8.0;
        if widgets::pill(ui, ("take-discard", index), pos2(right, y), 28.0, None, discard, Pill::Ghost, true).0.on_hover_text(tr("删除重写的版本，原版不变。")).clicked() {
            asked.push(Asked::DiscardTake(index));
        }
    }
}

/// The id of the lyrics box (for putting tags at its cursor).
pub(super) fn lyrics_id() -> egui::Id {
    egui::Id::new("write-lyrics-edit")
}
