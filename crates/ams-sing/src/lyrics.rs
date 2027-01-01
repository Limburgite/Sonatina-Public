//! Reading and writing timed lyrics (LRC and SRT).
//!
//! Lyric files found in the wild are frequently not UTF-8 (GBK is common for
//! Chinese LRC files), so the text encoding is detected rather than assumed.

use ams_core::{Error, Provenance, Result};
use ams_dsp::PitchTrack;
use ams_project::{LyricLine, Lyrics};
use std::path::Path;

/// Among the most frequent characters of written Chinese and of song
/// lyrics, in both scripts.
const FREQUENT: &str = "的一是不了在人有我他她你妳它这這那个個们們中来來去上下大小为為和国國地到以说說时時要就出会會可也对對生能而子得于於着著自之年过過发發\
    后後作里裡裏用道行所然家事成方多经經么麼什如都同现現当當没沒动動面起看定天分还還进進好样樣理心本前开開但因只从從想实實爱愛风風夜梦夢雨花歌唱\
    谁誰让讓再见見走手眼泪淚海远遠飞飛最情给給无無光月星空春秋世界身边邊路吗嗎把被别別相知";

/// Among the most frequent kanji of Japanese lyrics.
const FREQUENT_KANJI: &str = "私君僕今心人日夢空風愛手中一見思言時何出行来前間月夜声花恋胸世界目生光涙遠強歌会明笑信朝道海雨星色場所気持変続待抱";

/// Among the most frequent syllables of Korean.
const FREQUENT_HANGUL: &str = "이가는다을에고하의지나도사기를어서아은시그한내너로리자대해들오있면게만인우보라정수마여니스일전무제없주장비부조안난날";

/// UTF-16 without its mark, told by its line ends, or by the zero bytes of
/// digits and brackets, which are nearly all on one side.
fn utf16(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    if bytes.len() < 4 || bytes.len() % 2 != 0 { return None; }
    let ends = |end: [u8; 2]| bytes.chunks_exact(2).filter(|pair| *pair == end).count();
    match (ends([b'\n', 0]), ends([0, b'\n'])) {
        (little, big) if little > big => return Some(encoding_rs::UTF_16LE),
        (little, big) if big > little => return Some(encoding_rs::UTF_16BE),
        _ => {}
    }
    let zeros = |side: usize| bytes.iter().skip(side).step_by(2).filter(|b| **b == 0).count();
    let (first, second) = (zeros(0), zeros(1));
    // 一 is U+4E00: a few zeros are on the other side too.
    let enough = |n: usize, other: usize| n * 40 >= bytes.len() && n > other * 4;
    if enough(second, first) { Some(encoding_rs::UTF_16LE) } else if enough(first, second) { Some(encoding_rs::UTF_16BE) } else { None }
}

/// Text in Latin letters with accents (Windows-1252): few bytes above
/// ASCII, and nearly all of them as such text has them. In the Asian
/// encodings they are most of the text, and stand in pairs; of an English
/// song with a word or a dash in one of those, few would fit in here.
fn accented_latin(bytes: &[u8]) -> bool {
    let letters = bytes.iter().filter(|b| b.is_ascii_alphabetic()).count();
    let high = bytes.iter().filter(|b| **b >= 0x80).count();
    let (mut fitting, mut at) = (0usize, 0usize);
    for run in bytes.chunk_by(|a, b| (*a >= 0x80) == (*b >= 0x80)) {
        let before = at.checked_sub(1).map_or(b'\n', |i| bytes[i]);
        at += run.len();
        if run[0] >= 0x80 && latin_run(before, run, bytes.get(at).copied().unwrap_or(b'\n')) { fitting += run.len(); }
    }
    high * 3 <= letters && fitting * 5 >= high * 4
}

/// Whether a run of bytes above ASCII reads well as Windows-1252 between
/// its neighbours: `coração`, `«Où`, `l’été`, but not `loveÄã` (love你 in
/// GBK), `Remix°æ` (Remix版) or `well¡ªI` (well—I).
fn latin_run(before: u8, run: &[u8], after: u8) -> bool {
    let small = |b: u8| b.is_ascii_lowercase() || matches!(b, 0x9c | 0xdf..=0xff);
    let large = |b: u8| b.is_ascii_uppercase() || matches!(b, 0x8c | 0xc0..=0xde);
    let letter = |b: u8| small(b) || large(b);
    let all: Vec<u8> = [&[before], run, &[after]].concat();
    // à is a word, two accented letters or ¡ and one are the start of one.
    let begun = run.len() > 1 && (matches!(run[0], 0xa1 | 0xbf) || run.iter().filter(|b| letter(**b)).count() > 1);
    run.len() <= 3 && (!begun || letter(before) || letter(after)) && all.windows(3).all(|near| {
        let [left, byte, right] = near else { return false };
        let (left, byte, right) = (*left, *byte, *right);
        match byte {
            // A capital inside a word is among capitals.
            _ if large(byte) => !small(left) && !(large(left) && small(right)) && (right < 0x80 || !small(right)),
            _ if small(byte) => !(large(left) && left >= 0x80),
            0xa1 | 0xbf => !letter(left) && (letter(right) || matches!(right, 0xa1 | 0xbf)),
            // 1ª, 20 °C, ©.
            0xb0 | 0xba if matches!(right, b'C' | b'F') => !letter(left),
            0x99 | 0xa9 | 0xaa | 0xae | 0xb0 | 0xba => run.len() == 1 && !letter(right),
            0xab => !letter(left),
            0xbb => !letter(right),
            0xb7 => letter(left) == letter(right),
            // Quotes, dashes, the dots of an omission, the narrow space.
            0x80 | 0x82 | 0x84 | 0x85 | 0x91..=0x97 | 0xa0 => true,
            _ => false,
        }
    })
}

/// The older encoding of a file that is not UTF-8. The bytes of one can be
/// read as another, as characters nobody writes together: Japanese is told
/// by its kana, Korean by its commonest syllables, and Big5, which files
/// from Taiwan and Hong Kong use, from GB18030 (a superset of GBK/GB2312)
/// by how many of the characters are frequent ones.
fn old_encoding(bytes: &[u8]) -> &'static encoding_rs::Encoding {
    use encoding_rs::{BIG5, EUC_JP, EUC_KR, GB18030, SHIFT_JIS, WINDOWS_1252};
    if accented_latin(bytes) { return WINDOWS_1252; }
    let read = |encoding: &'static encoding_rs::Encoding| encoding.decode_without_bom_handling(bytes);
    // The share of what is not ASCII that `kind` holds for.
    let share = |text: &str, kind: fn(char) -> bool| {
        let all = text.chars().filter(|c| !c.is_ascii()).count();
        text.chars().filter(|c| kind(*c)).count() as f64 / all.max(1) as f64
    };
    let kana = |c: char| ('\u{3041}'..='\u{30fe}').contains(&c);
    if share(&read(SHIFT_JIS).0, kana) >= 0.25 { return SHIFT_JIS; }
    let (gb, gb_errors) = read(GB18030);
    let frequent = |text: &str, list: &str| text.chars().filter(|c| list.contains(*c)).count();
    let (big5, big5_errors) = read(BIG5);
    // Kana are the same bytes in GB and EUC-JP; the kanji are not, nor is
    // the long vowel ー. (Big5 has some of its commonest characters there.)
    if share(&gb, kana) >= 0.25 && share(&big5, |c| FREQUENT.contains(c)) < 0.2 {
        let japanese = gb.contains('〖') || frequent(&read(EUC_JP).0, FREQUENT_KANJI) > frequent(&gb, FREQUENT_KANJI);
        return if japanese { EUC_JP } else { GB18030 };
    }
    // A Chinese name or a short line can look like Hangul: it takes a few
    // of the common syllables, and more of them than Chinese characters.
    let (korean, korean_errors) = read(EUC_KR);
    let kinds = |text: &str, list: &str| list.chars().filter(|c| text.contains(*c)).count();
    if share(&korean, |c| ('가'..='힣').contains(&c)) >= 0.8 && share(&korean, |c| FREQUENT_HANGUL.contains(c)) >= 0.2
        && (!korean_errors || gb_errors && big5_errors) && kinds(&korean, FREQUENT_HANGUL) >= 3 && frequent(&korean, FREQUENT_HANGUL) > frequent(&gb, FREQUENT) { return EUC_KR; }
    let is_big5 = match (gb_errors, big5_errors) {
        (true, false) => true,
        (false, true) => false,
        _ => match frequent(&big5, FREQUENT).cmp(&frequent(&gb, FREQUENT)) {
            // Too few words to tell: then by which has more characters of
            // the common half of its set, or some GB has no use for.
            std::cmp::Ordering::Equal => {
                let common = |lead: std::ops::RangeInclusive<u8>, low: u8| {
                    let (mut n, mut i) = (0, 0);
                    while i + 1 < bytes.len() {
                        if bytes[i] < 0x80 { i += 1; continue; }
                        n += (lead.contains(&bytes[i]) && bytes[i + 1] >= low) as usize;
                        i += 2;
                    }
                    n
                };
                match common(0xa4..=0xc6, 0x40).cmp(&common(0xb0..=0xd7, 0xa1)) {
                    std::cmp::Ordering::Equal => gb.chars().any(|c| ('\u{e000}'..='\u{f8ff}').contains(&c)),
                    more => more.is_gt(),
                }
            }
            more => more.is_gt(),
        },
    };
    if is_big5 { BIG5 } else { GB18030 }
}

/// Decode lyric file bytes: BOM if present, else UTF-16 or UTF-8 if it can
/// be that, else the older encoding it looks like.
pub fn decode_text(bytes: &[u8]) -> String {
    if let Some((encoding, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        return encoding.decode_without_bom_handling(&bytes[bom_len..]).0.into_owned();
    }
    if let Some(encoding) = utf16(bytes) {
        return encoding.decode_without_bom_handling(bytes).0.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => old_encoding(bytes).decode_without_bom_handling(bytes).0.into_owned(),
    }
}

/// `mm:ss`, `mm:ss.xx`, `mm:ss.xxx`, `mm:ss:xx` or `h:mm:ss.xxx` -> seconds.
fn parse_clock(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let parts: Vec<&str> = text.split(':').collect();
    let number = |s: &str| s.trim().parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0);
    match parts.as_slice() {
        [m, s] => Some(number(m)? * 60.0 + number(s)?),
        // LRC sometimes writes hundredths after a second colon.
        [m, s, frac] if !s.contains('.') && frac.len() <= 2 && !text.contains('.') => {
            Some(number(m)? * 60.0 + number(s)? + number(frac)? / 100.0)
        }
        [h, m, s] => Some(number(h)? * 3600.0 + number(m)? * 60.0 + number(s)?),
        _ => None,
    }
}

fn finish(mut lines: Vec<LyricLine>, source: &str) -> Lyrics {
    lines.sort_by(|a, b| a.start.total_cmp(&b.start));
    // Two lines at one time are the words and their translation (the words
    // first, as such files are written). The words are what is sung: kept;
    // the translation would otherwise leave them no time at all and be the
    // only line shown and judged.
    lines.dedup_by(|later, first| {
        (later.start - first.start).abs() < 0.011 && later.end.is_none() && first.end.is_none()
            && !later.text.is_empty() && !first.text.is_empty()
    });
    // A line lasts until the next one starts unless the file says otherwise.
    for i in 0..lines.len() {
        if lines[i].end.is_none() {
            lines[i].end = lines.get(i + 1).map(|next| next.start);
        }
    }
    // Empty lines only mark where the previous line ends.
    lines.retain(|l| !l.text.is_empty());
    Lyrics { lines, provenance: Provenance::User, source: source.to_string() }
}

/// Parse LRC text: `[mm:ss.xx]words`, several time tags per line allowed,
/// `[offset:±ms]` honoured, metadata tags ignored, word-level `<mm:ss.xx>`
/// tags stripped (line timing is kept).
pub fn parse_lrc(text: &str, source: &str) -> Result<Lyrics> {
    let mut lines = Vec::new();
    let mut offset = 0.0f64;
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(close) = stripped.find(']') else { break };
            let tag = &stripped[..close];
            match parse_clock(tag) {
                Some(t) => times.push(t),
                None => {
                    if let Some(ms) = tag.strip_prefix("offset:").and_then(|v| v.trim().parse::<f64>().ok()) {
                        // Positive offset means the lyrics should appear earlier.
                        offset = -ms / 1000.0;
                    }
                    if times.is_empty() {
                        // A metadata tag such as [ar:...] or [ti:...].
                        rest = "";
                        break;
                    }
                }
            }
            rest = stripped[close + 1..].trim_start();
        }
        if times.is_empty() {
            continue;
        }
        let mut words = String::new();
        let mut tail = rest;
        while let Some(open) = tail.find('<') {
            match tail[open..].find('>') {
                Some(close) if parse_clock(&tail[open + 1..open + close]).is_some() => {
                    words.push_str(&tail[..open]);
                    tail = &tail[open + close + 1..];
                }
                _ => {
                    words.push_str(&tail[..=open]);
                    tail = &tail[open + 1..];
                }
            }
        }
        words.push_str(tail);
        let words = words.trim().to_string();
        for t in times {
            lines.push(LyricLine { start: t, end: None, text: words.clone() });
        }
    }
    if lines.is_empty() {
        return Err(Error::Invalid("no timed lines found; is this an LRC file?".into()));
    }
    for line in &mut lines {
        line.start = (line.start + offset).max(0.0);
    }
    Ok(finish(lines, source))
}

/// Parse SubRip text: blocks of an index, `start --> end` and text lines.
pub fn parse_srt(text: &str, source: &str) -> Result<Lyrics> {
    let mut lines = Vec::new();
    let normalised = text.replace("\r\n", "\n");
    for block in normalised.split("\n\n") {
        let mut rows = block.lines().map(str::trim).filter(|r| !r.is_empty());
        let Some(mut row) = rows.next() else { continue };
        if !row.contains("-->") {
            match rows.next() {
                Some(next) => row = next,
                None => continue,
            }
        }
        let Some((start, end)) = row.split_once("-->") else { continue };
        // Ignore positioning info after the end time.
        let end = end.trim().split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (parse_clock(start), parse_clock(end)) else { continue };
        let words: Vec<&str> = rows.collect();
        if !words.is_empty() {
            lines.push(LyricLine { start, end: Some(end.max(start)), text: words.join(" ") });
        }
    }
    if lines.is_empty() {
        return Err(Error::Invalid("no subtitle blocks found; is this an SRT file?".into()));
    }
    Ok(finish(lines, source))
}

/// Read a lyric file, choosing the parser by content.
pub fn parse_lyrics_file(path: &Path) -> Result<Lyrics> {
    let text = decode_text(&std::fs::read(path)?);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if text.contains("-->") {
        parse_srt(&text, &name)
    } else {
        parse_lrc(&text, &name)
    }
}

/// Write lyrics as LRC (UTF-8).
pub fn to_lrc(lyrics: &Lyrics) -> String {
    let mut out = String::new();
    let stamp = |t: f64| {
        let cs = (t * 100.0).round() as u64;
        format!("[{:02}:{:02}.{:02}]", cs / 6000, cs / 100 % 60, cs % 100)
    };
    for (i, line) in lyrics.lines.iter().enumerate() {
        out.push_str(&stamp(line.start));
        out.push_str(&line.text);
        out.push('\n');
        // Keep a gap before the next line as an explicit empty line.
        if let Some(end) = line.end {
            if lyrics.lines.get(i + 1).map_or(true, |next| next.start - end > 0.005) {
                out.push_str(&stamp(end));
                out.push('\n');
            }
        }
    }
    out
}

/// A lyric file's times are often those of another release of the song: the
/// same lines, all early or late by the same amount.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OffsetSuggestion {
    /// Move every line by this many seconds (positive = later).
    pub offset_secs: f64,
    /// Lines that then start where a phrase of the melody starts.
    pub matched: usize,
    pub lines: usize,
}

/// A line counts as sitting on a phrase when it starts within this of it.
const ON_PHRASE_SECS: f64 = 0.25;
/// A phrase of the melody starts after at least this much silence.
const PHRASE_GAP_SECS: f64 = 0.3;
/// Shifts considered, either way.
const MAX_OFFSET_SECS: f64 = 12.0;

/// Where sung phrases begin in a melody.
pub fn phrase_starts(melody: &PitchTrack) -> Vec<f64> {
    let gap = (PHRASE_GAP_SECS / melody.hop_secs).round() as usize;
    let mut starts = Vec::new();
    let mut silent = gap; // the beginning counts as silence
    for (i, m) in melody.midi.iter().enumerate() {
        if *m > 0.0 {
            if silent >= gap {
                starts.push(melody.time(i));
            }
            silent = 0;
        } else {
            silent += 1;
        }
    }
    starts
}

/// The one shift of all the lines that best puts them on the phrases of the
/// melody, or `None` when the lines already sit there, when too few of them
/// can be placed, or when two different shifts fit equally well.
pub fn suggest_offset(lines: &[LyricLine], melody: &PitchTrack) -> Option<OffsetSuggestion> {
    let starts = phrase_starts(melody);
    let lines: Vec<f64> = lines.iter().filter(|l| !l.text.trim().is_empty()).map(|l| l.start).collect();
    if lines.len() < 3 || starts.len() < 3 {
        return None;
    }
    let nearest = |t: f64| -> f64 {
        let i = starts.partition_point(|s| *s < t);
        let after = starts.get(i).map_or(f64::MAX, |s| s - t);
        let before = if i > 0 { t - starts[i - 1] } else { f64::MAX };
        after.min(before)
    };
    // Closeness of fit: 1 per line exactly on a phrase, falling to 0 at the
    // tolerance; a small preference for moving the lyrics less.
    let fit = |offset: f64| -> f64 {
        let on: f64 = lines.iter().map(|t| (1.0 - nearest(t + offset) / ON_PHRASE_SECS).max(0.0).powi(2)).sum();
        on * (1.0 - 0.01 * offset.abs())
    };
    let steps = (MAX_OFFSET_SECS / 0.01) as i64;
    let scored: Vec<(f64, f64)> = (-steps..=steps).map(|i| (i as f64 * 0.01, fit(i as f64 * 0.01))).collect();
    let (best, best_fit) = scored.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1))?;
    // The same fit somewhere quite different means the lines could belong
    // to either place: say nothing rather than guess.
    if scored.iter().any(|(o, f)| (o - best).abs() > 0.6 && *f >= 0.97 * best_fit) {
        return None;
    }
    // Settle on the middle of what the matched lines each ask for.
    let mut wanted: Vec<f64> = lines
        .iter()
        .filter_map(|t| {
            let i = starts.partition_point(|s| *s < t + best);
            [i.checked_sub(1), Some(i)].into_iter().flatten().filter_map(|j| starts.get(j)).map(|s| s - t).min_by(|a, b| (a - best).abs().total_cmp(&(b - best).abs()))
        })
        .filter(|d| (d - best).abs() <= ON_PHRASE_SECS)
        .collect();
    wanted.sort_by(f64::total_cmp);
    let matched = wanted.len();
    if matched < 3 || matched * 5 < lines.len() * 3 {
        return None;
    }
    let offset_secs = (wanted[matched / 2] * 100.0).round() / 100.0;
    // A plausible alignment one phrase early can push the first
    // timestamp below zero, clipping or deleting the opening lyric.
    if lines.iter().any(|t| t + offset_secs < -0.05 || t + offset_secs >= melody.time(melody.len())) {
        return None;
    }
    (offset_secs.abs() >= 0.12).then_some(OffsetSuggestion { offset_secs, matched, lines: lines.len() })
}

/// Move every line by `secs`; nothing moves before the start of the song.
pub fn shift_lines(lines: &mut [LyricLine], secs: f64) {
    for line in lines {
        line.start = (line.start + secs).max(0.0);
        line.end = line.end.map(|e| (e + secs).max(0.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_their_translation_at_one_time_keep_the_words() {
        let text = "[00:10.00]遠くへ行こう\n[00:10.00]去远方吧\n[00:15.00]風に乗って\n[00:15.00]乘着风\n[00:20.00]\n";
        let lyrics = parse_lrc(text, "a.lrc").unwrap();
        let got: Vec<(f64, Option<f64>, &str)> = lyrics.lines.iter().map(|l| (l.start, l.end, l.text.as_str())).collect();
        assert_eq!(got, vec![(10.0, Some(15.0), "遠くへ行こう"), (15.0, Some(20.0), "風に乗って")]);
    }

    #[test]
    fn lrc_with_metadata_multiple_tags_offset_and_word_tags() {
        let text = "[ti:测试歌]\n[ar:某人]\n[offset:500]\n[00:12.50]第一句\n[00:17.00][01:02.00]副歌 <00:17.50>唱 <00:18.00>起来\n[00:21.00]\n[00:30:25]冒号写法\nnot a lyric line\n";
        let lyrics = parse_lrc(text, "a.lrc").unwrap();
        let got: Vec<(f64, Option<f64>, &str)> = lyrics.lines.iter().map(|l| (l.start, l.end, l.text.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (12.0, Some(16.5), "第一句"),
                (16.5, Some(20.5), "副歌 唱 起来"),
                (29.75, Some(61.5), "冒号写法"),
                (61.5, None, "副歌 唱 起来"),
            ]
        );
        assert_eq!(lyrics.provenance, Provenance::User);
    }

    #[test]
    fn srt_blocks() {
        let text = "1\r\n00:00:01,000 --> 00:00:03,500\r\nHello\r\nworld\r\n\r\n2\r\n00:01:00,250 --> 00:01:02,000 X1:0\r\n第二句\r\n";
        let lyrics = parse_srt(text, "a.srt").unwrap();
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!((lyrics.lines[0].start, lyrics.lines[0].end, lyrics.lines[0].text.as_str()), (1.0, Some(3.5), "Hello world"));
        assert_eq!((lyrics.lines[1].start, lyrics.lines[1].end), (60.25, Some(62.0)));
    }

    #[test]
    fn encodings_are_detected() {
        let text = "[00:01.00]你好，世界\n";
        let (gbk, _, _) = encoding_rs::GBK.encode(text);
        assert_eq!(decode_text(&gbk), text);
        assert_eq!(decode_text(text.as_bytes()), text);
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(text.as_bytes());
        assert_eq!(decode_text(&utf8_bom), text);
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(text.encode_utf16().flat_map(|u| u.to_le_bytes()));
        assert_eq!(decode_text(&utf16), text);
    }

    /// Files from Taiwan and Hong Kong used to be read as GBK, which made
    /// other characters of every word.
    #[test]
    fn big5_files_are_told_from_gbk_ones() {
        let traditional = ["[00:01.00]夜裡的風吹過窗邊\n[00:05.00]我還在想著妳\n", "[00:01.00]頭髮亂了\n", "愛\n我們的歌\n", "[ti:海邊]\n[00:03.10]遠方的燈火慢慢亮起\n"];
        for text in traditional {
            let (big5, _, bad) = encoding_rs::BIG5.encode(text);
            assert!(!bad, "{text}");
            assert_eq!(decode_text(&big5), text);
            // The same words in a GBK file stay readable too.
            let (gbk, _, bad) = encoding_rs::GB18030.encode(text);
            assert!(!bad, "{text}");
            assert_eq!(decode_text(&gbk), text);
        }
        // Hong Kong's additions to Big5.
        assert_eq!(decode_text(b"\xa7\xda\x92]\x9d\xf6\xab\xd7\xb0\xdb\xbaq\n\xad\xf8\xa6n\xa8\xab\n"), "我哋喺度唱歌\n唔好走\n");
        for text in ["[00:01.00]夜里的风吹过窗边\n[00:05.00]我还在想着你\n", "[00:01.00]头发乱了\n", "爱\n", "[ti:海边]\n[00:03.10]远方的灯火慢慢亮起\n"] {
            assert_eq!(decode_text(&encoding_rs::GBK.encode(text).0), text);
        }
    }

    /// Files as Windows programs of each country write them.
    #[test]
    fn files_of_every_language_are_read_in_their_old_encoding() {
        use encoding_rs::*;
        let songs: [(&str, &[&'static Encoding]); 9] = [
            ("駅のホームに風が吹く\n君の声をまだ覚えている\nカバンの中の古い切符\n雨が上がるのを待っていた\n", &[SHIFT_JIS, EUC_JP]),
            ("ひとりで歩く夜の道\nライトが遠くでゆれている\n", &[SHIFT_JIS, EUC_JP]),
            ("비가 그친 역 앞에서\n너를 기다리던 그 밤\n낡은 우산 하나 들고\n천천히 걸어가네\n", &[EUC_KR]),
            ("Über den Dächern wird es still\nIch höre noch, was du mir sagst\nDie Straße glänzt, der Regen fällt\n", &[WINDOWS_1252]),
            ("J'ai gardé ta lettre près du cœur\nÀ l'été où tout s'est arrêté\nOù es-tu, forêt de mon enfance ?\n", &[WINDOWS_1252]),
            ("¿Dónde quedó aquella canción?\nMañana volverá el corazón\nY yo seguiré aquí, soñando\n", &[WINDOWS_1252]),
            ("Amanhã não sei se há manhã\nO coração já não é meu\nLá fora a chuva cai em vão\n", &[WINDOWS_1252]),
            ("雨停在旧车站的门口\n我还记得你说过的话\n手里一张过期的票\n", &[GB18030]),
            ("雨停在舊車站的門口\n我還記得你說過的話\n手裡一張過期的票\n", &[BIG5]),
        ];
        for (words, encodings) in songs {
            // As plain text, and as LRC with a header in English.
            let timed: String = "[ti:Song]\r\n[ar:Someone]\r\n".to_string() + &words.lines().enumerate().map(|(i, l)| format!("[00:{:02}.50]{l}\r\n", i * 4)).collect::<String>();
            for text in [words, timed.as_str()] {
                for encoding in encodings {
                    let (bytes, _, errors) = encoding.encode(text);
                    assert!(!errors, "{text}");
                    assert_eq!(decode_text(&bytes), text, "{}", encoding.name());
                }
                let little: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
                let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
                assert_eq!(decode_text(&[&[0xff, 0xfe], &little[..]].concat()), text);
                assert_eq!(decode_text(&[&[0xfe, 0xff], &big[..]].concat()), text);
                assert_eq!(decode_text(&little), text);
                assert_eq!(decode_text(&big), text);
                assert_eq!(decode_text(text.as_bytes()), text);
                assert_eq!(decode_text(&[&[0xef, 0xbb, 0xbf], text.as_bytes()].concat()), text);
            }
        }
        // Japanese words in a file from China keep their Chinese encoding.
        let text = "ひとりで歩く夜の道\n風の中で君を待つ\n";
        assert_eq!(decode_text(&GB18030.encode(text).0), text);
        // An English song with a Chinese name in its header is not Latin text.
        for (encoding, name) in [(GB18030, "[ar:周杰伦]"), (BIG5, "[ar:周杰倫]")] {
            let text = format!("{name}\n[00:01.00]Falling rain, the lights are low\n[00:05.00]I will wait for you\n");
            assert_eq!(decode_text(&encoding.encode(&text).0), text);
        }
    }

    /// A few Chinese characters or signs, alone or in an English song, are
    /// neither accented letters nor Hangul.
    #[test]
    fn little_chinese_is_still_chinese() {
        use encoding_rs::*;
        for (encoding, lines) in [
            (GB18030, ["尽力了就好", "吊桥晃啊晃", "理发店的老板放着老歌", "[ar:林俊杰]", "[ar:林]", "我love你", "你and我", "Falling Rain (Remix版)", "DJ版", "Well—I never", "Love～"]),
            (BIG5, ["必須要堅強", "薑茶趁熱喝別著涼", "[ar:林俊傑]", "[ar:周杰倫]", "[ar:林]", "[ti:愛]", "我love你", "Falling Rain (Remix版)", "Hello，world", "Oh！ No", "（Live）"]),
        ] {
            for line in lines {
                for text in [format!("{line}\n"), format!("[ti:Falling Rain]\r\n{line}\r\nThe lights are low and I will wait for you\r\n")] {
                    // A line of three signs may be anything.
                    if text.lines().count() == 1 && line.chars().filter(|c| !c.is_ascii()).count() < 5 { continue; }
                    assert_eq!(decode_text(&encoding.encode(&text).0), text, "{}", encoding.name());
                }
            }
        }
        for text in ["« À 20 °C, dit-elle, je t’attends encore dans la rue. »", "¿Él lo sabe? ¡Órale, vamos! «Ábreme la puerta»", "CORAÇÃO, NÃO ME DEIXES", "Je pense à toi… c’était l’été, no era la 1ª fila", "Süße Grüße aus der Straße – für dich"] {
            assert_eq!(decode_text(&WINDOWS_1252.encode(text).0), text);
        }
    }

    #[test]
    fn files_are_sniffed_and_lrc_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let lrc = dir.path().join("song.txt");
        let (gbk, _, _) = encoding_rs::GBK.encode("[00:05.00]甲\n[00:08.00]\n[00:10.00]乙\n");
        std::fs::write(&lrc, &gbk).unwrap();
        let lyrics = parse_lyrics_file(&lrc).unwrap();
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].end, Some(8.0));
        assert_eq!(lyrics.source, "song.txt");
        let again = parse_lrc(&to_lrc(&lyrics), "song.txt").unwrap();
        assert_eq!(again.lines[0], lyrics.lines[0]);
        assert_eq!(again.lines[1].start, 10.0);

        std::fs::write(&lrc, "just some words\nwith no timing").unwrap();
        assert!(parse_lyrics_file(&lrc).is_err());
    }

    /// A melody of phrases at irregular times, as a pitch track.
    fn melody_with_phrases(starts: &[f64]) -> PitchTrack {
        let mut track = PitchTrack { hop_secs: 0.01, offset_secs: 0.0, midi: vec![0.0; 9000], confidence: vec![1.0; 9000] };
        for start in starts {
            let first = (start / 0.01).round() as usize;
            // Two notes with a breath-sized gap that is not a new phrase.
            track.midi[first..first + 120].fill(60.0);
            track.midi[first + 135..first + 260].fill(62.0);
        }
        track
    }

    fn lines_at(times: &[f64]) -> Vec<LyricLine> {
        times.iter().enumerate().map(|(i, t)| LyricLine { start: *t, end: None, text: format!("line {i}") }).collect()
    }

    #[test]
    fn fitting_the_last_three_phrases_must_not_erase_the_first_line() {
        let melody = melody_with_phrases(&[1.9, 7.9, 10.9]);
        assert_eq!(suggest_offset(&lines_at(&[0., 6., 12., 15.]), &melody), None);
    }

    #[test]
    fn lyrics_from_another_release_are_moved_onto_the_phrases() {
        let phrases = [4.0, 9.5, 14.2, 21.0, 26.3, 33.1, 40.0, 44.8, 52.5, 60.2];
        let melody = melody_with_phrases(&phrases);
        assert_eq!(phrase_starts(&melody).len(), phrases.len());
        // 1.73 s early, each line a little off, one line with no phrase.
        let mut times: Vec<f64> = phrases.iter().enumerate().map(|(i, p)| p - 1.73 + [0.04, -0.05, 0.0, 0.03, -0.02][i % 5]).collect();
        times.insert(4, 23.0);
        let mut lines = lines_at(&times);
        let found = suggest_offset(&lines, &melody).expect("an offset is found");
        assert!((found.offset_secs - 1.73).abs() <= 0.05, "{found:?}");
        assert_eq!((found.matched, found.lines), (10, 11));
        shift_lines(&mut lines, found.offset_secs);
        // Once moved there is nothing more to suggest.
        assert_eq!(suggest_offset(&lines, &melody), None);
        // Late lyrics move earlier.
        let late = lines_at(&phrases.map(|p| p + 3.4));
        assert!((suggest_offset(&late, &melody).unwrap().offset_secs + 3.4).abs() <= 0.02);
    }

    #[test]
    fn no_offset_is_suggested_without_good_reason() {
        let phrases = [4.0, 9.5, 14.2, 21.0, 26.3, 33.1, 40.0, 44.8];
        let melody = melody_with_phrases(&phrases);
        // Lines that have nothing to do with the phrases.
        let unrelated = lines_at(&[1.0, 2.9, 6.6, 12.1, 17.7, 18.9, 30.0, 37.2]);
        assert_eq!(suggest_offset(&unrelated, &melody), None);
        // Two lines are not enough to go on.
        assert_eq!(suggest_offset(&lines_at(&[2.0, 7.5]), &melody), None);
        // Evenly spaced phrases: the lines fit as well one phrase along.
        let even: Vec<f64> = (0..8).map(|i| 5.0 + i as f64 * 4.0).collect();
        let melody = melody_with_phrases(&even);
        let middle = lines_at(&even[2..6].iter().map(|p| p - 1.0).collect::<Vec<_>>());
        assert_eq!(suggest_offset(&middle, &melody), None, "four lines fit eight even phrases in several places");
        // All eight lines pin it down.
        let all = lines_at(&even.iter().map(|p| p - 1.0).collect::<Vec<_>>());
        assert!((suggest_offset(&all, &melody).unwrap().offset_secs - 1.0).abs() <= 0.02);
        // An empty melody or no lyrics: nothing.
        assert_eq!(suggest_offset(&all, &PitchTrack { hop_secs: 0.01, ..Default::default() }), None);
        assert_eq!(suggest_offset(&[], &melody), None);
    }
}
