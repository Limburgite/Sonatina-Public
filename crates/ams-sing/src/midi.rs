//! A melody as a Standard MIDI File (format 1), for a DAW, a notation
//! program or a vocal synthesiser: one track per melody, notes with
//! velocities from how loud each was sung, and the lyrics as lyric events.
//!
//! The notes are placed at their real times. When the song's tempo is
//! known it is written and the notes fall on its beats; otherwise the file
//! says 120 BPM and the notes still sound exactly when they were sung (the
//! bar lines just do not mean anything). Texts are UTF-8, which current
//! DAWs read; some older programs show other scripts than Latin wrongly.

use ams_core::Result;
use ams_project::LyricLine;
use std::path::Path;

/// Ticks per quarter note.
pub const TICKS_PER_QUARTER: u16 = 480;
/// Tempo written when the song's own is not known.
pub const DEFAULT_BPM: f64 = 120.0;
/// General MIDI "Voice Oohs": a player without its own idea sounds a voice.
const VOICE_PROGRAM: u8 = 53;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MidiNote {
    pub start_secs: f64,
    pub end_secs: f64,
    /// MIDI note number.
    pub key: u8,
    pub velocity: u8,
}

/// One track: a melody and, optionally, its lyrics.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MidiPart {
    pub name: String,
    pub notes: Vec<MidiNote>,
    /// (seconds, text).
    pub lyrics: Vec<(f64, String)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MidiSong {
    pub name: String,
    /// Quarter notes per minute, when known.
    pub bpm: Option<f64>,
    /// Time signature (beats, beat unit), when known.
    pub meter: Option<(u8, u8)>,
    pub parts: Vec<MidiPart>,
}

impl MidiSong {
    /// The tempo the file is written in.
    pub fn bpm(&self) -> f64 {
        self.bpm.filter(|b| b.is_finite() && (20.0..=400.0).contains(b)).unwrap_or(DEFAULT_BPM)
    }
}

/// Velocity of a note `below_db` under the loudest note of its melody (0 or
/// less). The loudest gets 120, leaving room above; every 12 dB quieter
/// halves it, the curve General MIDI players turn velocity into level with
/// (level ∝ velocity²), so the file plays back as dynamic as it was sung.
pub fn velocity(below_db: f32) -> u8 {
    if !below_db.is_finite() {
        return 1;
    }
    (120.0 * 10f32.powf(below_db.min(0.0) / 40.0)).round().clamp(1.0, 127.0) as u8
}

/// Notes from (start, end, MIDI pitch) on the song's timeline, with the
/// velocity of how loud `audio` (mono, its first sample at
/// `audio_start_secs` of the song) is during each. Pitches are rounded to
/// the nearest semitone; unpitched entries (0 or less) are left out.
pub fn notes_with_levels(notes: &[(f64, f64, f32)], audio: &[f32], rate: u32, audio_start_secs: f64) -> Vec<MidiNote> {
    let level_db = |start: f64, end: f64| -> f32 {
        let at = |secs: f64| (((secs - audio_start_secs) * rate as f64).round().max(0.0) as usize).min(audio.len());
        let span = &audio[at(start)..at(end).max(at(start))];
        if span.is_empty() {
            return f32::NEG_INFINITY;
        }
        let rms = (span.iter().map(|s| s * s).sum::<f32>() / span.len() as f32).sqrt();
        20.0 * rms.max(1e-9).log10()
    };
    let voiced: Vec<&(f64, f64, f32)> = notes.iter().filter(|n| n.2 > 0.0 && n.1 > n.0).collect();
    let levels: Vec<f32> = voiced.iter().map(|n| level_db(n.0, n.1)).collect();
    let loudest = levels.iter().copied().filter(|l| l.is_finite()).fold(f32::NEG_INFINITY, f32::max);
    voiced
        .iter()
        .zip(&levels)
        .map(|(n, level)| MidiNote {
            start_secs: n.0,
            end_secs: n.1,
            key: n.2.round().clamp(0.0, 127.0) as u8,
            velocity: if loudest.is_finite() { velocity(level - loudest) } else { 100 },
        })
        .collect()
}

/// How early a note may begin before its line's time and still be the
/// line's first (a singer coming in a little ahead), seconds.
const LINE_LEAD_SECS: f64 = 0.15;

/// One lyric event per line that has words, on the first of `notes` sung
/// in that line (from just before the line's time to just before the next
/// line's), or at the line's time when none is: programs that attach a
/// lyric to the note starting with it (notation programs, vocal
/// synthesisers) then find it on a note. Lines are all the timing the
/// lyrics have; words within a line are not placed.
pub fn line_lyrics(lines: &[LyricLine], notes: &[MidiNote]) -> Vec<(f64, String)> {
    let mut lines: Vec<&LyricLine> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    lines.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut starts: Vec<f64> = notes.iter().map(|n| n.start_secs).collect();
    starts.sort_by(f64::total_cmp);
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let from = line.start - LINE_LEAD_SECS;
            let until = lines.get(i + 1).map_or(f64::INFINITY, |next| next.start - LINE_LEAD_SECS);
            let first = starts.iter().copied().find(|s| *s >= from && *s < until);
            (first.unwrap_or(line.start).max(0.0), line.text.trim().to_string())
        })
        .collect()
}

fn vlq(mut value: u32, out: &mut Vec<u8>) {
    let mut bytes = [0u8; 5];
    let mut n = 0;
    loop {
        bytes[n] = (value & 0x7f) as u8;
        value >>= 7;
        n += 1;
        if value == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        out.push(bytes[i] | if i > 0 { 0x80 } else { 0 });
    }
}

fn meta(kind: u8, data: &[u8]) -> Vec<u8> {
    let mut event = vec![0xff, kind];
    vlq(data.len() as u32, &mut event);
    event.extend_from_slice(data);
    event
}

/// A track chunk from (tick, order at that tick, event bytes).
fn track(mut events: Vec<(u32, u8, Vec<u8>)>) -> Vec<u8> {
    events.sort_by_key(|e| (e.0, e.1));
    let mut body = Vec::new();
    let mut now = 0;
    for (tick, _, bytes) in events.iter().chain(std::iter::once(&(events.last().map_or(0, |e| e.0), 9, meta(0x2f, &[])))) {
        vlq(tick - now, &mut body);
        body.extend_from_slice(bytes);
        now = *tick;
    }
    let mut chunk = b"MTrk".to_vec();
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend(body);
    chunk
}

/// The file's bytes.
pub fn to_bytes(song: &MidiSong) -> Vec<u8> {
    let bpm = song.bpm();
    let ticks = |secs: f64| (secs.max(0.0) * bpm / 60.0 * TICKS_PER_QUARTER as f64).round().min(u32::MAX as f64 / 2.0) as u32;
    let mut file = b"MThd".to_vec();
    file.extend_from_slice(&6u32.to_be_bytes());
    file.extend_from_slice(&1u16.to_be_bytes());
    file.extend_from_slice(&(1 + song.parts.len() as u16).to_be_bytes());
    file.extend_from_slice(&TICKS_PER_QUARTER.to_be_bytes());

    // The conductor track: the song's name, tempo and metre.
    let mut conductor = vec![(0, 0, meta(0x03, song.name.as_bytes()))];
    let micros = (60_000_000.0 / bpm).round() as u32;
    conductor.push((0, 1, meta(0x51, &micros.to_be_bytes()[1..])));
    if let Some((beats, unit)) = song.meter.filter(|(b, u)| *b > 0 && u.is_power_of_two() && *u <= 32) {
        // Metronome clicks per beat (dotted quarters in 6/8, 9/8, 12/8).
        let clocks = if unit == 8 && beats % 3 == 0 { 36 } else { 96 / unit };
        conductor.push((0, 2, meta(0x58, &[beats, unit.trailing_zeros() as u8, clocks, 8])));
    }
    file.extend(track(conductor));

    for (index, part) in song.parts.iter().enumerate() {
        // Channel 10 is for drums.
        let channel = if index >= 9 { index + 1 } else { index }.min(15) as u8;
        let mut events = vec![(0, 0, meta(0x03, part.name.as_bytes())), (0, 1, vec![0xc0 | channel, VOICE_PROGRAM])];
        for (secs, text) in &part.lyrics {
            events.push((ticks(*secs), 3, meta(0x05, text.as_bytes())));
        }
        let mut notes: Vec<(u32, u32, u8, u8)> = part.notes.iter().map(|n| (ticks(n.start_secs), ticks(n.end_secs), n.key.min(127), n.velocity.clamp(1, 127))).collect();
        notes.sort_by_key(|n| n.0);
        // A note ends, at the latest, where the next one on the same key
        // begins; and lasts at least one tick.
        for i in 0..notes.len() {
            if let Some(next) = notes[i + 1..].iter().find(|n| n.2 == notes[i].2).map(|n| n.0) {
                notes[i].1 = notes[i].1.min(next);
            }
            notes[i].1 = notes[i].1.max(notes[i].0 + 1);
        }
        for (on, off, key, vel) in notes {
            // At one tick: notes end, then lyrics, then notes begin.
            events.push((on, 4, vec![0x90 | channel, key, vel]));
            events.push((off, 2, vec![0x80 | channel, key, 64]));
        }
        file.extend(track(events));
    }
    file
}

/// Write the file.
pub fn write(path: &Path, song: &MidiSong) -> Result<()> {
    std::fs::write(path, to_bytes(song))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a reader finds in one track.
    #[derive(Default, Debug)]
    struct Track {
        name: String,
        /// (key, velocity, channel, on tick, off tick).
        notes: Vec<(u8, u8, u8, u32, u32)>,
        lyrics: Vec<(u32, String)>,
        programs: Vec<(u8, u8)>,
        tempo: Option<u32>,
        meter: Option<[u8; 4]>,
        ended: bool,
    }

    /// A minimal Standard MIDI File reader, written from the specification
    /// (running status included), independent of the writer above.
    fn read(bytes: &[u8]) -> (u16, u16, Vec<Track>) {
        let be16 = |b: &[u8]| u16::from_be_bytes([b[0], b[1]]);
        let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        assert_eq!(&bytes[0..4], b"MThd");
        assert_eq!(be32(&bytes[4..8]), 6);
        let (format, count, division) = (be16(&bytes[8..10]), be16(&bytes[10..12]), be16(&bytes[12..14]));
        let mut at = 14;
        let mut tracks = Vec::new();
        for _ in 0..count {
            assert_eq!(&bytes[at..at + 4], b"MTrk");
            let len = be32(&bytes[at + 4..at + 8]) as usize;
            let body = &bytes[at + 8..at + 8 + len];
            at += 8 + len;
            let mut t = Track::default();
            let (mut i, mut tick, mut status) = (0usize, 0u32, 0u8);
            let mut open: Vec<(u8, u8, u8, u32)> = Vec::new();
            let number = |i: &mut usize| {
                let mut v = 0u32;
                loop {
                    let b = body[*i];
                    *i += 1;
                    v = (v << 7) | (b & 0x7f) as u32;
                    if b & 0x80 == 0 {
                        return v;
                    }
                }
            };
            while i < body.len() {
                tick += number(&mut i);
                if body[i] & 0x80 != 0 {
                    status = body[i];
                    i += 1;
                }
                match status {
                    0xff => {
                        let kind = body[i];
                        i += 1;
                        let n = number(&mut i) as usize;
                        let data = &body[i..i + n];
                        i += n;
                        match kind {
                            0x03 => t.name = String::from_utf8(data.to_vec()).unwrap(),
                            0x05 => t.lyrics.push((tick, String::from_utf8(data.to_vec()).unwrap())),
                            0x51 => t.tempo = Some(((data[0] as u32) << 16) | ((data[1] as u32) << 8) | data[2] as u32),
                            0x58 => t.meter = Some([data[0], data[1], data[2], data[3]]),
                            0x2f => {
                                t.ended = true;
                                assert_eq!(i, body.len(), "end of track before the end of the chunk");
                            }
                            _ => {}
                        }
                    }
                    0xf0 | 0xf7 => {
                        let n = number(&mut i) as usize;
                        i += n;
                    }
                    s => {
                        let channel = s & 0x0f;
                        match s & 0xf0 {
                            0xc0 | 0xd0 => {
                                if s & 0xf0 == 0xc0 {
                                    t.programs.push((channel, body[i]));
                                }
                                i += 1;
                            }
                            kind => {
                                let (key, vel) = (body[i], body[i + 1]);
                                i += 2;
                                if kind == 0x90 && vel > 0 {
                                    open.push((key, vel, channel, tick));
                                } else if kind == 0x80 || kind == 0x90 {
                                    let k = open.iter().position(|o| o.0 == key && o.2 == channel).expect("note off without note on");
                                    let (key, vel, channel, on) = open.remove(k);
                                    t.notes.push((key, vel, channel, on, tick));
                                }
                            }
                        }
                    }
                }
            }
            assert!(open.is_empty(), "notes left sounding");
            t.notes.sort_by_key(|n| n.3);
            tracks.push(t);
        }
        assert_eq!(at, bytes.len());
        (format, division, tracks)
    }

    fn note(start: f64, end: f64, key: u8, velocity: u8) -> MidiNote {
        MidiNote { start_secs: start, end_secs: end, key, velocity }
    }

    fn sample_song(bpm: Option<f64>) -> MidiSong {
        MidiSong {
            name: "夜航小调".into(),
            bpm,
            meter: bpm.map(|_| (3, 4)),
            parts: vec![
                MidiPart {
                    name: "修音后的旋律".into(),
                    notes: vec![note(1.0, 1.5, 60, 120), note(1.5, 2.25, 64, 60), note(2.25, 2.5, 64, 30), note(3.0, 4.0, 67, 90)],
                    lyrics: vec![(1.0, "把晚风折成一只纸船".into()), (3.0, "Hello".into())],
                },
                MidiPart { name: "原唱旋律".into(), notes: vec![note(0.98, 1.52, 60, 100), note(2.9, 4.1, 67, 100)], lyrics: vec![] },
            ],
        }
    }

    #[test]
    fn the_file_reads_back_with_its_notes_times_and_lyrics() {
        let song = sample_song(None);
        let (format, division, tracks) = read(&to_bytes(&song));
        assert_eq!((format, division, tracks.len()), (1, TICKS_PER_QUARTER, 3));
        // Tempo unknown: 120 BPM, so a second is two beats (960 ticks).
        let conductor = &tracks[0];
        assert_eq!((conductor.name.as_str(), conductor.tempo, conductor.meter), ("夜航小调", Some(500_000), None));
        let secs = |tick: u32| tick as f64 / 960.0;
        let melody = &tracks[1];
        assert_eq!(melody.name, "修音后的旋律");
        assert_eq!(melody.programs, [(0, VOICE_PROGRAM)]);
        let got: Vec<(u8, u8, u8, f64, f64)> = melody.notes.iter().map(|n| (n.0, n.1, n.2, secs(n.3), secs(n.4))).collect();
        assert_eq!(got, [(60, 120, 0, 1.0, 1.5), (64, 60, 0, 1.5, 2.25), (64, 30, 0, 2.25, 2.5), (67, 90, 0, 3.0, 4.0)]);
        assert_eq!(melody.lyrics, [(960, "把晚风折成一只纸船".to_string()), (2880, "Hello".to_string())]);
        let original = &tracks[2];
        assert_eq!((original.name.as_str(), original.notes.len(), original.notes[0].2), ("原唱旋律", 2, 1), "its own channel");
        assert!((secs(original.notes[0].3) - 0.98).abs() < 0.0011 && (secs(original.notes[1].4) - 4.1).abs() < 0.0011);
        assert!(original.lyrics.is_empty());
        assert!(tracks.iter().all(|t| t.ended));
    }

    #[test]
    fn a_known_tempo_and_metre_are_written_and_the_notes_keep_their_times() {
        let song = sample_song(Some(90.0));
        let (_, _, tracks) = read(&to_bytes(&song));
        assert_eq!(tracks[0].tempo, Some(666_667));
        assert_eq!(tracks[0].meter, Some([3, 2, 24, 8]));
        // At 90 BPM a second is 1.5 beats: 720 ticks.
        let at_tempo = |tick: u32| tick as f64 * 666_667.0 / 1e6 / TICKS_PER_QUARTER as f64;
        let starts: Vec<f64> = tracks[1].notes.iter().map(|n| at_tempo(n.3)).collect();
        for (got, want) in starts.iter().zip([1.0, 1.5, 2.25, 3.0]) {
            assert!((got - want).abs() < 0.0015, "{got} vs {want}");
        }
        // 6/8 clicks on dotted quarters.
        let compound = MidiSong { meter: Some((6, 8)), ..sample_song(Some(120.0)) };
        assert_eq!(read(&to_bytes(&compound)).2[0].meter, Some([6, 3, 36, 8]));
    }

    #[test]
    fn overlapping_or_empty_notes_still_make_a_valid_file() {
        let song = MidiSong {
            name: String::new(),
            bpm: Some(f64::NAN),
            meter: None,
            parts: vec![MidiPart { name: "x".into(), notes: vec![note(0.5, 2.0, 62, 80), note(1.0, 1.2, 62, 0), note(3.0, 3.0, 200, 90), note(-1.0, 0.2, 50, 90)], lyrics: vec![] }],
        };
        let (_, _, tracks) = read(&to_bytes(&song));
        assert_eq!(tracks[0].tempo, Some(500_000), "a tempo that is not a number is not written");
        let notes = &tracks[1].notes;
        assert_eq!(notes[0], (50, 90, 0, 0, 192), "before the song: starts at 0");
        assert_eq!(notes[1], (62, 80, 0, 480, 960), "cut where the same key sounds again");
        assert_eq!(notes[2], (62, 1, 0, 960, 1152), "velocity at least 1");
        assert_eq!(notes[3], (127, 90, 0, 2880, 2881), "at least a tick long, key in range");
        let empty = read(&to_bytes(&MidiSong::default()));
        assert_eq!(empty.2.len(), 1);
    }

    #[test]
    fn velocities_follow_how_loud_each_note_was_sung() {
        assert_eq!(velocity(0.0), 120);
        assert_eq!(velocity(-12.0), 60);
        assert_eq!(velocity(-24.0), 30);
        assert_eq!(velocity(5.0), 120);
        assert_eq!(velocity(-200.0), 1);
        // Three notes: full, 12 dB down, 6 dB down; one between two of them.
        let rate = 8_000;
        let tone = |amp: f32, secs: f64| (0..(secs * rate as f64) as usize).map(move |i| amp * (i as f32 * 0.3).sin());
        let audio: Vec<f32> = tone(0.5, 1.0).chain(tone(0.125, 1.0)).chain(tone(0.25, 1.0)).collect();
        // The audio starts two seconds into the song.
        let notes = [(2.0, 3.0, 60.2), (3.0, 4.0, 61.8), (4.0, 5.0, 64.0), (5.5, 6.0, 0.0)];
        let got = notes_with_levels(&notes, &audio, rate, 2.0);
        assert_eq!(got.iter().map(|n| (n.key, n.velocity)).collect::<Vec<_>>(), [(60, 120), (62, 60), (64, 85)]);
        // A note past the end of the recording is as quiet as can be.
        let past = notes_with_levels(&[(2.0, 3.0, 60.0), (9.0, 9.5, 62.0)], &audio, rate, 2.0);
        assert_eq!(past[1].velocity, 1);
    }

    #[test]
    fn each_line_of_lyrics_sits_on_its_first_note() {
        let line = |start: f64, text: &str| LyricLine { start, end: None, text: text.into() };
        let lines = [line(1.0, " 第一句 "), line(2.0, "  "), line(-0.5, "前奏"), line(4.0, "第二句"), line(6.0, "没唱的一句"), line(8.0, "最后一句")];
        let notes = [
            note(0.2, 0.6, 60, 90),
            // Sung a little after the line's time, and then on.
            note(1.1, 1.4, 62, 90),
            note(1.4, 1.9, 64, 90),
            // A little ahead of its line.
            note(3.9, 4.5, 65, 90),
            // The last of the second line, just before the line nobody sang.
            note(5.7, 5.8, 64, 90),
            note(8.3, 9.0, 60, 90),
        ];
        // Unsorted notes are fine; empty lines are left out.
        let mut shuffled = notes.to_vec();
        shuffled.reverse();
        let got = line_lyrics(&lines, &shuffled);
        let want = [(0.2, "前奏"), (1.1, "第一句"), (3.9, "第二句"), (6.0, "没唱的一句"), (8.3, "最后一句")];
        assert_eq!(got, want.map(|(t, s)| (t, s.to_string())));
        // No notes at all: at the lines' times, never before the song.
        assert_eq!(line_lyrics(&lines[..3], &[]), [(0.0, "前奏".to_string()), (1.0, "第一句".to_string())]);
        // In the file a line's lyric and its note share a tick.
        let song = MidiSong { name: String::new(), bpm: None, meter: None, parts: vec![MidiPart { name: "x".into(), notes: notes.to_vec(), lyrics: got }] };
        let track = &read(&to_bytes(&song)).2[1];
        for (tick, _) in &track.lyrics {
            assert!(track.notes.iter().any(|n| n.3 == *tick) || *tick == 6 * 960, "lyric at {tick} is on no note");
        }
    }
}
