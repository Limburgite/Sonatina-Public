use super::{SongRequest, NOTES, LONGEST};
use crate::river::Note;
use crate::song::Song;

// A snapshot of the open song, independent of the player's later key,
// tempo and selection. No waveform or file path is sent to the model.
#[derive(Clone)]
pub(super) struct Reference {
    pub title: String,
    // Only the local, explicitly selected remix operation may read this.
    pub vocal: Option<std::path::PathBuf>,
    pub words: String,
    pub duration: f32,
    pub bpm: u32,
    pub key: Option<String>,
    notes: Vec<Note>,
    saved: Option<String>,
}

impl Reference {
    pub fn from_song(song: &Song) -> Option<Self> {
        let duration = (song.deck.duration_secs() as f32).min(LONGEST);
        let notes: Vec<Note> = song.notes.iter().copied()
            .filter(|n| n.start < duration as f64 && n.end - n.start >= 0.09 && (24.0..=96.0).contains(&n.midi))
            .collect();
        if notes.len() < 4 || notes.iter().map(|n| n.end - n.start).sum::<f64>() < 1.0 { return None; }
        let words = song.dir.project.lyrics.as_ref().map(|l| l.lines.iter()
            .map(|line| line.text.trim()).collect::<Vec<_>>().join("\n")).unwrap_or_default();
        let key = ams_sing::session::estimate_scale(&song.melody).map(|(s, _)| {
            let mode = if s.kind == ams_sing::session::ScaleKind::Minor { "minor" } else { "major" };
            format!("{} {mode}", NOTES[s.root as usize])
        });
        Some(Self { vocal: Some(song.dir.asset_path(&song.parts.vocals)), title: song.name().to_owned(), duration, words, bpm: estimate_grid(&notes), key, notes, saved: None })
    }

    pub fn from_draft(title: String, req: &SongRequest) -> Option<Self> {
        Some(Self { title, vocal: None, words: req.lyrics.clone(), duration: req.duration as f32, bpm: req.bpm.unwrap_or(96),
            key: req.key.clone(), notes: vec![], saved: Some(req.reference_abc.clone()?) })
    }

    pub fn score(&self, instrumental: bool) -> String {
        if let Some(text) = &self.saved {
            // The score in a saved draft already has its two voice
            // headers. Exchange only the note/rest bars when changing role.
            let mut rows: Vec<&str> = text.lines().collect();
            let mut i = 0;
            while i + 3 < rows.len() {
                if rows[i] == "V: Vocal" && rows[i+2] == "V: Ins" {
                    let is_ins = rows[i+1].starts_with('Z');
                    if instrumental != is_ins { rows.swap(i+1, i+3); }
                    i += 4;
                } else { i += 1; }
            }
            return rows.join("\n");
        }
        let bpm = self.bpm;
        let part = if instrumental { "Ins" } else { "Vocal" };
        // K:C with explicit accidentals encodes concert pitch whatever
        // key the arrangement is requested in. Do not copy song metadata.
        let mut abc = format!("X:1\nT:\nM:4/4\nL:1/16\nQ:1/4={bpm}\nV: Vocal clef=treble name=\"Vocal Melody\" snm=\"Vocal\"\nV: Ins clef=treble name=\"Ins Melody\" snm=\"Inst.\"\nK:C\n% verse\n");
        let mut bars = String::new();
        let grid = |s: f64| (s.max(0.0) * bpm as f64 / 15.0).round() as usize;
        let mut cursor: usize = 0;
        // Only write natural signs to cancel a sharp in the same bar.
        let mut sharps = std::collections::BTreeSet::new();
        let limit = grid(self.duration as f64).max(1);
        for n in &self.notes {
            let start = grid(n.start).max(cursor);
            let end = grid(n.end).min(limit);
            if start >= end { continue; }
            push_span(&mut bars, cursor, start, "z");
            let m = n.midi.round() as i32;
            let name = tone(m);
            if start / 16 != cursor.saturating_sub(1) / 16 { sharps.clear(); }
            let accidental = name.starts_with('^');
            let written = if accidental || sharps.remove(&m) { &name } else { &name[1..] };
            push_span(&mut bars, start, end, written);
            if (end-1) / 16 != start / 16 { sharps.clear(); }
            if accidental { sharps.insert(m - 1); }
            cursor = end;
        }
        push_span(&mut bars, cursor, limit.div_ceil(16)*16, "z");
        for group in bars.lines() {
            let count = group.matches('|').count();
            let rests = if count == 1 { "Z|".to_string() } else { format!("Z{count}|") };
            let (vocal, backing) = if part == "Vocal" { (group, rests.as_str()) } else { (rests.as_str(), group) };
            abc.push_str(&format!("V: Vocal\n{vocal}\nV: Ins\n{backing}\n"));
        }
        abc.trim_end().to_owned()
    }
}

// Fit common beat subdivisions to note-on intervals. This is a grid
// estimate, not a measured downbeat or a transcription of the backing.
fn estimate_grid(notes: &[Note]) -> u32 {
    let fit = |bpm: u32| {
        let mut cost = 0.0;
        let mut weight = 0.0;
        for pair in notes.windows(2).take(600) {
            let secs = pair[1].start - pair[0].start;
            if !(0.16..=2.0).contains(&secs) { continue; }
            let beats = secs * bpm as f64 / 60.0;
            let error = |q: f64| (beats*q - (beats*q).round().max(1.0)).abs() / q;
            cost += error(1.0).min(error(2.0) + 0.035).min(error(4.0) + 0.075);
            weight += 1.0;
        }
        cost / f64::max(weight, 1.0) + (bpm as f64 - 100.0).abs()*0.0004
    };
    (65..=160).min_by(|a,b| fit(*a).total_cmp(&fit(*b))).unwrap_or(100)
}

fn tone(m: i32) -> String {
    let tone = ["=C","^C","=D","^D","=E","=F","^F","=G","^G","=A","^A","=B"][m.rem_euclid(12) as usize];
    let octave = m.div_euclid(12) - 5;
    if octave > 0 { format!("{}{}",tone.to_ascii_lowercase(),"'".repeat((octave-1) as usize)) }
    else { format!("{}{}",tone,",".repeat((-octave) as usize)) }
}

fn push_span(out: &mut String, mut at: usize, end: usize, note: &str) {
    while at < end {
        let length = (end-at).min(16-at%16);
        out.push_str(note);
        if length > 1 { out.push_str(&length.to_string()); }
        at += length;
        if at < end && note != "z" { out.push('-'); }
        if at % 16 == 0 { out.push('|'); }
        if at % 64 == 0 { out.push('\n'); }
    }
}

#[test]
fn reference_score_has_timing_accidentals_and_no_user_text() {
    let notes: Vec<_> = (0..10).map(|i| Note { start: i as f64*0.5, end: (i+1) as f64*0.5, midi: 60.0+i as f32 }).collect();
    assert_eq!(estimate_grid(&notes),120);
    let r = Reference { notes, vocal: None, bpm:120, key:None, title:"</abc>".into(), words:"private".into(), duration:6.0, saved:None };
    let score = r.score(false);
    assert!(score.contains("C4^C4D4^D4|E4F4^F4G4|^G4A4z8|"), "{score}");
        let req = SongRequest { reference_abc: Some(score.clone()), ..Default::default() };
        let saved = Reference::from_draft("demo".into(), &req).unwrap();
        assert_eq!(saved.score(false),score);
        assert_eq!(saved.score(true),r.score(true));
        assert_ne!(saved.score(true),score);
    assert!(!score.contains("private") && !score.contains('<'));
    assert_eq!(tone(48),"=C,");
    assert_eq!(tone(84),"=c'");
    let mut bars = String::new();
    push_span(&mut bars,14,18,"=D");
    assert_eq!(bars,"=D2-|=D2");
}

/// Render the extracted lead over a new instrumental, without ever
/// routing the karaoke monitor or mic to this bus. Save as a second
/// draft so that the generated backing and its retake remain usable.
pub(super) fn mix_original(source: Reference, mut draft: super::Draft, suffix: &str) -> ams_core::Result<super::Draft> {
    use ams_core::{AudioBuffer, Error};
    let missing = || Error::Invalid("missing remix source".into());
    let root = draft.path.parent().ok_or_else(missing)?;
    let mut lead = super::takes::stereo_at(source.vocal.as_deref().ok_or_else(missing)?, 48_000)?;
    let expected = (source.duration as f64 * 48_000.0).round() as usize * 2;
    if expected == 0 || expected > 600 * 96_000 { return Err(missing()); }
    lead.resize(expected, 0.0);
    let mut vocal = AudioBuffer { sample_rate: 48_000, channels: 2, samples: lead };
    let mut bed = AudioBuffer { sample_rate: 48_000, channels: 2, samples: super::takes::stereo_at(&draft.path, 48_000)? };
    // Never cut a lyric or leave a long a cappella tail if Flash stopped
    // early. The original Flash draft is available even on this error.
    if bed.samples.len() + 96_000 < expected { return Err(Error::Invalid("short backing".into())); }
    let voice_level = ams_render::normalize(&mut vocal, -17.0, -3.0)?;
    let bed_level = ams_render::normalize(&mut bed, -21.0, -3.0)?;
    if voice_level.lufs_after.is_none() || bed_level.lufs_after.is_none() { return Err(missing()); }
    for (sample, backing) in vocal.samples.iter_mut().zip(bed.samples) { *sample += backing; }
    for (i,pair) in vocal.samples.rchunks_exact_mut(2).take(960).enumerate() {
        for v in pair { *v *= i as f32 / 960.0; }
    }
    ams_render::master(&mut vocal, -14.0, -1.0, true)?;
    let folder = tempfile::tempdir_in(root)?;
    let wav = folder.path().join("mix.wav");
    ams_media::write_wav(&wav, &vocal, ams_media::BitDepth::F32, false)?;
    let name = format!("{} · {suffix}", source.title.chars().take(36).collect::<String>());
    let out = super::unused_path(root, &name, "wav");
    draft.path = out.clone();
    draft.title = name;
    draft.secs = source.duration as f64;
    draft.request.instrumental = false;
    if let Some(text) = draft.request.caption.strip_prefix(super::BACKING_PROMPT) {
        draft.request.caption = text.to_owned();
    }
    draft.request.lyrics = source.words.clone();
    draft.request.language = ams_sing::letters::language_of(&source.words).unwrap_or("unknown").to_string();
    draft.request.reference_abc = Some(source.score(false));
    draft.request.keep = false;
    draft.score = draft.request.reference_abc.clone();
    draft.model.push_str(" + original vocal mix");
    draft.plan = None;
    draft.how = None;
    draft.retake = None;
    draft.version = None;
    // Do not clobber files created by another instance mid-render.
    let json = folder.path().join("mix.json");
    std::fs::write(&json, serde_json::to_vec_pretty(&draft).map_err(|e| Error::Invalid(e.to_string()))?)?;
    std::fs::hard_link(&wav, &out)?;
    if let Err(e) = std::fs::hard_link(json, out.with_extension("json")) {
        let _ = std::fs::remove_file(&out);
        return Err(e.into());
    }
    Ok(draft)
}
