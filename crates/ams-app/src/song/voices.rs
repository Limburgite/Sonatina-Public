//! Harmony and doubling of the open song: what is asked for and the key the
//! harmony is built in. Kept in the project, not in the settings: which
//! voices a song gets is part of its arrangement, unlike the vocal chain
//! and the master, which follow the singer from song to song.

use super::Song;
use ams_core::{AudioBuffer, Result};
use ams_dsp::pitch::PitchTrack;
use ams_project::{Asset, ProjectDir};
use ams_sing::session::{ChainSettings, MixSettings, Scale, ScaleKind, SongParts, StoredTake, VocalReport};
use ams_sing::voices::{harmony_key, with_voices, BackingVoices, Interval, VoiceMix};
use serde::{Deserialize, Serialize};

const VOICES: &str = "voices";

/// Levels (against the lead) and places a new voice starts at: a harmony a
/// little under the lead and to one side, a double further under and to
/// the other.
pub const HARMONY_DB: f32 = -6.0;
pub const HARMONY_PAN: f32 = -0.3;
pub const DOUBLE_DB: f32 = -8.0;
pub const DOUBLE_PAN: f32 = 0.3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Voices {
    pub harmony: bool,
    /// third-above, third-below or fifth-above.
    pub interval: String,
    /// Level against the lead, dB.
    pub harmony_db: f32,
    pub harmony_pan: f32,
    pub double: bool,
    pub double_db: f32,
    pub double_pan: f32,
    /// Root of the song's key for the harmony, in the song's original key
    /// (0 = C); -1 = estimated from the original melody.
    pub root: i32,
    /// major or minor, with a chosen root.
    pub kind: String,
}

impl Default for Voices {
    fn default() -> Self {
        Voices {
            harmony: false,
            interval: Interval::ThirdAbove.key().into(),
            harmony_db: HARMONY_DB,
            harmony_pan: HARMONY_PAN,
            double: false,
            double_db: DOUBLE_DB,
            double_pan: DOUBLE_PAN,
            root: -1,
            kind: "major".into(),
        }
    }
}

impl Voices {
    /// What they are in a project; the defaults (both off) when absent.
    pub fn stored(project: &ams_project::Project) -> Self {
        project.extra.get(VOICES).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
    }

    pub fn interval(&self) -> Interval {
        Interval::from_key(&self.interval).unwrap_or(Interval::ThirdAbove)
    }

    /// The key as chosen by hand, in the song's original key.
    pub fn chosen_key(&self) -> Option<Scale> {
        let kind = if self.kind == "minor" { ScaleKind::Minor } else { ScaleKind::Major };
        (0..12).contains(&self.root).then_some(Scale { root: self.root as u8, kind })
    }

    /// What the finished song is built with.
    pub fn spec(&self) -> BackingVoices {
        let mix = |db: f32, pan: f32| VoiceMix { level_db: db.clamp(-30.0, 6.0), pan: pan.clamp(-1.0, 1.0) };
        BackingVoices {
            harmony: self.harmony.then(|| (self.interval(), mix(self.harmony_db, self.harmony_pan))),
            double: self.double.then(|| mix(self.double_db, self.double_pan)),
            key: self.chosen_key(),
        }
    }
}

impl Song {
    /// Keep the voices with the project (nothing is written while they are
    /// all at their defaults).
    pub fn save_voices(&mut self) -> Result<()> {
        if self.voices == Voices::default() {
            self.dir.project.extra.remove(VOICES);
        } else if let Ok(value) = serde_json::to_value(&self.voices) {
            self.dir.project.extra.insert(VOICES.into(), value);
        }
        self.dir.save()
    }

    /// The key the harmony is built in, in the key the take was sung in.
    pub fn harmony_key(&self) -> Scale {
        harmony_key(self.voices.chosen_key(), self.tuned.as_ref().and_then(|t| t.found.key), &self.melody, self.take.as_ref().map(|t| &t.pitch), self.take_key)
    }
}

/// The lead of the finished song with its backing voices, for the build:
/// the voice to mix, what the vocal chain measured, and the mix settings to
/// use with that voice.
#[allow(clippy::too_many_arguments)]
pub(super) fn join(
    dir: &mut ProjectDir,
    parts: &SongParts,
    take: &StoredTake,
    tuned: Option<&Asset>,
    // The key the correction put the take in.
    corrected: Option<Scale>,
    voice: Option<(AudioBuffer, VocalReport)>,
    chain: &ChainSettings,
    mix: MixSettings,
    voices: &BackingVoices,
    take_key: i32,
    melody: &PitchTrack,
) -> Result<(Option<AudioBuffer>, Option<VocalReport>, MixSettings)> {
    let (lead, report) = match voice {
        Some((audio, report)) => (Some(audio), Some(report)),
        None => (None, None),
    };
    let key = harmony_key(voices.key, corrected, melody, Some(&take.pitch), take_key);
    let (lead, mix) = with_voices(dir, parts, take, tuned, lead, chain, mix, voices, key)?;
    Ok((lead, report, mix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voices_start_off_and_old_projects_have_none() {
        let voices = Voices::default();
        assert!(!voices.spec().any());
        assert_eq!(voices.spec().key, None);
        let old: Voices = serde_json::from_str("{}").unwrap();
        assert_eq!(old, voices);
        let partial: Voices = serde_json::from_str(r#"{"harmony": true, "interval": "fifth-above", "root": 9, "kind": "minor"}"#).unwrap();
        let spec = partial.spec();
        assert_eq!(spec.harmony.map(|h| h.0), Some(Interval::FifthAbove));
        assert_eq!(spec.harmony.map(|h| h.1), Some(VoiceMix { level_db: HARMONY_DB, pan: HARMONY_PAN }));
        assert_eq!(spec.key, Some(Scale { root: 9, kind: ScaleKind::Minor }));
        assert!(spec.double.is_none());
        let odd: Voices = serde_json::from_str(r#"{"double": true, "double_db": 40, "double_pan": -3, "interval": "ninth"}"#).unwrap();
        assert_eq!(odd.spec().double, Some(VoiceMix { level_db: 6.0, pan: -1.0 }));
        assert_eq!(odd.interval(), Interval::ThirdAbove);
    }
}
