//! Where things live on this machine: the song library, the model, the
//! optional helpers, and the user's settings.

use crate::lang::tr;
use ams_infer::{ModelPackage, ModelStore};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SEPARATION_MODEL: &str = "htdemucs";

/// Folder holding one project per song: `AMS_LIBRARY`, else a folder in the
/// user's Music directory.
pub fn library_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("AMS_LIBRARY") {
        return PathBuf::from(dir);
    }
    // A test never opens the real library.
    if cfg!(test) {
        return std::env::temp_dir().join("sonatina-test-library");
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
    home.join("Music").join("Sonatina")
}

pub struct Env {
    pub library: PathBuf,
    pub model: Result<ModelPackage, String>,
    pub runtime: Result<PathBuf, String>,
    /// FFmpeg's version once it has been used, empty before; `None` when the
    /// package's FFmpeg is not there.
    pub ffmpeg: Option<String>,
    /// Files of the package (relative paths) that are missing, not the size
    /// its components list says, or that failed the full check before they
    /// were first used. Empty for a developer build, which has no list.
    pub damaged: Vec<String>,
}

/// A part of the package, for saying which one is damaged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Runtime,
    Model,
    Ffmpeg,
    Program,
}

impl Part {
    pub fn of(path: &str) -> Part {
        let path = ams_core::integrity::fold(path);
        if path.starts_with("onnxruntime/") {
            Part::Runtime
        } else if path.starts_with("models/") {
            Part::Model
        } else if path.starts_with("ffmpeg/") {
            Part::Ffmpeg
        } else {
            Part::Program
        }
    }

    pub fn damaged_text(self) -> &'static str {
        match self {
            Part::Runtime => tr("AI 运行库已损坏。"),
            Part::Model => tr("人声分离模型已损坏。"),
            Part::Ffmpeg => tr("FFmpeg 已损坏。"),
            Part::Program => tr("Sonatina 的程序文件已损坏。"),
        }
    }
}

/// The package's files that are missing or of the wrong size, by the
/// program folder's components list: sizes only, cheap enough for every
/// start.
pub fn damaged_components() -> Vec<String> {
    use ams_core::integrity::{check_sizes, program_dir, Check, Components, COMPONENTS};
    let Some(dir) = program_dir() else { return Vec::new() };
    match Components::load(&dir) {
        None => Vec::new(),
        Some(Err(_)) => vec![COMPONENTS.to_string()],
        Some(Ok(list)) => check_sizes(&dir, &list).into_iter().filter(|f| f.check != Check::Fine).map(|f| f.path).collect(),
    }
}

impl Env {
    pub fn detect() -> Self {
        let library = library_dir();
        let _ = std::fs::create_dir_all(&library);
        Env {
            library,
            model: ModelStore::default_location()
                .and_then(|store| store.get(SEPARATION_MODEL))
                .map_err(|e| e.to_string()),
            // Only found here: loaded by the first separation that needs it.
            runtime: ams_infer::runtime::find_library().map_err(|e| e.to_string()),
            // Found, not run: it is checked and run when it is first needed.
            ffmpeg: ams_media::ffmpeg::find().map(|_| String::new()),
            damaged: damaged_components(),
        }
    }

    /// Whether a file of `part` is known to be damaged.
    pub fn is_damaged(&self, part: Part) -> bool {
        self.damaged.iter().any(|p| Part::of(p) == part) || (part == Part::Ffmpeg && ams_media::ffmpeg::damage().is_some())
    }

    /// Takes note of a component that failed its check when it was about to
    /// be used (an error carrying `ams_core::integrity::DAMAGED`). False
    /// when `error` is about something else.
    pub fn note_damage(&mut self, error: &str) -> bool {
        let marker = ams_core::integrity::DAMAGED;
        let Some(at) = error.find(marker) else { return false };
        let path = error[at + marker.len()..].split_whitespace().next().unwrap_or_default().to_string();
        if !self.damaged.contains(&path) {
            self.damaged.push(path);
        }
        true
    }

    /// What is damaged, one sentence per part; `None` when nothing is.
    pub fn damage_text(&self) -> Option<String> {
        let parts: Vec<Part> = [Part::Runtime, Part::Model, Part::Ffmpeg, Part::Program].into_iter().filter(|p| self.is_damaged(*p)).collect();
        (!parts.is_empty()).then(|| parts.iter().map(|p| p.damaged_text()).collect::<Vec<_>>().join(""))
    }

    /// What is missing for preparing a new song, in the user's words: one
    /// short sentence. [`Env::blocking_detail`] has the technical reason.
    pub fn blocking_problem(&self) -> Option<String> {
        if self.is_damaged(Part::Runtime) {
            return Some(tr("AI 运行库已损坏，还不能分离人声。可以在控制台里修复。").to_string());
        }
        if self.is_damaged(Part::Model) {
            return Some(tr("人声分离模型已损坏，还不能分离人声。可以在控制台里修复。").to_string());
        }
        if self.runtime.is_err() {
            return Some(tr("未找到 AI 运行库，无法分离人声。").to_string());
        }
        if self.model.is_err() {
            return Some(tr("未找到人声分离模型，无法分离人声。").to_string());
        }
        None
    }

    /// Why, with the places that were looked in.
    pub fn blocking_detail(&self) -> Option<String> {
        self.runtime.as_ref().err().or(self.model.as_ref().err()).cloned()
    }
}

#[derive(Clone,Copy,Debug,Serialize,Deserialize,PartialEq,Eq)]
#[serde(default)]
pub struct LiveControls {
    pub scale:u8, pub root:u8, pub custom:u16,
    pub retune:u8, pub humanize:u8, pub tolerance:u8, pub transition:u8,
    pub quality:bool, pub stage:bool, pub formant:bool, pub dual:bool,
    pub quick:[u8;4],
}
impl Default for LiveControls {
    fn default()->Self {
        Self {scale:0,root:0,custom:4095,retune:18,humanize:75,tolerance:0,
            transition:18,quality:false,stage:false,formant:false,dual:false,quick:[4,0,0,0]}
    }
}
impl LiveControls {
    pub fn options(self, detected:Option<ams_sing::session::Scale>)->ams_engine::MonitorOptions {
        use ams_sing::session::{Scale,ScaleKind};
        let scale=match self.scale {
            1=>detected,
            2|3=>Some(Scale{root:self.root%12,kind:if self.scale==2 {ScaleKind::Major} else {ScaleKind::Minor}}),
            _=>None,
        };
        let mask=if self.scale==4 && self.custom&4095!=0 {self.custom&4095} else {
            scale.map_or(4095,|s|(0..12).filter(|&n|s.contains(n)).fold(0,|bits,n|bits|(1<<n)))
        };
        ams_engine::MonitorOptions {mask,retune_ms:self.retune,humanize:self.humanize,tolerance:self.tolerance,
            transition_ms:self.transition,formant:self.formant,quality:self.quality,live:self.stage,dual:self.dual}
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Extra recording delay to compensate, on top of what the audio system
    /// reports, in milliseconds.
    pub latency_trim_ms: f32,
    pub backing_gain: f32,
    /// Level of the original singer while singing (a guide; never exported).
    pub guide_gain: f32,
    /// Last nonzero guide volume, restored when switching back from solo.
    pub last_guide_gain: f32,
    pub vocal_trim_db: f32,
    pub export_format: String,
    /// The MIDI export also writes the original melody, as a second track.
    pub midi_with_original: bool,
    /// Pitch correction for the finished song: off, natural, studio,
    /// electronic, or custom (the values in `studio`).
    pub tune_mode: String,
    /// The professional settings of the tuning page.
    pub studio: Studio,
    /// Songs marked as favourites, by project folder name.
    pub favourites: Vec<String>,
    /// Whether the backdrop drifts. Off keeps the window still when idle.
    pub motion: bool,
    /// ask (default), background, or exit. Unknown values fall back to ask.
    pub close_behavior: String,
    /// Interface language: a language tag, or `auto` to follow the system.
    pub language: String,
    /// Playback and recording devices by name; empty is the system default.
    pub output_device: String,
    pub input_device: String,
    pub audio_driver:u8,
    pub buffer_frames:u32,
    /// See [`ams_engine::AudioConfig::way`]; 0 is the usual one.
    pub audio_way:u8,
    pub asio_device:String,
    /// Ear monitoring: hear your own voice in the headphones while the
    /// microphone is open, at this level and with this much reverb.
    pub monitor: bool,
    pub monitor_tune: bool,
    pub live: LiveControls,
    pub monitor_strength: f32,
    /// 0 = sustained pitch centre, 1 = fast chromatic, 2 = song reference.
    pub monitor_style: u8,
    pub monitor_gain: f32,
    pub monitor_reverb: f32,
    /// How the monitored voice sounds: a key of
    /// `ams_engine::MONITOR_PRESETS`; `monitor_reverb` scales its space.
    pub monitor_preset: String,
    /// The singer's comfortable range, from the range test.
    pub voice_range: Option<crate::range::VoiceRange>,
    /// The choices of the stems export.
    pub stems: crate::app::stems::StemsPrefs,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { latency_trim_ms: 0.0, backing_gain: 1.0, guide_gain: 0.25, last_guide_gain: 0.25, vocal_trim_db: 0.0, export_format: "wav".into(), midi_with_original: false, tune_mode: "natural".into(), studio: Studio::default(), favourites: Vec::new(), motion: true, close_behavior: "ask".into(), language: "auto".into(), output_device: String::new(), input_device: String::new(), audio_driver:0, buffer_frames:0, audio_way:0, asio_device:String::new(), monitor: false, monitor_tune: false, live:LiveControls::default(), monitor_strength: 0.75, monitor_style: 0, monitor_gain: 1.0, monitor_reverb: 0.2, monitor_preset: "dry".into(), voice_range: None, stems: Default::default() }
    }
}

/// Pitch correction in detail, the vocal chain, the tracks and the master.
/// Choosing a preset fills these in; changing one of them makes the
/// setting "custom". They follow the singer from song to song, like a
/// channel strip, rather than being kept per song.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Studio {
    /// melody, scale or chromatic.
    pub target: String,
    /// Keep reference filtering and alignment when changing the Auto preset.
    pub auto_reference: bool,
    /// Root of the key, 0 = C; -1 = estimated from the song.
    pub scale_root: i32,
    /// major, minor or pentatonic.
    pub scale_kind: String,
    pub strength: f32,
    pub retune_ms: f32,
    pub vibrato: f32,
    pub max_correction: f32,
    /// Slow drift taken out of every note, 0 to 1 (notes can have their own).
    pub drift: f32,
    /// Unvoiced sounds (s, t, breaths) left out of the correction.
    pub protect_unvoiced: bool,
    /// Aligning to the original singer: share of the way each note moves
    /// (0 to 1) and the furthest it moves, in milliseconds.
    pub align_strength: f32,
    pub align_max_ms: f32,
    /// Vocal effects: off, clean, standard, spacious or custom.
    pub voice: String,
    pub chain: ams_dsp::fx::ChainSettings,
    pub vocal_pan: f32,
    pub backing_db: f32,
    pub backing_pan: f32,
    pub target_lufs: f32,
    pub limiter: bool,
    pub ceiling_dbtp: f32,
}

impl Default for Studio {
    fn default() -> Self {
        let natural = ams_sing::session::TuneOptions::natural();
        Studio {
            target: "melody".into(),
            auto_reference: false,
            scale_root: -1,
            scale_kind: "major".into(),
            strength: natural.strength,
            retune_ms: natural.retune_ms,
            vibrato: natural.vibrato,
            max_correction: natural.max_correction,
            drift: natural.drift,
            protect_unvoiced: natural.protect_unvoiced,
            align_strength: 0.8,
            align_max_ms: 150.0,
            voice: "standard".into(),
            chain: ams_dsp::fx::ChainSettings::standard(),
            vocal_pan: 0.0,
            backing_db: 0.0,
            backing_pan: 0.0,
            target_lufs: -14.0,
            limiter: false,
            ceiling_dbtp: -1.0,
        }
    }
}

impl Settings {
    fn path(library: &Path) -> PathBuf {
        library.join("settings.json")
    }

    pub fn load(library: &Path) -> Self {
        let mut settings: Self = read_kept(&Self::path(library));
        // Older settings saved a preset name independently of its sliders.
        // Keep the displayed controls in sync with what renders on load.
        if ams_sing::session::TuneMode::from_key(&settings.tune_mode).is_some() {
            settings.use_tune_preset(&settings.tune_mode.clone());
        }
        // Older versions could display Off while noise reduction was still active.
        settings.voice_edited();
        settings.monitor_strength = settings.monitor_strength.clamp(0.05,1.);
        settings.live.root%=12;
        if settings.live.scale>4 {settings.live.scale=0;}
        settings.live.custom&=4095;
        if settings.live.custom==0 {settings.live.custom=4095;}
        settings.live.quick[0]=settings.live.quick[0].clamp(1,200);
        settings.live.quick[1]=settings.live.quick[1].min(100);
        settings.live.quick[2]=settings.live.quick[2].min(50);
        settings.live.quick[3]=settings.live.quick[3].min(150);
        settings.live.retune=settings.live.retune.clamp(1,200);
        settings.live.humanize=settings.live.humanize.min(100);
        settings.live.tolerance=settings.live.tolerance.min(50);
        settings.live.transition=settings.live.transition.min(150);
        if settings.monitor_style > 2 { settings.monitor_style = 0; }
        settings
    }

    pub fn save(&self, library: &Path) {
        write_kept(&Self::path(library), self);
    }
}

/// Files that were there but could not be read: not to be written over.
static UNREAD: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

/// `<name>.unreadable` beside `path`, then `<name>.unreadable-2` and so on:
/// what was put aside earlier is not written over.
fn put_aside(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    (1..).map(|n| {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(if n == 1 { ".unreadable".into() } else { format!(".unreadable-{n}") });
        path.with_file_name(name)
    })
}

/// Reads one of the library's small JSON files (settings, works, practice
/// days). A file that is there but cannot be read (cut short by a full disk,
/// written by a newer version) is copied beside itself as `<name>.unreadable`
/// before the defaults take over, so the next save does not destroy the only
/// copy of what the user had.
pub(crate) fn read_kept<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    let bytes = match ams_core::integrity::patiently(|| std::fs::read(path)) {
        Ok(bytes) => {
            UNREAD.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
            bytes
        }
        Err(e) => {
            // In use for longer: the next save sees to it.
            if e.kind() != std::io::ErrorKind::NotFound {
                UNREAD.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf());
            }
            return T::default();
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => {
            if !bytes.is_empty() {
                // Found again at every start until something is saved: one copy.
                let copy = put_aside(path).find(|copy| std::fs::read(copy).map_or_else(|_| !copy.exists(), |old| old == bytes));
                let _ = copy.map(|copy| std::fs::write(copy, &bytes));
            }
            T::default()
        }
    }
}

/// Writes one of the library's small JSON files whole: the earlier file
/// stays as it was if the write cannot be finished. One that could not be
/// read before is first put aside as `<name>.unreadable`.
pub(crate) fn write_kept<T: serde::Serialize>(path: &Path, value: &T) {
    let mut unread = UNREAD.lock().unwrap_or_else(|e| e.into_inner());
    if unread.contains(path) {
        let Some(copy) = put_aside(path).find(|copy| !copy.exists()) else { return };
        match std::fs::rename(path, copy) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return,
            _ => unread.remove(path),
        };
    }
    drop(unread);
    if let Ok(json) = serde_json::to_vec_pretty(value) {
        let _ = ams_core::integrity::write_whole(path, &json);
    }
}

/// A song in the library.
pub struct LibraryItem {
    pub root: PathBuf,
    /// The project folder's name: what favourites are stored under.
    pub key: String,
    pub name: String,
    pub ready: bool,
    pub has_take: bool,
    pub modified_ms: u64,
}

pub fn scan_library(library: &Path) -> Vec<LibraryItem> {
    let mut items: Vec<LibraryItem> = std::fs::read_dir(library)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().map_or(false, |x| x == "amsproj"))
                .filter_map(|root| {
                    let dir = ams_project::ProjectDir::peek(&root).ok()?;
                    Some(LibraryItem {
                        key: root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        name: dir.project.name.clone(),
                        ready: ams_sing::session::find_parts(&dir).is_some(),
                        has_take: dir.project.assets.iter().any(|a| a.kind == ams_project::AssetKind::Recording),
                        modified_ms: dir.project.modified_ms,
                        root,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    items.sort_by(|a, b| b.modified_ms.cmp(&a.modified_ms));
    items
}

/// A project folder for importing `song`: reuses the existing project for
/// the same file name, otherwise picks an unused name.
pub fn project_root_for(library: &Path, song: &Path) -> PathBuf {
    let stem: String = song
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "song".into())
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) || c.is_control() { '_' } else { c })
        .collect();
    let file_name = song.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for n in 1.. {
        let name = if n == 1 { stem.clone() } else { format!("{stem} ({n})") };
        let root = library.join(format!("{name}.amsproj"));
        match ams_project::ProjectDir::open(&root) {
            Err(_) if !root.exists() => return root,
            // In use: opening it says so. A second project for the same song
            // would separate it again.
            Err(ams_core::Error::Io(_)) => return root,
            Ok((dir, _)) if dir.project.assets.iter().any(|a| a.original_name == file_name) => return root,
            _ => continue,
        }
    }
    unreachable!()
}

#[cfg(test)]
mod damage_tests {
    use super::*;

    fn env() -> Env {
        Env { library: PathBuf::new(), model: Err(String::new()), runtime: Err(String::new()), ffmpeg: None, damaged: Vec::new() }
    }

    #[test]
    fn a_damaged_component_is_named_by_its_part_and_blocks_only_what_needs_it() {
        let mut env = env();
        assert_eq!(env.damage_text(), None);
        assert!(!env.note_damage("loading x: Windows error 126"));
        let error = ams_core::integrity::Damage::Changed("onnxruntime/onnxruntime.dll".into()).to_string();
        assert!(env.note_damage(&format!("preparing: {error}")));
        assert!(env.note_damage(&error), "noted once");
        assert_eq!(env.damaged, ["onnxruntime/onnxruntime.dll"]);
        assert!(env.is_damaged(Part::Runtime) && !env.is_damaged(Part::Model));
        assert_eq!(env.damage_text().as_deref(), Some(Part::Runtime.damaged_text()));
        assert_eq!(env.blocking_problem().as_deref(), Some(tr("AI 运行库已损坏，还不能分离人声。可以在控制台里修复。")));
        env.damaged.push("models/htdemucs/model.onnx".into());
        assert_eq!(env.damage_text().unwrap(), format!("{}{}", Part::Runtime.damaged_text(), Part::Model.damaged_text()));
        assert_eq!(Part::of("FFmpeg\\ffprobe.exe"), Part::Ffmpeg);
        assert_eq!(Part::of("Sonatina.exe"), Part::Program);
    }
}

impl Settings {
    pub fn toggle_guide(&mut self) {
        if self.guide_gain > 0.0 {
            self.last_guide_gain = self.guide_gain.min(1.0);
            self.guide_gain = 0.0;
        } else {
            self.guide_gain = if self.last_guide_gain > 0.0 { self.last_guide_gain.min(1.0) } else { 0.25 };
        }
    }
}

#[test]
fn guide_switch_restores_last_audible_gain_even_after_reopening() {
    let mut s: Settings = serde_json::from_str(r#"{"guide_gain":0.65}"#).unwrap();
    s.toggle_guide();
    assert_eq!(s.guide_gain, 0.0);
    let mut reopened: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    reopened.toggle_guide();
    assert_eq!(reopened.guide_gain, 0.65);
    assert_eq!(reopened.backing_gain, s.backing_gain);
    assert_eq!(reopened.monitor, s.monitor);
}

impl Settings {
    pub(crate) fn apply_monitor_tuning(&self, deck: &ams_engine::Deck) {
        self.apply_live(deck,None);
    }
    pub(crate) fn apply_live(&self,deck:&ams_engine::Deck,auto:Option<ams_sing::session::Scale>) {
        let mut options=self.live.options(auto);
        if self.monitor_style==1 {
            [options.retune_ms,options.humanize,options.tolerance,options.transition_ms]=self.live.quick;
        }
        deck.set_monitor_options(options);
        use ams_engine::MonitorStyle;
        let style = match self.monitor_style {
            1 => MonitorStyle::Tight,
            2 => MonitorStyle::Guide,
            _ => MonitorStyle::Natural,
        };
        deck.set_monitor_style(style, self.latency_trim_ms);
        deck.set_monitor_tuning(self.monitor_tune, self.monitor_strength);
    }
}

#[test]
fn live_scales_follow_key_only_in_auto_mode() {
    use ams_sing::session::{Scale,ScaleKind};
    let c=Scale{root:0,kind:ScaleKind::Major};
    let mut s=LiveControls{scale:1,..Default::default()};
    assert_eq!(s.options(None).mask,4095);
    assert_eq!(s.options(Some(c)).mask,0xab5);
    assert_eq!(s.options(Some(c.shifted(1))).mask,0x56b);
    s.scale=2;
    assert_eq!(s.options(Some(c.shifted(1))).mask,0xab5);
    s.scale=4;s.custom=0x81;
    assert_eq!(s.options(None).mask,0x81);
}

impl Settings {
    pub fn audio_config(&self)->ams_engine::AudioConfig {
        ams_engine::AudioConfig{driver:self.audio_driver, frames:self.buffer_frames, asio:self.asio_device.clone(), way:self.audio_way}
    }
}

/// Defaults taken for settings that could not be read are not written over
/// them.
#[cfg(windows)]
#[test]
fn a_settings_file_in_use_is_not_written_over() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mut settings = Settings { latency_trim_ms: 37.0, ..Default::default() };
    settings.save(dir.path());
    let path = dir.path().join("settings.json");
    let held = || std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    let hold = held();
    let waiting = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(hold);
    });
    assert_eq!(Settings::load(dir.path()).latency_trim_ms, 37.0);
    waiting.join().unwrap();
    let hold = held();
    settings = Settings::load(dir.path());
    assert_eq!(settings.latency_trim_ms, 0.0);
    settings.save(dir.path());
    drop(hold);
    assert_eq!(Settings::load(dir.path()).latency_trim_ms, 37.0, "still what it was");
    // Read again, it is saved as ever.
    let hold = held();
    settings = Settings::load(dir.path());
    drop(hold);
    settings.save(dir.path());
    let kept: Settings = serde_json::from_slice(&std::fs::read(dir.path().join("settings.json.unreadable")).unwrap()).unwrap();
    assert_eq!((kept.latency_trim_ms, Settings::load(dir.path()).latency_trim_ms), (37.0, 0.0));
}

#[test]
fn a_damaged_settings_file_is_kept_aside_and_saving_is_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = Settings::path(dir.path());
    // Nothing there: defaults, and nothing is put aside.
    let fresh = Settings::load(dir.path());
    assert!(!path.with_file_name("settings.json.unreadable").exists());
    // A file cut short by a full disk: defaults again, the bytes are kept.
    std::fs::write(&path, br#"{"language":"de","favourites":["a","#).unwrap();
    let after = Settings::load(dir.path());
    assert_eq!(after.language, fresh.language);
    assert_eq!(std::fs::read(path.with_file_name("settings.json.unreadable")).unwrap(), br#"{"language":"de","favourites":["a","#);
    // Saving leaves one whole file and no draft.
    let mut mine = after;
    mine.language = "fr".into();
    mine.save(dir.path());
    assert_eq!(Settings::load(dir.path()).language, "fr");
    assert!(!path.with_file_name("settings.json.new").exists());
}

#[test]
fn first_export_works_without_external_encoders() {
    let choice = Settings::default().export_format;
    let format = crate::app::FORMATS.iter().find(|f| f.0 == choice).unwrap();
    assert_eq!(choice, "wav");
    assert!(!format.2.needs_ffmpeg());
}
