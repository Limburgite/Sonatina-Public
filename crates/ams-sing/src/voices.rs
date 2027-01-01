//! Backing voices in the finished song: a harmony and a double made from
//! the lead (the corrected take, or the take itself when correction is
//! off), see [`ams_tune::harmony`].
//!
//! Each voice is made once and stored with the project as a derived asset
//! of the take (process `voices`), found again by the lead it was made from
//! and the key; only one of each kind is kept, and none made from a lead
//! that is gone (a correction replaced since). Level and pan are applied
//! when mixing, so moving them is quick. The voices go through the same
//! vocal chain as the lead, each with its own pan, and their level is set
//! against the lead's measured loudness. The lead keeps the level it has
//! without them: the automatic vocal level is still worked out from the
//! lead alone.

use crate::session::{ChainSettings, MixSettings, SongParts, StoredTake};
use ams_core::{db_to_lin, AudioBuffer, Error, Result};
use ams_dsp::pitch::PitchTrack;
use ams_media::BitDepth;
use ams_project::{Asset, Derivation, ProjectDir};
pub use ams_tune::harmony::Interval;
use ams_tune::{Scale, ScaleKind};

/// Level against the lead (dB) and place between left and right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoiceMix {
    pub level_db: f32,
    /// -1 (left) ..= +1 (right).
    pub pan: f32,
}

/// The backing voices asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BackingVoices {
    /// The harmony and how it is mixed; `None` leaves it out.
    pub harmony: Option<(Interval, VoiceMix)>,
    /// The double; `None` leaves it out.
    pub double: Option<VoiceMix>,
    /// The song's key as chosen by hand, in the song's original key (the
    /// karaoke key change is added); `None` estimates it.
    pub key: Option<Scale>,
}

impl BackingVoices {
    pub fn any(&self) -> bool {
        self.harmony.is_some() || self.double.is_some()
    }
}

/// One backing voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    Harmony(Interval),
    Double,
}

impl Voice {
    /// The stored asset's output name.
    fn output(self) -> &'static str {
        match self {
            Voice::Harmony(interval) => interval.key(),
            Voice::Double => "double",
        }
    }
}

const PROCESS: &str = "voices";

/// The key a harmony is built in, in the key the take was sung in: the one
/// chosen, moved by the key change, or the one the correction put the voice
/// in (`corrected`, see `Found::key`): a harmony in another would clash with
/// it. Without a correction the one the original melody is in (from the take
/// itself when the song has too little melody, C major when that fails too).
pub fn harmony_key(chosen: Option<Scale>, corrected: Option<Scale>, melody: &PitchTrack, take: Option<&PitchTrack>, key_shift: i32) -> Scale {
    if let Some(key) = chosen {
        return key.shifted(key_shift);
    }
    if let Some(key) = corrected {
        return key;
    }
    ams_tune::estimate_scale(melody)
        .map(|(s, _)| s.shifted(key_shift))
        .or_else(|| take.and_then(ams_tune::estimate_scale).map(|(s, _)| s))
        .unwrap_or(Scale { root: 0, kind: ScaleKind::Major })
}

/// A stored asset as mono samples, with its rate.
pub fn read_mono(dir: &ProjectDir, asset: &Asset) -> Result<(Vec<f32>, u32)> {
    let audio = ams_media::decode_all(&dir.asset_path(asset))?;
    let mono = audio.samples.chunks_exact(audio.channels.max(1)).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect();
    Ok((mono, audio.sample_rate))
}

/// Mono to stereo with the renderer's constant-power pan.
fn pan_mono(mono: &[f32], pan: f32) -> Vec<f32> {
    let theta = (pan.clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
    let (l, r) = (theta.cos(), theta.sin());
    mono.iter().flat_map(|s| [s * l, s * r]).collect()
}

/// Delete the stored voices of `take` whose lead is no longer in the
/// project (a corrected take replaced by a newer correction): they can
/// never be used again. Voices made from a lead that is still there stay,
/// for going back to it.
fn forget_orphans(dir: &mut ProjectDir, take: &StoredTake) {
    let gone: Vec<Asset> = dir
        .project
        .assets
        .iter()
        .filter(|a| {
            a.derived.as_ref().is_some_and(|d| d.from == take.asset.id && d.process == PROCESS && d.params["lead"].as_str().map_or(true, |lead| dir.project.asset(lead).is_none()))
        })
        .cloned()
        .collect();
    for asset in &gone {
        let _ = std::fs::remove_file(dir.asset_path(asset));
    }
    dir.project.assets.retain(|a| !gone.iter().any(|g| g.id == a.id));
}

/// The backing voice `which` made from `lead` (the take or its corrected
/// version, frame for frame), stored with the project as a derived asset of
/// the take: the same request again reuses it. Making a new one deletes the
/// earlier one of the same kind.
pub fn voice_asset(dir: &mut ProjectDir, take: &StoredTake, lead: &Asset, which: Voice, key: Scale) -> Result<Asset> {
    // The method names how the voice is made: a change to that gives a
    // new name, so voices made the old way are made again (version 2: notes
    // outside the key get a real third or fifth; 3: the correction's own
    // sound, engine 8, which these voices are made with too).
    let params = match which {
        Voice::Harmony(_) => serde_json::json!({ "lead": lead.id, "root": key.root, "kind": key.kind.key(), "method": "psola-harmony-3" }),
        Voice::Double => serde_json::json!({ "lead": lead.id, "method": "adt-1" }),
    };
    let derivation = Derivation {
        from: take.asset.id.clone(),
        process: PROCESS.into(),
        output: which.output().into(),
        model: String::new(),
        model_sha256: String::new(),
        params,
    };
    // (One whose file has gone missing is made again, and replaced.)
    if let Some(asset) = dir.find_derived(&derivation).filter(|a| dir.asset_path(a).exists()).cloned() {
        return Ok(asset);
    }
    let (samples, rate) = read_mono(dir, lead)?;
    let made = match which {
        Voice::Harmony(interval) => ams_tune::harmony::harmony(&samples, rate, key, interval)?,
        Voice::Double => ams_tune::harmony::double(&samples, rate)?,
    };
    let file = dir.root.join(format!("{}-{}.wav", which.output(), ams_project::now_ms()));
    ams_media::write_wav(&file, &AudioBuffer { sample_rate: rate, channels: 1, samples: made }, BitDepth::F32, false)?;
    let stored = dir.add_derived(&file, derivation);
    let _ = std::fs::remove_file(&file);
    let asset = stored?.asset;
    let old: Vec<Asset> = dir
        .project
        .assets
        .iter()
        .filter(|a| a.id != asset.id && a.derived.as_ref().is_some_and(|d| d.from == take.asset.id && d.process == PROCESS && d.output == which.output()))
        .cloned()
        .collect();
    for gone in &old {
        let _ = std::fs::remove_file(dir.asset_path(gone));
    }
    dir.project.assets.retain(|a| !old.iter().any(|g| g.id == a.id));
    Ok(asset)
}

/// Put the backing voices with the lead. `voice` is the lead from
/// [`crate::session::vocal_chain`] when the chain is on (`None` when it is
/// off: the corrected take, or the take, is then panned as the mix would).
/// Returns the voice to mix in its place (see
/// [`crate::session::mix_take_with`]) and the mix settings to use with it:
/// the vocal trim is moved so that the lead gets exactly the level it would
/// get alone. With no backing voice asked for, both come back unchanged.
/// Either way, stored voices whose lead is gone are deleted.
#[allow(clippy::too_many_arguments)]
pub fn with_voices(
    dir: &mut ProjectDir,
    parts: &SongParts,
    take: &StoredTake,
    tuned: Option<&Asset>,
    voice: Option<AudioBuffer>,
    chain: &ChainSettings,
    mut mix: MixSettings,
    voices: &BackingVoices,
    key: Scale,
) -> Result<(Option<AudioBuffer>, MixSettings)> {
    forget_orphans(dir, take);
    if !voices.any() {
        return Ok((voice, mix));
    }
    let lead = tuned.unwrap_or(&take.asset).clone();
    // The lead as the mix plays it; the loudness the mix would set its level
    // from; and its loudness as heard, which the voices are set against.
    let (lead_audio, lead_lufs, heard) = match voice {
        Some(audio) => {
            let lufs = ams_render::measure(&audio)?.0;
            (audio, lufs, lufs)
        }
        None => {
            let (mono, rate) = read_mono(dir, &lead)?;
            let audio = AudioBuffer { sample_rate: rate, channels: 2, samples: pan_mono(&mono, mix.vocal_pan) };
            let heard = ams_render::measure(&audio)?.0;
            (audio, dir.stats(&take.asset)?.0.integrated_lufs, heard)
        }
    };
    let rate = lead_audio.sample_rate;
    let mut bus = lead_audio.samples;
    let wanted = voices.harmony.map(|(interval, m)| (Voice::Harmony(interval), m)).into_iter().chain(voices.double.map(|m| (Voice::Double, m)));
    for (which, how) in wanted {
        let asset = voice_asset(dir, take, &lead, which, key)?;
        let (mono, voice_rate) = read_mono(dir, &asset)?;
        if voice_rate != rate {
            return Err(Error::Invalid(format!("backing voice at {voice_rate} Hz, lead at {rate} Hz")));
        }
        let samples = if chain.any() { ams_dsp::fx::process_vocal(&mono, rate, chain, how.pan).0 } else { pan_mono(&mono, how.pan) };
        drop(mono);
        let audio = AudioBuffer { sample_rate: rate, channels: 2, samples };
        let gain = match (heard, ams_render::measure(&audio)?.0) {
            (Some(lead), Some(own)) => db_to_lin((lead - own) as f32 + how.level_db),
            _ => db_to_lin(how.level_db),
        };
        if bus.len() < audio.samples.len() {
            bus.resize(audio.samples.len(), 0.0);
        }
        for (b, s) in bus.iter_mut().zip(&audio.samples) {
            *b += s * gain;
        }
    }
    let combined = AudioBuffer { sample_rate: rate, channels: 2, samples: bus };
    // The automatic level as mix_take_with works it out, for the lead
    // alone and for the lead with its voices: the trim makes up the
    // difference.
    let backing = dir.stats(&parts.accompaniment)?.0.integrated_lufs;
    let automatic = |voice: Option<f64>| match (backing, voice) {
        (Some(b), Some(v)) => ((b - v) as f32).clamp(-24.0, 24.0),
        _ => 0.0,
    };
    mix.vocal_trim_db += automatic(lead_lufs) - automatic(ams_render::measure(&combined)?.0);
    Ok((Some(combined), mix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_dsp::pitch::HOP_SECS;

    #[test]
    fn the_harmony_key_is_the_chosen_one_or_the_melodys_moved_with_the_singer() {
        // A melody in D major, tonic-heavy.
        let mut midi = Vec::new();
        for n in [62, 64, 66, 67, 69, 71, 73, 74, 69, 66, 62, 62, 69, 74, 66, 64, 62] {
            midi.extend(std::iter::repeat(n as f32).take(40));
            midi.extend(std::iter::repeat(0.0).take(5));
        }
        let len = midi.len();
        let melody = PitchTrack { hop_secs: HOP_SECS, offset_secs: 0.0, midi, confidence: vec![1.0; len] };
        assert_eq!(harmony_key(None, None, &melody, None, 0), Scale { root: 2, kind: ScaleKind::Major });
        assert_eq!(harmony_key(None, None, &melody, None, -2), Scale { root: 0, kind: ScaleKind::Major }, "sung two semitones down");
        let chosen = Scale { root: 9, kind: ScaleKind::Minor };
        assert_eq!(harmony_key(Some(chosen), None, &melody, None, 3), Scale { root: 0, kind: ScaleKind::Minor });
        // Where the correction put the voice counts more, not more than the
        // singer's choice; it is in the key that was sung already.
        let corrected = Scale { root: 8, kind: ScaleKind::Major };
        assert_eq!(harmony_key(None, Some(corrected), &melody, Some(&melody), 3), corrected);
        assert_eq!(harmony_key(Some(chosen), Some(corrected), &melody, None, 3), Scale { root: 0, kind: ScaleKind::Minor });
        // No melody to go by: the take's own notes, else C major.
        let none = PitchTrack { hop_secs: HOP_SECS, offset_secs: 0.0, midi: vec![0.0; 10], confidence: vec![0.0; 10] };
        assert_eq!(harmony_key(None, None, &none, Some(&melody), 5), Scale { root: 2, kind: ScaleKind::Major }, "the take is already in the key it was sung in");
        assert_eq!(harmony_key(None, None, &none, None, 5), Scale { root: 0, kind: ScaleKind::Major });
    }

    #[test]
    fn panning_matches_the_renderer() {
        let centre = pan_mono(&[1.0], 0.0);
        assert!((centre[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6 && (centre[1] - centre[0]).abs() < 1e-6);
        assert!(pan_mono(&[1.0], -1.0)[1].abs() < 1e-6);
        let voices = BackingVoices::default();
        assert!(!voices.any());
        assert!(BackingVoices { double: Some(VoiceMix { level_db: -8.0, pan: 0.3 }), ..voices }.any());
    }

    #[test]
    fn a_harmony_made_with_the_older_sound_is_made_again() {
        let root = tempfile::tempdir().unwrap();
        let rate = 16_000;
        let mut dir = ProjectDir::create(root.path(), "voices", rate).unwrap();
        let mut phase = 0.0f32;
        let sung: Vec<f32> = (0..2 * rate)
            .map(|_| {
                phase += std::f32::consts::TAU * 220.0 / rate as f32;
                (1..=6).map(|h| (phase * h as f32).sin() * 0.2 / h as f32).sum()
            })
            .collect();
        let take = crate::session::store_take(&mut dir, &sung, rate, 0.0, 0.0).unwrap();
        let (which, key) = (Voice::Harmony(Interval::ThirdAbove), Scale { root: 9, kind: ScaleKind::Major });
        // As the version before stored it.
        let file = root.path().join("older.wav");
        ams_media::write_wav(&file, &AudioBuffer { sample_rate: rate, channels: 1, samples: vec![0.1; 2 * rate as usize] }, BitDepth::F32, false).unwrap();
        let params = serde_json::json!({ "lead": take.asset.id, "root": key.root, "kind": key.kind.key(), "method": "psola-harmony-2" });
        let older = Derivation { from: take.asset.id.clone(), process: PROCESS.into(), output: which.output().into(), model: String::new(), model_sha256: String::new(), params };
        let older = dir.add_derived(&file, older).unwrap().asset;

        let made = voice_asset(&mut dir, &take, &take.asset, which, key).unwrap();
        assert_ne!(made.id, older.id);
        assert!(!dir.asset_path(&older).exists() && dir.project.asset(&older.id).is_none(), "the older one is gone");
        assert_eq!(voice_asset(&mut dir, &take, &take.asset, which, key).unwrap().id, made.id, "the new one is used again");
    }
}
