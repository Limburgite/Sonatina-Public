//! The song that is open: its project, the playback deck, the take in
//! progress or last recorded, its score and the finished mix.

use crate::lang::tr;
use crate::env::Settings;
use crate::jobs::Loaded;
use crate::river::{self, display_range, Note};
use ams_core::{AudioBuffer, Error, Result};
use ams_dsp::pitch::{track_pitch, PitchTrack, HOP_SECS};
use ams_dsp::{Bleed, StreamResampler};
use ams_engine::{Deck, DeckTrack, LivePitch};
use ams_project::{AssetKind, LyricLine, ProjectDir};
use ams_sing::session::{self, MixReport, SongParts, StoredTake, TunedTake, VocalReport};
use ams_sing::live::{pitch_of_rest, without_playback};
use ams_sing::score::SCORE_VERSION;
use ams_sing::{judged_lines, score_take, Score, ScoreOptions};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::Arc;

mod align;
mod finish;
mod keeping;
mod live_score;
pub(crate) mod exporting;
pub(crate) mod arrangement;
use finish::{Built, Recipe};
pub(crate) mod midi;
pub(crate) mod voices;
mod practice;
mod quick;
#[cfg(all(test, windows))]
mod kept_tests;
#[cfg(test)]
pub(crate) use quick::tests::song as sung_song;
pub use practice::{Practice, Stage, BARE_LOOP_SECS, MAX_TEMPO, MIN_TEMPO, PREROLL_SECS, TEMPO_STEP};

/// The furthest the key can be moved either way, in semitones.
pub const KEY_RANGE: i32 = 6;

/// A recording as it came off the microphone, kept so its alignment can be
/// corrected afterwards without singing again.
pub struct RawTake {
    pub samples: Arc<Vec<f32>>,
    pub rate: u32,
    pub song_start_secs: f64,
    pub device_latency_secs: f64,
    pub dropped: u64,
}

/// How the take before the current one went, for "better than last time".
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PreviousTake {
    /// How it was scored (0: before that was noted down). A score of an
    /// earlier version can be shown, not compared.
    #[serde(default)]
    pub version: u32,
    pub total: Option<f32>,
    /// Less than half of the song was recorded (see `Score::of_a_part`).
    #[serde(default)]
    pub part: bool,
    /// (line start in song seconds, that line's score).
    pub lines: Vec<(f64, Option<f32>)>,
}

impl PreviousTake {
    pub fn comparable(&self) -> bool {
        self.version == SCORE_VERSION
    }

    /// The score of the line at `start`, for comparing.
    pub fn line(&self, start: f64) -> Option<f32> {
        self.lines.iter().filter(|_| self.comparable()).find(|(s, _)| (s - start).abs() < 0.05).and_then(|(_, score)| *score)
    }
}

/// What the project remembers about singing this song.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Karaoke {
    /// Key change the song is played in, semitones.
    key: i32,
    /// Key the stored take was sung in.
    take_key: i32,
    applied_trim_ms: Option<f32>,
    previous: Option<PreviousTake>,
    /// How the stored take was scored when its score was last shown (0:
    /// before that was noted down). Not the score itself: that is worked out
    /// at every opening.
    scored: u32,
}

pub(crate) const KARAOKE: &str = "karaoke";

/// The song computed in another (key, tempo in percent).
type KeyResult = ((i32, u32), std::result::Result<(Vec<f32>, Vec<f32>), String>);

pub struct Song {
    pub dir: ProjectDir,
    pub parts: SongParts,
    pub melody: PitchTrack,
    pub monitor_key:Option<session::Scale>,
    /// Key and tuning live tuning goes by, before any key change.
    song_key: Option<session::Key>,
    pub melody_confidence: Option<f32>,
    /// The melody as notes, for drawing.
    pub notes: Vec<Note>,
    /// The part of the guide used for karaoke scoring and display.
    pub targets: river::Targets,
    /// The lines that get judged: (start, end, text).
    pub spans: Vec<(f64, f64, String)>,
    pub range: (f32, f32),
    pub deck: Deck,
    stems: Stems,
    /// Backing found in the take (sung to loudspeakers) and taken out
    /// before it was judged.
    pub bleed: Option<Bleed>,
    /// Pitch points of the take being recorded: (song seconds, MIDI).
    pub live: Vec<(f64, f32)>,
    pub last_voice: Option<std::time::Instant>,
    pub mic_preview: Vec<(f64, f32)>,
    pub mic_fresh: Option<std::time::Instant>,
    /// Score of the line that was just finished while recording: (line, score).
    pub live_line: Option<(usize, ams_sing::LineScore)>,
    /// The take in progress so far.
    pub live_score: live_score::LiveScore,
    /// Word timing and the pronunciation line of the lyrics (karaoke.rs).
    pub lyric_view: crate::karaoke::LyricView,
    pub raw_take: Option<RawTake>,
    pub take: Option<StoredTake>,
    /// The stored take's pitch as drawable points.
    pub take_points: Vec<(f64, f32)>,
    pub score: Option<Score>,
    pub previous: Option<PreviousTake>,
    /// The pitch-corrected take, when correction is on.
    pub tuned: Option<TunedTake>,
    pub tuned_points: Vec<(f64, f32)>,
    /// Pitch score of the corrected take (0..100), measured like the take's.
    pub tuned_pitch_score: Option<f32>,
    /// What `tuned` was made from.
    tuned_recipe: Option<Recipe>,
    /// The notes of the take as the correction found them, on the song's
    /// timeline (known once the finished song has been built).
    pub sung_notes: Vec<ams_sing::session::Note>,
    /// Notes changed by hand, in the take's own time.
    pub(crate) edits: Vec<ams_sing::session::NoteEdit>,
    pub mix: Option<(Arc<AudioBuffer>, MixReport)>,
    /// What the vocal chain measured and did for `mix`.
    pub voice_report: Option<VocalReport>,
    /// The same song with no correction and no effects, at the same
    /// loudness, for comparing (built only while asked for).
    pub original: Option<Arc<AudioBuffer>>,
    /// Build `original` too.
    compare: bool,
    /// The preview plays `original` instead of `mix`.
    pub comparing: bool,
    /// What `mix` was made from, and what the settings ask for now.
    made: Option<Recipe>,
    wanted: Option<Recipe>,
    /// The finished song being built off the UI thread.
    build: Option<Receiver<Built>>,
    /// What it builds, and how to have it stop when that is out of date.
    running: Option<finish::Running>,
    /// What went wrong with storing or reading the notes changed by hand, in
    /// a sentence, until the app has said it.
    pub edits_unsaved: Option<String>,
    /// What could not be stored or read yet, and is tried again.
    pub keeping: keeping::Keeping,
    /// Another number whenever the edits are others than the steps of the
    /// note editor made them: another take, or edits read late. Its way back
    /// ends there.
    pub history: u64,
    /// The take was scored in another way when it was last shown; the app
    /// says so once ([`Song::rejudged_said`]).
    pub rejudged: bool,
    /// Start the preview as soon as the build is done.
    preview_wanted: bool,
    audition: finish::Audition,
    /// Where that preview starts, in seconds.
    preview_from: f64,
    pub preview: Option<Deck>,
    pub work: arrangement::Work,
    pub match_gain: [f32; 2],
    ctx: egui::Context,
    /// Key change being heard, semitones.
    pub key: i32,
    /// Key change asked for; differs from `key` while it is being computed.
    pub key_wanted: i32,
    /// Key the stored take was sung in.
    pub take_key: i32,
    applied_trim_ms: f32,
    key_job: Option<Receiver<KeyResult>>,
    rate: u32,
    pending: Vec<LivePitch>,
    /// Harmony and doubling, as kept with the project.
    pub voices: voices::Voices,
    /// Temporary bus audition. None mixes both, true solos vocals,
    /// false solos backing. Never carry a solo into a different song.
    pub solo_vocal: Option<bool>,
    /// Two processing settings in the open song. Never duplicate the take or note edits.
    pub banks: finish::Banks,
    /// Loop, punch-in and practice tempo.
    pub practice: Practice,
}

pub(crate) const BACKING: usize = 0;
pub(crate) const GUIDE: usize = 1;

fn points(track: &PitchTrack) -> Vec<(f64, f32)> {
    track.cleaned(0.05).midi.iter().enumerate().filter(|(_, m)| **m > 0.0).map(|(i, m)| (track.time(i), *m)).collect()
}

/// The two things the deck plays, interleaved stereo at its rate.
type Stems = [Arc<Vec<f32>>; 2];

fn tracks(stems: &Stems, settings: &Settings) -> Vec<DeckTrack> {
    vec![
        DeckTrack { name: tr("伴奏").into(), samples: stems[BACKING].clone(), gain: settings.backing_gain },
        DeckTrack { name: tr("原唱").into(), samples: stems[GUIDE].clone(), gain: settings.guide_gain },
    ]
}

/// What live tuning is told of the song's `key` when it is played `shift`
/// semitones away from the original.
fn live_keys(key: &session::Key, shift: i32) -> ams_engine::MonitorKeys {
    let of = |scale: session::Scale| {
        let scale = scale.shifted(shift);
        let mask = (0..12).filter(|n| scale.contains(*n)).fold(0, |bits, n| bits | (1 << n));
        ams_engine::MonitorKey { mask, tuning: key.tuning }
    };
    ams_engine::MonitorKeys::new(of(key.scale), key.sections.iter().map(|(from, scale)| (*from, of(*scale))).collect())
}

/// Once per deck, before it plays.
fn install_key(deck: &Deck, key: Option<&session::Key>, shift: i32) {
    if let Some(key) = key {
        deck.install_monitor_keys(live_keys(key, shift));
    }
}

#[test]
fn live_tuning_hears_of_the_key_the_song_is_played_in() {
    let g = session::Scale { root: 7, kind: session::ScaleKind::Major };
    // The last chorus a semitone up.
    let key = session::Key { scale: g, tuning: -0.2, sections: vec![(0.0, g), (90.0, g.shifted(1))], own: None, heard: true };
    let at = |shift: i32, secs: Option<f64>| { let key = live_keys(&key, shift).at(secs); (0..12).filter(|n| key.mask >> n & 1 == 1).collect::<Vec<i32>>() };
    let notes = |shift: i32| at(shift, None);
    assert_eq!(notes(0), [0, 2, 4, 6, 7, 9, 11]);
    assert_eq!(notes(-7), [0, 2, 4, 5, 7, 9, 11]);
    assert_eq!(notes(5), notes(-7));
    assert_eq!(live_keys(&key, 3).at(None).tuning, -0.2);
    assert_eq!((at(0, Some(-1.0)), at(0, Some(89.0))), (notes(0), notes(0)));
    assert_eq!((at(0, Some(90.0)), at(2, Some(200.0))), (notes(1), notes(3)));
}

impl Song {
    pub fn from_loaded(loaded: Loaded, settings: &Settings, ctx: &egui::Context) -> Result<Self> {
        let Loaded { dir, parts, melody, rate, backing, vocals, key: song_key } = loaded;
        let stems: Stems = [Arc::new(backing), Arc::new(vocals)];
        let deck = Deck::open(tracks(&stems, settings), rate)?;
        deck.install_monitor_guide(&melody.data, 0);
        install_key(&deck, song_key.as_ref(), 0);
        let monitor_key=session::estimate_scale(&melody.data).filter(|(_,r)|*r>=0.45).map(|p|p.0);
        settings.apply_live(&deck,monitor_key);
        deck.set_monitor(settings.monitor, settings.monitor_gain, settings.monitor_reverb);
        let memory: Karaoke = dir.project.extra.get(KARAOKE).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
        let mut song = Song {
            solo_vocal: None,
            banks: Default::default(),
            work: arrangement::Work::load(&dir.project),
            voices: voices::Voices::stored(&dir.project),
            range: display_range(&melody.data),
            notes: river::notes(&melody.data),
            targets: river::Targets::default(),
            spans: Vec::new(),
            melody_confidence: melody.confidence,
            melody: melody.data,
            monitor_key,
            song_key,
            dir,
            parts,
            deck,
            stems,
            bleed: None,
            live: Vec::new(),
            last_voice: None,
            mic_preview: Vec::new(),
            mic_fresh: None,
            live_line: None,
            live_score: Default::default(),
            lyric_view: Default::default(),
            raw_take: None,
            take: None,
            take_points: Vec::new(),
            score: None,
            previous: memory.previous,
            tuned: None,
            tuned_points: Vec::new(),
            tuned_pitch_score: None,
            tuned_recipe: None,
            sung_notes: Vec::new(),
            edits: Vec::new(),
            mix: None,
            voice_report: None,
            original: None,
            compare: false,
            comparing: false,
            made: None,
            wanted: None,
            build: None,
            running: None,
            edits_unsaved: None,
            keeping: Default::default(),
            history: keeping::new_history(),
            rejudged: false,
            preview_wanted: false,
            audition: Default::default(),
            preview_from: 0.0,
            preview: None,
            match_gain: [1.,1.],
            ctx: ctx.clone(),
            key: 0,
            key_wanted: 0,
            applied_trim_ms: memory.applied_trim_ms.filter(|ms| ms.is_finite()).unwrap_or(settings.latency_trim_ms).clamp(-300.,500.),
            take_key: memory.take_key.clamp(-KEY_RANGE, KEY_RANGE),
            key_job: None,
            rate,
            pending: Vec::new(),
            practice: Practice::default(),
        };
        song.refresh_spans();
        song.tidy();
        song.restore_take(settings);
        song.rejudged = memory.scored != SCORE_VERSION && song.score.as_ref().is_some_and(|s| s.total.is_some());
        // Built in the background; cheap when the corrected take is
        // already stored in the project.
        song.refresh(settings);
        // The song opens in its original key and moves to the remembered
        // one as soon as that has been computed.
        song.set_key(memory.key, ctx);
        Ok(song)
    }

    pub fn name(&self) -> &str {
        &self.dir.project.name
    }

    fn lyric_lines(&self) -> Option<&[LyricLine]> {
        self.dir.project.lyrics.as_ref().map(|l| l.lines.as_slice())
    }

    fn refresh_spans(&mut self) {
        self.spans = judged_lines(&self.melody, self.lyric_lines());
        let has_lyrics = self.has_lyrics();
        self.targets = river::Targets::new(&self.melody, &self.spans);
        self.lyric_view.refresh(&self.dir, &self.parts.vocals, &self.melody, &self.spans, has_lyrics, &self.ctx);
    }

    fn remember(&mut self) {
        let memory = Karaoke { key: self.key_wanted, take_key: self.take_key, applied_trim_ms: Some(self.applied_trim_ms), previous: self.previous.clone(), scored: if self.rejudged { 0 } else { SCORE_VERSION } };
        if let Ok(value) = serde_json::to_value(memory) {
            self.dir.project.extra.insert(KARAOKE.into(), value);
        }
    }

    /// The app has said that the take is scored in another way than before.
    pub fn rejudged_said(&mut self) {
        self.rejudged = false;
        self.remember();
        // Not stored, it is said once more the next time.
        let _ = self.dir.save();
    }

    fn take_options(&self) -> ScoreOptions {
        ScoreOptions { key_shift: self.take_key as f32, forgive_delay: true, ..Default::default() }
    }

    /// What the deck was playing while a take was recorded, as mono at the
    /// take's rate: `samples` frames from `start` seconds into the song.
    fn played(&self, settings: &Settings, start: f64, frames: usize, rate: u32) -> Result<Vec<f32>> {
        let first = (start * self.rate as f64).round() as i64;
        let count = (frames as f64 * self.rate as f64 / rate as f64).ceil() as usize + 1;
        let gains = [settings.backing_gain, settings.guide_gain];
        let mut mono = vec![0.0f32; count];
        for (stem, gain) in self.stems.iter().zip(gains).filter(|(_, g)| *g > 0.0) {
            for (i, out) in mono.iter_mut().enumerate() {
                let at = first + i as i64;
                if at >= 0 && (at as usize) * 2 + 1 < stem.len() {
                    *out += gain * 0.5 * (stem[at as usize * 2] + stem[at as usize * 2 + 1]);
                }
            }
        }
        if rate == self.rate {
            return Ok(mono);
        }
        let mut resampler = StreamResampler::new(self.rate, rate, 1)?;
        let mut out = Vec::with_capacity(frames + 64);
        resampler.push(&mono, &mut out)?;
        resampler.finish(&mut out)?;
        Ok(out)
    }

    /// The take's pitch with the backing that leaked into the microphone
    /// taken out first, when there is enough of it to matter. Only how the
    /// take is judged changes; the recording is kept as it was sung.
    fn without_bleed(&self, samples: &[f32], rate: u32, start: f64, settings: &Settings) -> Option<(PitchTrack, Bleed)> {
        if self.key != self.take_key || self.practice.tempo != 100 {
            return None; // what is loaded is not what was playing
        }
        let played = self.played(settings, start, samples.len(), rate).ok()?;
        let (clean, bleed) = without_playback(samples, &played, rate).ok()??;
        let mut pitch = pitch_of_rest(&clean, rate).ok()?;
        pitch.offset_secs += start;
        Some((pitch, bleed))
    }

    /// Pick up the take stored in the project, if any, from where it sits on
    /// the timeline.
    fn restore_take(&mut self, settings: &Settings) {
        let Some(asset) = self.dir.project.assets.iter().find(|a| a.kind == AssetKind::Recording).cloned() else { return };
        let Some((track_id, clip)) =
            self.dir.project.tracks.iter().find_map(|t| t.clips.iter().find(|c| c.asset_id == asset.id).map(|c| (t.id.clone(), c.clone())))
        else {
            return;
        };
        let file = self.dir.asset_path(&asset);
        let audio = match ams_core::integrity::patiently(|| std::fs::File::open(&file)).map_err(Error::from).and_then(|_| ams_media::decode_all(&file)) {
            Ok(audio) => audio,
            Err(e) => {
                // In use, it is there again in a moment. The next recording
                // must not delete what nobody has been told about.
                self.keeping.take_busy = matches!(&e, Error::Io(e) if ams_core::integrity::in_use(e));
                if file.exists() && !std::mem::replace(&mut self.keeping.take_unread, true) {
                    // Not the decoders' own words: they are English and long.
                    let why = if matches!(e, Error::Io(_)) { crate::jobs::plain(&e) } else { tr("文件已损坏").into() };
                    self.keeping.said = Some((true, tf!("这首歌的录音没有读出来（{e}）。录音没有删除：{path}", e = why, path = file.display())));
                }
                return;
            }
        };
        (self.keeping.take_unread, self.keeping.take_busy) = (false, false);
        let mono: Vec<f32> = audio.samples.chunks_exact(audio.channels.max(1)).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
        let start = clip.start as f64 / self.dir.project.sample_rate as f64 - clip.source_offset as f64 / audio.sample_rate as f64;
        let Ok(mut pitch) = track_pitch(&mono, audio.sample_rate, HOP_SECS) else { return };
        pitch.offset_secs += start;
        // The key the take was sung in is not loaded yet when it differs
        // from the original; `tick` looks again once it is.
        self.bleed = None;
        if let Some((clean, bleed)) = self.without_bleed(&mono, audio.sample_rate, start, settings) {
            pitch = clean;
            self.bleed = Some(bleed);
        }
        self.raw_take = Some(RawTake { samples: Arc::new(mono), rate: audio.sample_rate, song_start_secs: start + self.applied_trim_ms as f64 / 1000., device_latency_secs: 0.0, dropped: 0 });
        self.take_points = points(&pitch);
        self.take = Some(StoredTake { asset, track_id, song_start_secs: start, pitch });
        self.load_edits();
        self.rescore();
    }

    pub fn apply_gains(&self, settings: &Settings) {
        self.deck.set_gain(BACKING, settings.backing_gain);
        self.deck.set_gain(GUIDE, if self.punch_waiting() { 0.0 } else { settings.guide_gain });
        settings.apply_live(&self.deck,self.monitor_key.map(|s|s.shifted(self.key)));
        self.deck.set_monitor(settings.monitor, settings.monitor_gain, settings.monitor_reverb);
    }

    pub fn is_recording(&self) -> bool {
        self.deck.is_recording()
    }

    /// Whether a key change is still being computed.
    pub fn key_busy(&self) -> bool {
        self.key_job.is_some()
    }

    /// Ask for the song to be played `key` semitones away from the original.
    /// The change is computed off the UI thread and takes effect when ready.
    pub fn set_key(&mut self, key: i32, ctx: &egui::Context) {
        let key = key.clamp(-KEY_RANGE, KEY_RANGE);
        if key == self.key_wanted || self.practice.output_rate.is_some() || self.is_recording() || self.practice.punch.is_some() {
            return;
        }
        let _ = ctx;
        self.key_wanted = key;
        self.start_job();
    }

    /// Swap the deck for one playing the new key and tempo, at the same
    /// position.
    fn apply_key(&mut self, (key, tempo): (i32, u32), backing: Vec<f32>, vocals: Vec<f32>, settings: &Settings) -> Result<()> {
        let stems = [Arc::new(backing), Arc::new(vocals)];
        let deck = Deck::open(tracks(&stems, settings), self.rate)?;
        self.stems = stems;
        self.key = key;
        self.practice.tempo = tempo;
        self.install_deck(deck, settings, true)?;
        // A take restored before its key was loaded can be checked for
        // leaked backing now.
        if self.key == self.take_key && self.bleed.is_none() {
            if let (Some(raw), Some(start)) = (&self.raw_take, self.take.as_ref().map(|t| t.song_start_secs)) {
                if let Some((clean, bleed)) = self.without_bleed(&raw.samples, raw.rate, start, settings) {
                    self.take_points = points(&clean);
                    if let Some(take) = self.take.as_mut() {
                        take.pitch = clean;
                    }
                    self.bleed = Some(bleed);
                    self.rescore();
                }
            }
        }
        self.remember();
        self.dir.save()
    }

    /// Per-frame housekeeping. Returns true when a take just finished
    /// because the song reached its end.
    pub fn tick(&mut self, settings: &Settings) -> Result<bool> {
        if let Some(preview) = &self.preview {
            preview.collect_preview();
            if preview.ended() {
                self.stop_preview();
            }
        }
        self.poll_build()?;
        if self.keep_trying(settings, false) {
            return Ok(true);
        }
        self.lyric_view.poll(&self.dir, &self.parts.vocals);
        let completed = self.key_job.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) =>
                Some(((self.key_wanted, self.practice.tempo_wanted), Err("audio worker stopped".into()))),
        });
        if let Some((wanted, result)) = completed {
            self.key_job = None;
            let output = self.practice.output_rate.take();
            let applied = match result {
                Ok((backing, vocals)) if !self.is_recording() && wanted == (self.key_wanted, self.practice.tempo_wanted) => {
                    if let Some(rate) = output {
                        self.install_output([Arc::new(backing), Arc::new(vocals)], rate, settings)
                    } else {
                        self.apply_key(wanted, backing, vocals, settings)
                    }
                }
                Ok(_) => {
                    (self.key_wanted, self.practice.tempo_wanted) = (self.key, self.practice.tempo);
                    Ok(())
                }
                Err(e) => Err(Error::Invalid(e)),
            };
            if let Err(e) = applied {
                let key_changed = wanted.0 != self.key;
                (self.key_wanted, self.practice.tempo_wanted) = (self.key, self.practice.tempo);
                return Err(Error::Invalid(if output.is_some() { tf!("无法打开音频输出设备：{e}", e = e) }
                    else if key_changed { tf!("变调失败：{e}", e = e) } else { tf!("变速失败：{e}", e = e) }));
            }
        }
        self.pending.clear();
        self.deck.poll_pitch(&mut self.pending);
        if self.is_recording() || self.deck.input_device().is_none() {
            self.mic_preview.clear();
            self.mic_fresh = None;
        } else if let Some(frame) = self.deck.preview_pitch() {
            let time = (self.deck.position_secs() - (self.deck.latency_secs()
                + settings.latency_trim_ms as f64 / 1000. + 0.025) * self.deck.tempo()).max(0.);
            self.show_mic_frame(frame, time);
        }
        self.practice_upkeep(settings)?;
        let observed = self.follow_live(settings);
        if self.deck.finalizing() {
            let result = self.finish_recording(settings);
            return if self.deck.finalizing() { Ok(false) } else { result };
        }
        if self.is_recording() {
            if let Some(secs) = observed { self.score_finished_line(secs, settings); }
            if self.deck.take_interrupted() { return self.finish_recording(settings); }
            if self.practice_tick(settings)? {
                return Ok(false);
            }
            if self.deck.take_ended() {
                return self.finish_recording(settings);
            }
        }
        Ok(false)
    }

    // Deliberately separate from live, the scored take. A seek or loop
    // invalidates old preview points and a paused playhead replaces its dot.
    fn show_mic_frame(&mut self, frame: ams_dsp::pitch::PitchFrame, time: f64) {
        if self.mic_preview.last().is_some_and(|(t, _)| time < *t || time - t > 1.) {
            self.mic_preview.clear();
            self.mic_fresh = None;
        }
        if frame.f0.is_finite() && frame.f0 > 0. && frame.confidence >= ams_dsp::pitch::VOICED_CONFIDENCE && frame.rms >= 0.0015 {
            if self.mic_preview.last().is_some_and(|(t, _)| time == *t) { self.mic_preview.pop(); }
            let old = self.mic_preview.partition_point(|(t,_)| *t < time - 6.);
            self.mic_preview.drain(..old);
            self.mic_preview.push((time, ams_dsp::pitch::hz_to_midi(frame.f0)));
            self.mic_fresh = Some(std::time::Instant::now());
        }
    }

    pub fn start_recording(&mut self, settings: &Settings) -> Result<()> {
        if self.key_busy() {
            return Err(Error::Invalid(self.busy_text().into()));
        }
        self.stop_preview();
        self.deck.open_input()?;
        self.live.clear();
        self.last_voice = None;
        self.clear_live_score();
        self.apply_gains(settings);
        self.deck.start_take()?;
        self.deck.play();
        Ok(())
    }

    /// Stop recording, keep the take and score it. Returns whether there
    /// was a take.
    pub fn finish_recording(&mut self, settings: &Settings) -> Result<bool> {
        // Practice keeps nothing; a line sung again goes to review first.
        if self.practising() {
            self.finish_practice();
            return Ok(false);
        }
        if self.punch_recording() {
            self.finish_punch(settings);
            if self.deck.finalizing() { return Err(Error::Invalid(tr("录音正在写入，请稍候。").into())); }
            return Ok(false);
        }
        self.deck.pause();
        let interrupted = self.deck.take_interrupted();
        let mut take = match self.deck.stop_take() {
            Ok(Some(take)) => take,
            Ok(None) if interrupted => return Err(Error::Device(tr("音频设备已中断。").into())),
            Ok(None) => return Ok(false),
            Err(_) if self.deck.finalizing() => return Err(Error::Invalid(tr("录音正在写入，请稍候。").into())),
            Err(e) => return Err(e),
        };
        if interrupted { return Err(self.interrupted_take(take)); }
        if !take.isolate() || !take.samples.iter().any(|s| s.abs() > 0.0015) {
            self.live.clear();
            self.clear_live_score();
            self.last_voice = None;
            return Err(Error::Invalid(tr("未检测到独立人声。请使用耳机，并选择麦克风输入。").into()));
        }
        let printed=take.corrected();
        let raw = RawTake {
            samples: Arc::new(take.samples),
            rate: take.sample_rate,
            song_start_secs: take.song_start_secs,
            device_latency_secs: take.latency_secs,
            dropped: take.dropped_samples,
        };
        let key = self.key;
        if let Err((e, raw)) = self.replace_take(raw, key, Vec::new(), settings) {
            return Err(self.set_aside(raw, Some(key), e));
        }
        if let Some(samples)=printed {
            let start=self.take.as_ref().unwrap().song_start_secs;
            // The take itself is stored: a print that could not be (the
            // track limit, the disk) is said, and the take goes on as usual.
            match self.store_print(samples,take.sample_rate,start) {
                Ok(())=>self.refresh(settings),
                Err(e)=>self.practice.note=Some(format!("{} ({e})",tr("原声已保存，修音副轨保存失败。"))),
            }
        }
        Ok(true)
    }

    fn interrupted_take(&mut self, take: ams_engine::Take) -> Error {
        let raw = RawTake {
            samples: Arc::new(take.samples), rate: take.sample_rate,
            song_start_secs: take.song_start_secs, device_latency_secs: take.latency_secs,
            dropped: take.dropped_samples,
        };
        self.set_aside(raw, None, Error::Device(tr("音频设备已中断。").into()))
    }

    /// Remember how the current take scored before it is replaced.
    fn keep_as_previous(&mut self) {
        if let Some(score) = &self.score {
            self.previous = Some(PreviousTake { version: SCORE_VERSION, total: score.total, part: score.of_a_part(), lines: score.lines.iter().map(|l| (l.start, l.score)).collect() });
        }
    }

    /// [`Song::place_take`] for tests: the take of a song that has none.
    #[cfg(test)]
    pub fn apply_take(&mut self, raw: RawTake, settings: &Settings) -> Result<()> {
        self.place_take(raw, settings).map_err(|(e, _)| e)
    }

    /// Place a recording on the timeline (compensating delay), store it in
    /// the project and score it. It comes back when it could not be stored.
    /// Until the project is saved with the new take nothing of the old one
    /// is deleted, and after a failure the project is as it was: the old
    /// take is still there and still plays.
    fn place_take(&mut self, raw: RawTake, settings: &Settings) -> std::result::Result<(), (Error, RawTake)> {
        let latency = raw.device_latency_secs + settings.latency_trim_ms as f64 / 1000.0;
        let before = self.dir.project.clone();
        let (mut stored, replaced) = match session::store_take_keeping(&mut self.dir, &raw.samples, raw.rate, raw.song_start_secs, latency) {
            Ok(stored) => stored,
            Err(e) => {
                self.dir.project = before;
                return Err((e, raw));
            }
        };
        let trim = std::mem::replace(&mut self.applied_trim_ms, settings.latency_trim_ms);
        let rejudged = std::mem::take(&mut self.rejudged);
        self.remember();
        if let Err(e) = self.announce_edits(&stored.asset.id).map_err(Error::from).and_then(|()| self.dir.save()) {
            self.recall_edits();
            self.rejudged = rejudged;
            // The same singing stored twice is one file, which the old
            // take then still needs.
            if !before.assets.iter().any(|a| a.id == stored.asset.id) {
                let _ = std::fs::remove_file(self.dir.asset_path(&stored.asset));
            }
            self.dir.project = before;
            self.applied_trim_ms = trim;
            return Err((e, raw));
        }
        // The file of a take that could not be read stays: the message about
        // it says where.
        self.keeping.take_busy = false;
        if std::mem::take(&mut self.keeping.take_unread) {
            self.keep_unread_edits();
        } else {
            for file in replaced {
                let _ = std::fs::remove_file(file);
            }
        }
        self.take_changed();
        self.bleed = None;
        if let Some((clean, bleed)) = self.without_bleed(&raw.samples, raw.rate, stored.song_start_secs, settings) {
            stored.pitch = clean;
            self.bleed = Some(bleed);
        }
        self.take_points = points(&stored.pitch);
        self.forget_finished();
        self.take = Some(stored);
        self.raw_take = Some(raw);
        self.live.clear();
        self.last_voice = None;
        self.clear_live_score();
        self.rescore();
        self.refresh(settings);
        Ok(())
    }

    /// Re-place the current take after the delay correction changed.
    pub fn realign(&mut self, settings: &Settings) -> Result<()> {
        // The build thread may still be reading both the recording and
        // its cached tuning. A delay change only moves a clip.
        let (Some(raw),Some(take)) = (&self.raw_take,&self.take) else { return Ok(()) };
        let start = raw.song_start_secs - raw.device_latency_secs - settings.latency_trim_ms as f64 / 1000.;
        let mut pitch = track_pitch(&raw.samples, raw.rate, HOP_SECS)?;
        pitch.offset_secs += start;
        self.bleed = None;
        if let Some((clean,bleed)) = self.without_bleed(&raw.samples,raw.rate,start,settings) {
            pitch = clean;
            self.bleed = Some(bleed);
        }
        let frames = raw.samples.len() as u64;
        let rate = self.dir.project.sample_rate as f64;
        let clip = self.dir.project.tracks.iter_mut().find(|t| t.id == take.track_id)
            .and_then(|t| t.clips.iter_mut().find(|c| c.asset_id == take.asset.id))
            .ok_or_else(|| Error::Invalid(tr("还没有演唱录音").into()))?;
        clip.start = (start.max(0.) * rate).round() as u64;
        clip.source_offset = ((-start).max(0.) * raw.rate as f64).round().min(frames as f64) as u64;
        clip.length = frames - clip.source_offset;
        let (old,id)=(take.song_start_secs,take.asset.id.clone());
        self.align_print(old,start,&id)?;
        self.take_changed();
        let take = self.take.as_mut().unwrap();
        take.song_start_secs = start;
        self.take_points = points(&pitch);
        take.pitch = pitch;
        self.applied_trim_ms = settings.latency_trim_ms;
        self.remember();
        self.forget_finished();
        self.rescore();
        self.refresh(settings);
        self.dir.save()
    }

    pub fn rescore(&mut self) {
        self.score = self.take.as_ref().map(|take| score_take(&self.melody, &take.pitch, self.lyric_lines(), self.take_options()));
    }

    pub fn discard_take(&mut self) -> Result<()> {
        let before = (self.dir.project.clone(), self.previous.clone());
        self.keep_as_previous();
        // The recording's files go only once the project is saved without
        // them; if that fails the take is still whole.
        let files = session::retire_takes(&mut self.dir);
        self.remember();
        if let Err(e) = self.dir.save() {
            (self.dir.project, self.previous) = before;
            return Err(e);
        }
        for file in files {
            let _ = std::fs::remove_file(file);
        }
        self.take_changed();
        self.forget_finished();
        self.drop_edits();
        self.take = None;
        self.raw_take = None;
        self.take_points.clear();
        self.score = None;
        Ok(())
    }

    /// Use an existing vocal recording as the take, assumed to start with
    /// the song.
    pub fn import_take_file(&mut self, path: &Path, settings: &Settings) -> Result<()> {
        let audio = ams_media::decode_all(path)?;
        if audio.samples.is_empty() {
            return Err(Error::Invalid(tr("这个文件里没有声音").into()));
        }
        let mono = audio.samples.chunks_exact(audio.channels).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
        // A file has no device delay; apply none, whatever the setting.
        let neutral = Settings { latency_trim_ms: 0.0, ..settings.clone() };
        let raw = RawTake { samples: Arc::new(mono), rate: audio.sample_rate, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 };
        self.replace_take(raw, self.key, Vec::new(), &neutral).map_err(|(e, _)| e)
    }

    /// Returns the number of lines and, when the file's times were all off
    /// by the same amount and have been moved onto the melody, by how much.
    pub fn import_lyrics(&mut self, path: &Path) -> Result<(usize, Option<f64>)> {
        let meta = path.metadata()?;
        if !meta.is_file() || meta.len() > 2_000_000 { return Err(Error::Invalid(tr("歌词文件无效或过大。").into())); }
        let mut lyrics = match ams_sing::parse_lyrics_file(path) {
            Ok(lyrics) => lyrics,
            Err(_) if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) => {
                let text = ams_sing::lyrics::decode_text(&std::fs::read(path)?);
                return self.place_words(&text, &path.file_name().unwrap_or_default().to_string_lossy());
            }
            Err(err) => return Err(err),
        };
        if lyrics.lines.len() > 2000 { return Err(Error::Invalid(tr("歌词文件无效或过大。").into())); }
        let count = lyrics.lines.len();
        let moved = ams_sing::suggest_offset(&lyrics.lines, &self.melody).map(|s| s.offset_secs);
        if let Some(secs) = moved {
            ams_sing::shift_lines(&mut lyrics.lines, secs);
        }
        self.dir.project.lyrics = Some(lyrics);
        self.lyrics_changed()?;
        Ok((count, moved))
    }

    pub fn place_words(&mut self, text: &str, source: &str) -> Result<(usize, Option<f64>)> {
        let lyrics = crate::lyrics_edit::words_on_melody(text, source, &self.melody, self.deck.duration_secs())
            .ok_or_else(|| Error::Invalid(tr("歌词文件无效或过大。").into()))?;
        let n = lyrics.lines.len();
        self.set_lyrics(Some(lyrics))?;
        Ok((n, None))
    }

    fn lyrics_changed(&mut self) -> Result<()> {
        // Line scores of the earlier take belong to the old line division.
        self.previous = self.previous.take().map(|p| PreviousTake { lines: Vec::new(), ..p });
        self.remember();
        self.dir.save()?;
        self.refresh_spans();
        self.lines_changed();
        self.clear_live_score();
        self.rescore();
        Ok(())
    }

    /// Replace the lyrics with ones edited by hand (`None` removes them).
    pub fn set_lyrics(&mut self, lyrics: Option<ams_project::Lyrics>) -> Result<()> {
        self.dir.project.lyrics = lyrics;
        self.lyrics_changed()
    }

    /// While lyrics are being timed the original singer is always heard,
    /// whatever the guide volume is set to.
    pub fn guide_up(&self, settings: &Settings) {
        self.deck.set_gain(GUIDE, settings.guide_gain.max(0.8));
    }

    pub fn has_lyrics(&self) -> bool {
        self.dir.project.lyrics.as_ref().map_or(false, |l| !l.lines.is_empty())
    }

    /// Move all the lyrics earlier or later.
    pub fn shift_lyrics(&mut self, secs: f64) -> Result<()> {
        let Some(lyrics) = self.dir.project.lyrics.as_mut() else { return Ok(()) };
        ams_sing::shift_lines(&mut lyrics.lines, secs);
        self.lyrics_changed()
    }

    /// The judged line at `secs`: the one being sung, or the last one sung.
    pub fn line_at(&self, secs: f64) -> Option<usize> {
        self.spans.iter().rposition(|(start, _, _)| *start <= secs + 0.05)
    }

    /// If all lines of the take are early or late together, that is more
    /// likely equipment delay than the singer: the median offset in
    /// milliseconds (positive = late). Correcting it moves the recording and
    /// all later ones, so only a delay the score itself recognised counts,
    /// not lines that happen to be late by a similar amount.
    pub fn latency_suggestion(&self) -> Option<f32> {
        let score = self.score.as_ref()?;
        let shared = score.delay_ms?;
        let mut offsets: Vec<f32> = score.lines.iter().filter(|l| l.coverage >= 0.5).filter_map(|l| l.timing_ms).map(|ms| ms + shared).collect();
        if offsets.len() < 3 {
            return None;
        }
        offsets.sort_by(f32::total_cmp);
        let median = offsets[offsets.len() / 2];
        let mut spread: Vec<f32> = offsets.iter().map(|o| (o - median).abs()).collect();
        spread.sort_by(f32::total_cmp);
        (median.abs() >= 50.0 && spread[spread.len() / 2] <= 50.0).then_some(median)
    }

}
