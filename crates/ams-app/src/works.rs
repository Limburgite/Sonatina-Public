//! Finished files the app has written (songs and clips), so they can be
//! found again and played here without leaving the app.

use ams_core::Result;
use ams_dsp::{to_stereo, StreamResampler};
use ams_engine::{Deck, DeckTrack};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Work {
    pub path: PathBuf,
    /// What it was written as, e.g. `FLAC 24-bit · 96 kHz`.
    pub format: String,
    /// Local date it was written, `YYYY-MM-DD`.
    pub made: String,
    pub secs: f64,
    /// Written by the song-writing model.
    #[serde(default)]
    pub ai: bool,
}

impl Work {
    pub fn title(&self) -> String {
        self.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Works {
    /// Newest first.
    pub items: Vec<Work>,
}

impl Works {
    fn path(library: &Path) -> PathBuf {
        library.join("works.json")
    }

    /// Where exports are offered to be saved.
    pub fn folder(library: &Path) -> PathBuf {
        library.join("Works")
    }

    pub fn load(library: &Path) -> Self {
        crate::env::read_kept(&Self::path(library))
    }

    pub fn save(&self, library: &Path) {
        crate::env::write_kept(&Self::path(library), self);
    }

    /// Record a file that was just written; writing to the same path again
    /// replaces the earlier entry.
    pub fn add(&mut self, work: Work) {
        self.items.retain(|w| w.path != work.path);
        self.items.insert(0, work);
    }
}

/// A file being played back.
pub struct Player {
    pub path: PathBuf,
    pub deck: Deck,
}

impl Player {
    /// Decode any supported audio or video file and start playing it.
    pub fn open(path: &Path) -> Result<Self> {
        let audio = ams_media::decode_all(path)?;
        let (rate, _) = Deck::output_format()?;
        let mut stereo = Vec::with_capacity(audio.frames() * 2);
        to_stereo(&audio.samples, audio.channels, &mut stereo);
        if audio.sample_rate != rate {
            let mut resampler = StreamResampler::new(audio.sample_rate, rate, 2)?;
            let mut out = Vec::new();
            resampler.push(&stereo, &mut out)?;
            resampler.finish(&mut out)?;
            stereo = out;
        }
        let deck = Deck::open(vec![DeckTrack { name: "work".into(), samples: Arc::new(stereo), gain: 1.0 }], rate)?;
        deck.play();
        Ok(Player { path: path.to_path_buf(), deck })
    }
}

/// Today's local date as `YYYY-MM-DD`.
pub fn today_text() -> String {
    let (y, m, d, _) = crate::stats::local_now();
    format!("{y:04}-{m:02}-{d:02}")
}

/// Show the file in the system's file manager.
pub fn reveal(path: &Path) {
    // By its full path in the Windows folder: a program named explorer.exe
    // next to Sonatina or on PATH is never started instead.
    #[cfg(windows)]
    if let Some(explorer) = ams_core::integrity::windows_program("explorer.exe") {
        let _ = std::process::Command::new(explorer).arg(format!("/select,{}", path.display())).spawn();
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path.parent().unwrap_or(path)).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn works_are_kept_newest_first_and_rewrites_replace() {
        let work = |name: &str, format: &str| Work { path: PathBuf::from(name), format: format.into(), made: "2026-12-06".into(), secs: 10.0, ai: false };
        let mut works = Works::default();
        works.add(work("a.flac", "FLAC"));
        works.add(work("b.mp3", "MP3"));
        works.add(work("a.flac", "FLAC 96"));
        assert_eq!(works.items.len(), 2);
        assert_eq!(works.items[0].format, "FLAC 96");
        assert_eq!(works.items[1].title(), "b");
        let tmp = std::env::temp_dir().join(format!("sonatina-works-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        works.save(&tmp);
        assert_eq!(Works::load(&tmp).items, works.items);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
