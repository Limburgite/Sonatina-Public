//! The sung melody as a MIDI file (see [`ams_sing::midi`]): the notes of
//! the corrected take (of the take itself with correction off), the
//! original melody as a second track if wanted, the lyrics by line, and
//! the tempo when the song was written in Sonatina.

use super::Song;
use crate::lang::tr;
use crate::river;
use ams_core::{Error, Result};
use ams_project::{Asset, ProjectDir};
use ams_sing::midi::{line_lyrics, notes_with_levels, MidiPart, MidiSong};
use ams_sing::voices::read_mono;
use std::path::Path;

/// What a MIDI export wrote, for telling the user.
pub struct MidiExport {
    /// Notes of the sung melody.
    pub notes: usize,
    /// Lines of lyrics written.
    pub lyric_lines: usize,
}

/// The tempo and metre a song written in Sonatina was written with: from
/// its draft, when the song was imported from the draft's file (the same
/// name and, as far as known, the same length). Nothing for other songs:
/// estimating a tempo from audio is too often off by half or double to be
/// trusted for bar lines.
pub fn written_tempo(source: &Asset, library: &Path) -> (Option<u32>, Option<(u8, u8)>) {
    let Some(stem) = Path::new(&source.original_name).file_stem() else { return (None, None) };
    // (Not `with_extension`: a title may have a dot in it, "Mr. Blue".)
    let json = crate::write::drafts_folder(library).join(format!("{}.json", stem.to_string_lossy()));
    let Some(draft) = std::fs::read(&json).ok().and_then(|b| serde_json::from_slice::<crate::write::Draft>(&b).ok()) else { return (None, None) };
    let secs = source.media.declared_frames.map(|f| f as f64 / source.media.sample_rate.max(1) as f64);
    if secs.is_some_and(|s| (s - draft.secs).abs() > 1.0) {
        return (None, None);
    }
    let meter = match draft.request.time_signature.as_deref() {
        Some("2") => Some((2, 4)),
        Some("3") => Some((3, 4)),
        Some("4") => Some((4, 4)),
        Some("6") => Some((6, 8)),
        _ => None,
    };
    (draft.request.bpm.filter(|b| (20..=400).contains(b)), meter)
}

/// The original melody as notes in the key the take was sung in: the
/// notes as drawn, with runs the drawing split only because the pitch
/// drifted (back to back, the same semitone) joined again.
fn original_notes(notes: &[river::Note], key: i32) -> Vec<(f64, f64, f32)> {
    let mut out: Vec<(f64, f64, f32)> = Vec::new();
    for n in notes {
        let midi = n.midi + key as f32;
        if let Some(last) = out.last_mut() {
            if (n.start - last.1).abs() < 1e-6 && last.2.round() == midi.round() {
                last.1 = n.end;
                continue;
            }
        }
        out.push((n.start, n.end, midi));
    }
    out
}

/// Immutable inputs for a background conversion. No sample buffers are
/// loaded, measured or copied until the worker has started.
pub(super) struct MidiSource {
    dir: ProjectDir,
    start: f64,
    lead: Asset,
    tuned: bool,
    sung: Vec<(f64, f64, f32)>,
    original: Option<(Asset, Vec<(f64, f64, f32)>)>,
    source: Asset,
}

impl Song {
    /// The tempo the MIDI file gets, when the song's own is known.
    pub fn written_tempo(&self, library: &Path) -> Option<u32> {
        written_tempo(&self.parts.source, library).0
    }

    pub(super) fn midi_source(&self, with_original: bool) -> Result<MidiSource> {
        let take = self.take.as_ref().ok_or_else(|| Error::Invalid(tr("还没有演唱录音").into()))?;
        Ok(MidiSource {
            dir: ProjectDir { root: self.dir.root.clone(), project: self.dir.project.clone() },
            start: take.song_start_secs,
            lead: self.tuned.as_ref().map_or(&take.asset, |t| &t.asset).clone(),
            tuned: self.tuned.is_some(),
            sung: self.sung_notes.iter().map(|n| (n.start_secs, n.end_secs, n.placed)).collect(),
            original: with_original.then(|| (self.parts.vocals.clone(), original_notes(&self.notes, self.take_key))),
            source: self.parts.source.clone(),
        })
    }
}

impl MidiSource {
    pub(super) fn write(self, path: &Path, library: &Path) -> Result<MidiExport> {
        let (audio, rate) = read_mono(&self.dir, &self.lead)?;
        let notes = notes_with_levels(&self.sung, &audio, rate, self.start);
        drop(audio);
        let lines = self.dir.project.lyrics.as_ref().map(|l| l.lines.as_slice()).unwrap_or_default();
        let name = if self.tuned { tr("修音后的旋律") } else { tr("我唱的旋律") };
        let mut parts = vec![MidiPart { name: name.into(), lyrics: line_lyrics(lines, &notes), notes }];
        if let Some((vocals, original)) = self.original {
            let (audio, rate) = read_mono(&self.dir, &vocals)?;
            let notes = notes_with_levels(&original, &audio, rate, 0.0);
            parts.push(MidiPart { name: tr("原唱旋律").into(), lyrics: line_lyrics(lines, &notes), notes });
        }
        if parts.iter().all(|p| p.notes.is_empty()) {
            return Err(Error::Invalid(tr("录音里没有找到可以写成音符的歌声。").into()));
        }
        let (bpm, meter) = written_tempo(&self.source, library);
        let song = MidiSong { name: self.dir.project.name, bpm: bpm.map(f64::from), meter, parts };
        ams_sing::midi::write(path, &song)?;
        Ok(MidiExport { notes: song.parts[0].notes.len(), lyric_lines: song.parts[0].lyrics.len() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_core::MediaInfo;

    fn asset(name: &str, frames: Option<u64>) -> Asset {
        let json = serde_json::json!({
            "id": "x", "original_name": name, "path": "media/x.wav", "kind": "imported", "added_ms": 0,
            "media": MediaInfo { codec: "pcm".into(), sample_rate: 48_000, channels: 2, bits_per_sample: Some(24), declared_frames: frames, lossless: true },
        });
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn the_tempo_comes_from_the_draft_of_the_same_song() {
        let library = tempfile::tempdir().unwrap();
        let folder = crate::write::drafts_folder(library.path());
        std::fs::create_dir_all(&folder).unwrap();
        let draft = |bpm: Option<u32>, meter: &str| {
            serde_json::json!({
                "title": "夜航", "seed": 7, "secs": 30.0, "took": 12.0, "made": "", "model": "",
                "request": { "caption": "", "lyrics": "", "instrumental": false, "language": "zh", "duration": 30.0, "bpm": bpm, "time_signature": meter },
            })
        };
        std::fs::write(folder.join("夜航.json"), draft(Some(92), "6").to_string()).unwrap();
        assert_eq!(written_tempo(&asset("夜航.wav", Some(48_000 * 30)), library.path()), (Some(92), Some((6, 8))));
        assert_eq!(written_tempo(&asset("夜航.wav", None), library.path()), (Some(92), Some((6, 8))), "length unknown: the name decides");
        assert_eq!(written_tempo(&asset("夜航.wav", Some(48_000 * 200)), library.path()), (None, None), "another song of the same name");
        assert_eq!(written_tempo(&asset("别的歌.mp3", Some(48_000 * 30)), library.path()), (None, None));
        std::fs::write(folder.join("夜航.json"), draft(None, "4").to_string()).unwrap();
        assert_eq!(written_tempo(&asset("夜航.wav", Some(48_000 * 30)), library.path()), (None, Some((4, 4))));
        std::fs::write(folder.join("夜航.json"), "not json").unwrap();
        assert_eq!(written_tempo(&asset("夜航.wav", Some(48_000 * 30)), library.path()), (None, None));
        // A title with dots in it.
        std::fs::write(folder.join("Mr. Blue Vol. 2.json"), draft(Some(128), "4").to_string()).unwrap();
        assert_eq!(written_tempo(&asset("Mr. Blue Vol. 2.wav", Some(48_000 * 30)), library.path()), (Some(128), Some((4, 4))));
        assert_eq!(written_tempo(&asset("Mr.wav", Some(48_000 * 30)), library.path()), (None, None));
    }

    #[test]
    fn notes_split_by_drift_are_joined_and_moved_to_the_sung_key() {
        let notes = [
            river::Note { start: 1.0, end: 1.5, midi: 60.3 },
            river::Note { start: 1.5, end: 2.0, midi: 59.7 },
            river::Note { start: 2.0, end: 2.5, midi: 62.0 },
            river::Note { start: 2.6, end: 3.0, midi: 62.1 },
        ];
        assert_eq!(original_notes(&notes, 2), [(1.0, 2.0, 62.3), (2.0, 2.5, 64.0), (2.6, 3.0, 64.1)]);
        assert!(original_notes(&[], 0).is_empty());
    }
}
