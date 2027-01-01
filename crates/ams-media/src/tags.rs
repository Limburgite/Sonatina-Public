//! What a player shows for an exported file: title, artist, lyrics and a
//! comment, written where players look for them.
//!
//! - FLAC: a VORBIS_COMMENT block (TITLE, ARTIST, LYRICS, COMMENT).
//! - MP3, and WAV in an `id3 ` chunk: an ID3v2.3 tag in UTF-16 with TIT2,
//!   TPE1, USLT and COMM. FFmpeg's MP3 muxer cannot write USLT (it turns
//!   lyrics into a TXXX frame that players do not read as lyrics), so MP3
//!   is encoded without a tag and this one is put in front.
//! - M4A: FFmpeg writes ©nam, ©ART, ©lyr and ©cmt from an FFMETADATA file
//!   (a file rather than arguments, so long lyrics never meet the command
//!   line's length limit).

use ams_core::{Error, Result};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    /// Plain text, or LRC with time marks.
    pub lyrics: Option<String>,
    pub comment: Option<String>,
}

impl Tags {
    pub fn is_empty(&self) -> bool {
        self.fields().is_empty()
    }

    /// The non-empty fields as (Vorbis name, value).
    fn fields(&self) -> Vec<(&'static str, &str)> {
        [("TITLE", &self.title), ("ARTIST", &self.artist), ("LYRICS", &self.lyrics), ("COMMENT", &self.comment)]
            .into_iter()
            .filter_map(|(name, value)| value.as_deref().filter(|v| !v.trim().is_empty()).map(|v| (name, v)))
            .collect()
    }
}

fn syncsafe(n: usize) -> [u8; 4] {
    [((n >> 21) & 0x7F) as u8, ((n >> 14) & 0x7F) as u8, ((n >> 7) & 0x7F) as u8, (n & 0x7F) as u8]
}

/// UTF-16LE with a byte-order mark, as ID3v2.3 encoding 1 wants it.
fn utf16(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn frame(out: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(body);
}

/// An ID3v2.3 tag, or nothing when there is nothing to say.
pub fn id3v2(tags: &Tags) -> Vec<u8> {
    let mut frames = Vec::new();
    for (name, value) in tags.fields() {
        match name {
            "TITLE" | "ARTIST" => {
                let mut body = vec![1];
                body.extend(utf16(value));
                frame(&mut frames, if name == "TITLE" { b"TIT2" } else { b"TPE1" }, &body);
            }
            _ => {
                // USLT and COMM: encoding, language, empty description, text.
                // The language is "XXX", ID3's "not known": Windows' own MP3
                // property handler shows USLT lyrics only with that one
                // (tried: "und", "eng", "chi" and "zho" are all ignored).
                let mut body = vec![1];
                body.extend_from_slice(b"XXX");
                body.extend(utf16(""));
                body.extend_from_slice(&[0, 0]);
                body.extend(utf16(value));
                frame(&mut frames, if name == "LYRICS" { b"USLT" } else { b"COMM" }, &body);
            }
        }
    }
    if frames.is_empty() {
        return Vec::new();
    }
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend_from_slice(&syncsafe(frames.len()));
    tag.extend(frames);
    tag
}

/// The length of an ID3v2 tag at the start of `bytes`, footer included.
fn leading_id3(bytes: &[u8]) -> usize {
    if bytes.len() < 10 || &bytes[..3] != b"ID3" {
        return 0;
    }
    let size = bytes[6..10].iter().fold(0usize, |n, b| (n << 7) | (*b & 0x7F) as usize);
    let footer = if bytes[5] & 0x10 != 0 { 10 } else { 0 };
    (10 + size + footer).min(bytes.len())
}

/// Put `tags` in front of an MP3, replacing any ID3v2 tag already there.
pub fn add_to_mp3(path: &Path, tags: &Tags) -> Result<()> {
    let tag = id3v2(tags);
    if tag.is_empty() {
        return Ok(());
    }
    let bytes = std::fs::read(path)?;
    let audio = &bytes[leading_id3(&bytes)..];
    let mut out = Vec::with_capacity(tag.len() + audio.len());
    out.extend(tag);
    out.extend_from_slice(audio);
    std::fs::write(path, out)?;
    Ok(())
}

/// Append `tags` to a WAV file as an `id3 ` chunk and fix the RIFF size.
pub fn add_to_wav(path: &Path, tags: &Tags) -> Result<()> {
    let tag = id3v2(tags);
    if tag.is_empty() {
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    let mut head = [0u8; 12];
    file.read_exact(&mut head)?;
    if &head[..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err(Error::Invalid(format!("{}: not a RIFF/WAVE file", path.display())));
    }
    let end = file.seek(SeekFrom::End(0))?;
    // Chunks start on even offsets.
    if end % 2 == 1 {
        file.write_all(&[0])?;
    }
    file.write_all(b"id3 ")?;
    file.write_all(&(tag.len() as u32).to_le_bytes())?;
    file.write_all(&tag)?;
    if tag.len() % 2 == 1 {
        file.write_all(&[0])?;
    }
    let riff = file.seek(SeekFrom::End(0))? - 8;
    let riff = u32::try_from(riff).map_err(|_| Error::Invalid("WAV file over 4 GB".into()))?;
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&riff.to_le_bytes())?;
    Ok(())
}

/// Insert a VORBIS_COMMENT block into a FLAC stream held in memory, right
/// after STREAMINFO, moving the "last block" flag as needed.
pub fn add_to_flac_bytes(bytes: &mut Vec<u8>, tags: &Tags) -> Result<()> {
    let fields = tags.fields();
    if fields.is_empty() {
        return Ok(());
    }
    if bytes.len() < 8 || &bytes[..4] != b"fLaC" {
        return Err(Error::Invalid("not a FLAC stream".into()));
    }
    let mut body = Vec::new();
    let vendor = b"Sonatina";
    body.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    body.extend_from_slice(vendor);
    body.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for (name, value) in fields {
        let entry = format!("{name}={value}");
        body.extend_from_slice(&(entry.len() as u32).to_le_bytes());
        body.extend_from_slice(entry.as_bytes());
    }
    if body.len() >= 1 << 24 {
        return Err(Error::Invalid("tags too long for a FLAC metadata block".into()));
    }
    // STREAMINFO is always the first block.
    let first = bytes[4];
    let info_len = u32::from_be_bytes([0, bytes[5], bytes[6], bytes[7]]) as usize;
    let was_last = first & 0x80 != 0;
    bytes[4] = first & 0x7F;
    let mut block = vec![if was_last { 0x84 } else { 0x04 }];
    block.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    block.extend(body);
    let at = 8 + info_len;
    bytes.splice(at..at, block);
    Ok(())
}

/// FFmpeg's FFMETADATA file for `tags`: ©nam, ©ART, ©lyr and ©cmt in M4A.
pub fn ffmetadata(tags: &Tags) -> String {
    let mut out = String::from(";FFMETADATA1\n");
    for (name, value) in tags.fields() {
        let key = match name {
            "TITLE" => "title",
            "ARTIST" => "artist",
            "LYRICS" => "lyrics",
            _ => "comment",
        };
        out.push_str(key);
        out.push('=');
        for c in value.chars() {
            if matches!(c, '=' | ';' | '#' | '\\' | '\n') {
                out.push('\\');
            }
            if c != '\r' {
                out.push(c);
            }
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tags {
        Tags {
            title: Some("夜航小调".into()),
            artist: None,
            lyrics: Some("[ti:夜航小调]\n[00:01.00]第一句\n[00:03.50]第二句".into()),
            comment: Some("AI".into()),
        }
    }

    /// Read back the frames of an ID3v2.3 tag: (id, text) for text frames,
    /// (id, text) after language and description for USLT / COMM.
    fn read_id3(tag: &[u8]) -> Vec<(String, String)> {
        assert_eq!(&tag[..5], b"ID3\x03\x00");
        let size = leading_id3(tag);
        assert_eq!(size, tag.len());
        let text = |b: &[u8]| -> String {
            assert_eq!(&b[..2], &[0xFF, 0xFE]);
            String::from_utf16(&b[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap()
        };
        let mut i = 10;
        let mut out = Vec::new();
        while i < size {
            let id = String::from_utf8(tag[i..i + 4].to_vec()).unwrap();
            let n = u32::from_be_bytes(tag[i + 4..i + 8].try_into().unwrap()) as usize;
            let body = &tag[i + 10..i + 10 + n];
            assert_eq!(body[0], 1);
            let value = if id == "USLT" || id == "COMM" {
                assert_eq!(&body[1..4], b"XXX");
                assert_eq!(&body[4..8], &[0xFF, 0xFE, 0, 0]);
                text(&body[8..])
            } else {
                text(&body[1..])
            };
            out.push((id, value));
            i += 10 + n;
        }
        out
    }

    #[test]
    fn id3_carries_title_lyrics_and_comment() {
        let frames = read_id3(&id3v2(&sample()));
        assert_eq!(frames, vec![("TIT2".into(), "夜航小调".into()), ("USLT".into(), sample().lyrics.unwrap()), ("COMM".into(), "AI".into())]);
        assert!(id3v2(&Tags::default()).is_empty());
        assert!(id3v2(&Tags { title: Some("  ".into()), ..Default::default() }).is_empty());
    }

    #[test]
    fn mp3_tag_replaces_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.mp3");
        let old = id3v2(&Tags { title: Some("old".into()), ..Default::default() });
        let audio = [0xFF, 0xFB, 0x90, 0x00, 1, 2, 3];
        std::fs::write(&path, [old.as_slice(), &audio].concat()).unwrap();
        add_to_mp3(&path, &sample()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let n = leading_id3(&bytes);
        assert_eq!(&bytes[n..], &audio);
        assert_eq!(read_id3(&bytes[..n])[0].1, "夜航小调");
    }

    #[test]
    fn wav_gets_an_id3_chunk_and_still_decodes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.wav");
        let buf = ams_core::AudioBuffer { sample_rate: 48000, channels: 2, samples: vec![0.25; 4801 * 2] };
        crate::write_wav(&path, &buf, crate::BitDepth::I24, false).unwrap();
        add_to_wav(&path, &sample()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize, bytes.len() - 8);
        let at = bytes.windows(4).rposition(|w| w == b"id3 ").unwrap();
        let n = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        assert_eq!(read_id3(&bytes[at + 8..at + 8 + n])[1].1, sample().lyrics.unwrap());
        let back = crate::decode_all(&path).unwrap();
        assert_eq!(back.frames(), 4801);
    }

    #[test]
    fn flac_gets_a_vorbis_comment_and_still_decodes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.flac");
        let buf = ams_core::AudioBuffer { sample_rate: 48000, channels: 2, samples: (0..9600).map(|i| ((i as f32) * 0.01).sin() * 0.5).collect() };
        crate::encode::write_flac_tagged(&path, &buf, crate::BitDepth::I24, false, &sample()).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        // STREAMINFO, then the comment block flagged last.
        assert_eq!(bytes[4] & 0x7F, 0);
        let at = 8 + 34;
        assert_eq!(bytes[at], 0x84);
        let text = String::from_utf8_lossy(&bytes[at..at + 400]).into_owned();
        assert!(text.contains("TITLE=夜航小调") && text.contains("LYRICS=[ti:夜航小调]\n[00:01.00]第一句") && text.contains("COMMENT=AI"));
        let back = crate::decode_all(&path).unwrap();
        assert_eq!(back.frames(), 4800);
    }

    #[test]
    fn ffmetadata_escapes_what_it_must() {
        let tags = Tags { title: Some("a=b;c#d\\e".into()), lyrics: Some("one\r\ntwo".into()), ..Default::default() };
        assert_eq!(ffmetadata(&tags), ";FFMETADATA1\ntitle=a\\=b\\;c\\#d\\\\e\nlyrics=one\\\ntwo\n");
    }
}
