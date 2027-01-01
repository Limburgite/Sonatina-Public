//! The pronunciation line under the lyrics: pinyin with tone marks for
//! Chinese, rōmaji for Japanese, Revised Romanization for Korean.
//!
//! Korean is worked out here from the letters, with the official rules
//! (Ministry of Culture and Tourism, 2000): spelling follows the sounds as
//! they change between syllables of a word (liaison, nasalisation, the
//! ㄹ rules, aspiration, palatalisation); tensing is not written. Rules that
//! need to know where the parts of a compound word meet (ㄴ insertion as in
//! 학여울 *Hangnyeoul*, ㄴㄹ read as ㄴㄴ in 신문로 *Sinmunno*) and the
//! noun exception for aspiration are not applied.
//!
//! Chinese and Japanese characters have readings that depend on the words
//! around them; those come from the system's input method (see the app's
//! `ime` module) and are put together into a line here: [`chinese`] takes
//! one pinyin syllable per character, [`japanese`] a kana reading per run
//! of Japanese text, aligned back onto the characters.
//!
//! A [`Reading`] keeps, for every piece of its text, which characters of
//! the lyric line it reads, so the pronunciation lights up with the words.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Script {
    Chinese,
    Japanese,
    Korean,
}

/// A pronunciation line: its text and, piece by piece, what it reads.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub text: String,
    pub pieces: Vec<Piece>,
}

/// Characters `text.0..text.1` of the reading say characters
/// `source.0..source.1` of the lyric line (both counted in `char`s).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Piece {
    pub text: (u32, u32),
    pub source: (u32, u32),
}

/// A Chinese character the input methods can read: in the Basic
/// Multilingual Plane (characters beyond it are not looked up).
pub fn is_bmp_han(c: char) -> bool {
    matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn is_han(c: char) -> bool {
    is_bmp_han(c) || matches!(c as u32, 0x20000..=0x3134F) || matches!(c, '々' | '〆' | 'ヶ')
}

fn is_hiragana(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x3096 | 0x309D | 0x309E)
}

fn is_katakana(c: char) -> bool {
    matches!(c as u32, 0x30A1..=0x30FA | 0x30FC..=0x30FE | 0x31F0..=0x31FF)
}

fn is_kana(c: char) -> bool {
    is_hiragana(c) || is_katakana(c)
}

fn is_hangul(c: char) -> bool {
    matches!(c as u32, 0xAC00..=0xD7A3)
}

/// The language whose pronunciation a song's lyrics would need, from the
/// characters they use: Japanese when kana are a real part of the text
/// (a stray の in Chinese lyrics is not enough), Korean when Hangul
/// outnumbers the rest, Chinese when there are Chinese characters. `None`
/// for lyrics that need no pronunciation line.
pub fn script_of<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<Script> {
    let (mut han, mut kana, mut hangul) = (0usize, 0usize, 0usize);
    for line in lines {
        for c in line.chars() {
            if is_han(c) {
                han += 1;
            } else if is_kana(c) && c != 'ー' {
                kana += 1;
            } else if is_hangul(c) {
                hangul += 1;
            }
        }
    }
    let japanese = kana > 0 && kana * 20 >= han;
    if hangul > 0 && hangul >= han + if japanese { kana } else { 0 } {
        Some(Script::Korean)
    } else if japanese {
        Some(Script::Japanese)
    } else if han > 0 {
        Some(Script::Chinese)
    } else {
        None
    }
}

/// Builds a reading piece by piece.
#[derive(Default)]
struct Builder {
    text: String,
    chars: u32,
    pieces: Vec<Piece>,
}

impl Builder {
    fn push(&mut self, piece: &str, source: (usize, usize), space_before: bool) {
        if piece.is_empty() {
            return;
        }
        if space_before && !self.text.is_empty() && !self.text.ends_with(' ') {
            self.text.push(' ');
            self.chars += 1;
        }
        let start = self.chars;
        self.text.push_str(piece);
        self.chars += piece.chars().count() as u32;
        self.pieces.push(Piece { text: (start, self.chars), source: (source.0 as u32, source.1 as u32) });
    }

    fn done(self) -> Reading {
        Reading { text: self.text, pieces: self.pieces }
    }
}

/// A word of letters or digits starting at `i` (not CJK): its end.
fn word_end(chars: &[char], mut i: usize) -> usize {
    while i < chars.len()
        && !is_han(chars[i])
        && !is_kana(chars[i])
        && !is_hangul(chars[i])
        && (chars[i].is_alphanumeric() || (matches!(chars[i], '\'' | '’') && chars.get(i + 1).map_or(false, |n| n.is_alphanumeric())))
    {
        i += 1;
    }
    i
}

/// A word in another script, kept as written: its end, or `None` when the
/// character at `i` does not start one.
fn other_word(chars: &[char], i: usize) -> Option<usize> {
    let c = chars[i];
    (c.is_alphanumeric() && !is_han(c) && !is_kana(c) && !is_hangul(c)).then(|| word_end(chars, i).max(i + 1))
}

/// What to ask the Chinese input method for a line: its readable Chinese
/// characters, in order, in Simplified. It reads Traditional words
/// character by character: 銀行行長 as yín xíng xíng zhǎng, 還在 as xuán
/// zài, 唱著歌 as chàng zhù gē.
pub fn chinese_query(line: &str) -> String {
    let known = crate::hanzi::simplified(line);
    line.chars().zip(known.chars()).filter(|(c, _)| is_bmp_han(*c)).map(|(c, known)| if is_bmp_han(known) { known } else { c }).collect()
}

/// A Chinese line read with `pinyin`, one syllable per character of
/// [`chinese_query`]. Words in other scripts are kept as they are.
/// `None` when the syllables do not match the characters.
pub fn chinese(line: &str, pinyin: &[String]) -> Option<Reading> {
    let chars: Vec<char> = line.chars().collect();
    if pinyin.len() != chars.iter().filter(|c| is_bmp_han(**c)).count() {
        return None;
    }
    let mut out = Builder::default();
    let mut syllables = pinyin.iter();
    let mut i = 0;
    while i < chars.len() {
        if is_bmp_han(chars[i]) {
            out.push(syllables.next()?, (i, i + 1), true);
            i += 1;
        } else if let Some(end) = other_word(&chars, i) {
            out.push(&chars[i..end].iter().collect::<String>(), (i, end), true);
            i = end;
        } else {
            i += 1;
        }
    }
    Some(out.done())
}

// ---------------------------------------------------------------- Japanese

fn to_hiragana(c: char) -> char {
    match c as u32 {
        0x30A1..=0x30F6 | 0x30FD | 0x30FE => char::from_u32(c as u32 - 0x60).unwrap_or(c),
        _ => c,
    }
}

/// Runs of Japanese text in a line (kanji and kana): their character
/// ranges.
pub fn japanese_runs(line: &str) -> Vec<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if is_han(chars[i]) || is_kana(chars[i]) {
            let start = i;
            while i < chars.len() && (is_han(chars[i]) || is_kana(chars[i])) {
                i += 1;
            }
            runs.push((start, i));
        } else {
            i += 1;
        }
    }
    runs
}

/// What to ask the Japanese input method for a line: the runs that
/// contain kanji (kana are read as written), as text.
pub fn japanese_queries(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    japanese_runs(line).into_iter().map(|(a, b)| chars[a..b].iter().collect::<String>()).filter(|run| run.chars().any(is_han)).collect()
}

const BASE: [(char, &str); 87] = [
    ('あ', "a"),
    ('い', "i"),
    ('う', "u"),
    ('え', "e"),
    ('お', "o"),
    ('か', "ka"),
    ('き', "ki"),
    ('く', "ku"),
    ('け', "ke"),
    ('こ', "ko"),
    ('が', "ga"),
    ('ぎ', "gi"),
    ('ぐ', "gu"),
    ('げ', "ge"),
    ('ご', "go"),
    ('さ', "sa"),
    ('し', "shi"),
    ('す', "su"),
    ('せ', "se"),
    ('そ', "so"),
    ('ざ', "za"),
    ('じ', "ji"),
    ('ず', "zu"),
    ('ぜ', "ze"),
    ('ぞ', "zo"),
    ('た', "ta"),
    ('ち', "chi"),
    ('つ', "tsu"),
    ('て', "te"),
    ('と', "to"),
    ('だ', "da"),
    ('ぢ', "ji"),
    ('づ', "zu"),
    ('で', "de"),
    ('ど', "do"),
    ('な', "na"),
    ('に', "ni"),
    ('ぬ', "nu"),
    ('ね', "ne"),
    ('の', "no"),
    ('は', "ha"),
    ('ひ', "hi"),
    ('ふ', "fu"),
    ('へ', "he"),
    ('ほ', "ho"),
    ('ば', "ba"),
    ('び', "bi"),
    ('ぶ', "bu"),
    ('べ', "be"),
    ('ぼ', "bo"),
    ('ぱ', "pa"),
    ('ぴ', "pi"),
    ('ぷ', "pu"),
    ('ぺ', "pe"),
    ('ぽ', "po"),
    ('ま', "ma"),
    ('み', "mi"),
    ('む', "mu"),
    ('め', "me"),
    ('も', "mo"),
    ('や', "ya"),
    ('ゆ', "yu"),
    ('よ', "yo"),
    ('ら', "ra"),
    ('り', "ri"),
    ('る', "ru"),
    ('れ', "re"),
    ('ろ', "ro"),
    ('わ', "wa"),
    ('ゐ', "i"),
    ('ゑ', "e"),
    ('を', "o"),
    ('ん', "n"),
    ('ゔ', "vu"),
    ('ぁ', "a"),
    ('ぃ', "i"),
    ('ぅ', "u"),
    ('ぇ', "e"),
    ('ぉ', "o"),
    ('ゃ', "ya"),
    ('ゅ', "yu"),
    ('ょ', "yo"),
    ('ゎ', "wa"),
    ('ゕ', "ka"),
    ('ゖ', "ke"),
    ('ゝ', ""),
    ('ゞ', ""),
];

fn base(c: char) -> Option<&'static str> {
    BASE.iter().find(|(k, _)| *k == c).map(|(_, v)| *v)
}

/// A kana and the small kana after it, read together ("きゃ" kya,
/// "ふぁ" fa, "てぃ" ti).
fn digraph(c: char, small: char) -> Option<String> {
    let first = base(c)?;
    let vowel = match small {
        'ゃ' | 'ぁ' => "a",
        'ゅ' | 'ぅ' => "u",
        'ょ' | 'ぉ' => "o",
        'ぃ' => "i",
        'ぇ' => "e",
        _ => return None,
    };
    let y = matches!(small, 'ゃ' | 'ゅ' | 'ょ');
    let stem = |n: usize| &first[..first.len() - n];
    Some(match first {
        "shi" | "ji" | "chi" => format!("{}{vowel}", stem(1)),
        "ki" | "gi" | "ni" | "hi" | "bi" | "pi" | "mi" | "ri" if y => format!("{}y{vowel}", stem(1)),
        "fu" if y => format!("fy{vowel}"),
        "fu" => format!("f{vowel}"),
        "vu" if !y => format!("v{vowel}"),
        "tsu" if !y => format!("ts{vowel}"),
        "te" | "de" if y => format!("{}y{vowel}", stem(1)),
        "te" | "de" if small == 'ぃ' => format!("{}i", stem(1)),
        "to" | "do" if small == 'ぅ' => format!("{}u", stem(1)),
        "u" if !y && small != 'ぅ' => format!("w{vowel}"),
        "i" if small == 'ぇ' => "ye".to_string(),
        "ku" | "gu" if small == 'ぁ' => format!("{}wa", stem(1)),
        _ => return None,
    })
}

/// Kana (hiragana or katakana) in Hepburn rōmaji, long vowels written out
/// as they are in kana ("kyou", "raamen") so every beat stays visible.
/// `particle` marks kana that are particles: は and へ read "wa" and "e",
/// and ん before one is not marked with an apostrophe.
/// Also returns where each kana's letters start (one more entry for the
/// end), counted in characters.
pub fn romaji(kana: &[char], particle: &[bool]) -> (String, Vec<usize>) {
    let hira: Vec<char> = kana.iter().map(|c| to_hiragana(*c)).collect();
    let mut out = String::new();
    let mut count = 0usize;
    let mut starts = vec![0usize; hira.len() + 1];
    let mut i = 0;
    let mut doubled = false;
    while i < hira.len() {
        starts[i] = count;
        let c = hira[i];
        if c == 'っ' {
            doubled = true;
            i += 1;
            continue;
        }
        if c == 'ー' {
            if let Some(v) = out.chars().rev().find(|v| "aiueo".contains(*v)) {
                out.push(v);
                count += 1;
            }
            i += 1;
            continue;
        }
        let (mut sound, used) = match hira.get(i + 1).and_then(|n| digraph(c, *n)) {
            Some(s) => (s, 2),
            None => (base(c).unwrap_or("").to_string(), 1),
        };
        if particle.get(i).copied().unwrap_or(false) {
            match c {
                'は' => sound = "wa".into(),
                'へ' => sound = "e".into(),
                _ => {}
            }
        }
        // ん before a vowel or y is marked (kin'en), not before a particle,
        // which is a word of its own (hon o).
        if c == 'ん' && !particle.get(i + 1).copied().unwrap_or(false) && hira.get(i + 1).and_then(|n| base(*n)).map_or(false, |s| s.starts_with(|v: char| "aiueoy".contains(v))) {
            sound = "n'".into();
        }
        if std::mem::take(&mut doubled) {
            if sound.starts_with("ch") {
                sound.insert(0, 't');
            } else if let Some(first) = sound.chars().next().filter(|f| !"aiueon".contains(*f)) {
                sound.insert(0, first);
            }
        }
        count += sound.chars().count();
        out.push_str(&sound);
        if used == 2 {
            starts[i + 1] = starts[i];
        }
        i += used;
    }
    starts[hira.len()] = count;
    (out, starts)
}

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Kanji,
    Kana,
}

/// Cut a run into kanji and kana blocks: (kind, first, end).
fn blocks(run: &[char]) -> Vec<(Block, usize, usize)> {
    let mut out: Vec<(Block, usize, usize)> = Vec::new();
    for (i, c) in run.iter().enumerate() {
        let kind = if is_han(*c) { Block::Kanji } else { Block::Kana };
        match out.last_mut() {
            Some(last) if last.0 == kind => last.2 = i + 1,
            _ => out.push((kind, i, i + 1)),
        }
    }
    out
}

/// Which part of `reading` each block of `run` says: kana blocks must be
/// found as they are (katakana compared as hiragana, the long-vowel mark
/// standing for any vowel); a kanji block takes the shortest stretch that
/// lets the rest fit. `None` when the reading does not fit the text.
fn align(run: &[char], reading: &[char]) -> Option<Vec<(usize, usize)>> {
    struct Fit<'a> {
        blocks: Vec<(Block, usize, usize)>,
        run: &'a [char],
        reading: Vec<char>,
        out: Vec<(usize, usize)>,
        budget: usize,
    }
    impl Fit<'_> {
        fn from(&mut self, b: usize, pos: usize) -> bool {
            if self.budget == 0 {
                return false;
            }
            self.budget -= 1;
            let Some(&(kind, first, end)) = self.blocks.get(b) else { return pos == self.reading.len() };
            let lengths: Vec<usize> = match kind {
                Block::Kana => {
                    let len = end - first;
                    let fits = pos + len <= self.reading.len()
                        && self.run[first..end].iter().zip(&self.reading[pos..pos + len]).all(|(a, r)| {
                            let a = to_hiragana(*a);
                            a == *r || (a == 'ー' && "あいうえおー".contains(*r))
                        });
                    if fits { vec![len] } else { Vec::new() }
                }
                Block::Kanji => (1..=self.reading.len().saturating_sub(pos)).collect(),
            };
            for len in lengths {
                self.out.push((pos, pos + len));
                if self.from(b + 1, pos + len) {
                    return true;
                }
                self.out.pop();
            }
            false
        }
    }
    let mut fit = Fit { blocks: blocks(run), run, reading: reading.iter().map(|c| to_hiragana(*c)).collect(), out: Vec::new(), budget: 20_000 };
    fit.from(0, 0).then_some(fit.out)
}

/// Particles that are written apart in rōmaji when they stand alone after
/// a word.
const PARTICLES: &[char] = &['の', 'が', 'を', 'に', 'で', 'と', 'も', 'へ', 'は', 'や'];

/// Words of lyrics often written in kana and followed by a particle: after
/// one of them, a particle kana is the particle. (None of them runs on
/// into a common longer word with a particle kana: "もの" would make
/// ものがたり "mono gatari", "おもい" おもいで, "まち" まちがい, "うた"
/// うたがう, so they are not here.)
const KANA_WORDS: &[&str] = &[
    "これ", "それ", "あれ", "どれ", "ここ", "そこ", "あそこ", "どこ", "わたし", "あたし", "ぼく", "おれ", "きみ", "あなた", "かれ", "かのじょ", "みんな", "だれ", "なに", "いま", "きょう", "あした", "きのう", "よる", "あさ", "ゆめ", "こころ", "あい", "こい", "いのち", "そら", "よぞら", "かぜ", "ひかり", "せかい", "なみだ", "きもち", "ことば", "みらい", "ひと", "こと", "ほし", "はな", "つき", "うみ", "あめ", "ゆき", "こえ", "いえ", "みち",
];

/// What a kana of a line is to the rōmaji.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Role {
    Plain,
    /// A particle: は and へ read "wa" and "e", and it stands apart.
    Particle,
    /// Read as the particle (wa) inside a set word: こんにちは, こんばんは.
    Fused,
}

/// Which kana of a run of Japanese text are particles. Without a
/// dictionary this goes by what surrounds them: right after a kanji or a
/// katakana word, after one of the [`KANA_WORDS`], after another particle,
/// or (は and へ) at the end of a word. Kana that may be part of a word
/// after a kanji (上がる, 冷やす, 撫でる, 死にたい) are not taken.
fn particle_roles(run: &[char]) -> Vec<Role> {
    let hira: Vec<char> = run.iter().map(|c| to_hiragana(*c)).collect();
    let mut roles = vec![Role::Plain; run.len()];
    for i in 0..run.len() {
        let c = run[i];
        if !is_hiragana(c) || !PARTICLES.contains(&c) {
            continue;
        }
        let previous = i.checked_sub(1).map(|p| run[p]);
        let next = run.get(i + 1).copied();
        // A doubled consonant or a repeated kana runs on (ドキッと, はは),
        // and a small kana makes one sound with it (にゃ).
        if previous.map_or(false, |p| matches!(p, 'っ' | 'ッ') || p == c) || next.map_or(false, |n| "ゃゅょぁぃぅぇぉゎ".contains(n)) {
            continue;
        }
        let after_kanji = previous.map_or(false, is_han);
        let after_katakana = previous.map_or(false, |p| is_katakana(p) && p != 'ー') || (previous == Some('ー') && i >= 2 && is_katakana(run[i - 2]));
        let after_particle = i > 0 && roles[i - 1] != Role::Plain;
        let word_ends = next.map_or(true, |n| is_han(n) || is_katakana(n));
        // The kana before, back to a kanji, as hiragana.
        let start = hira[..i].iter().rposition(|k| is_han(*k)).map_or(0, |k| k + 1);
        let before: String = hira[start..i].iter().collect();
        // (-いで after あい, こい is a verb: こいで "koide", rowing.)
        let after_word = KANA_WORDS.iter().any(|w| before.ends_with(w)) && !(c == 'で' && (before.ends_with("あい") || before.ends_with("こい")));
        let particle = match c {
            'を' => true,
            'は' if before.ends_with("こんにち") || before.ends_with("こんばん") => {
                roles[i] = Role::Fused;
                continue;
            }
            'は' | 'へ' => {
                after_kanji || after_katakana || after_particle || after_word || (c == 'は' && matches!(previous, Some('で' | 'に' | 'と' | 'て'))) || (word_ends && previous.map_or(run.len() == 1, is_kana))
            }
            // A particle between two kanji words (花や鳥), or after a
            // katakana one.
            'や' => (after_kanji && next.map_or(true, is_han)) || after_katakana,
            _ => {
                let runs_on = after_kanji
                    && match c {
                        'が' => matches!(next, Some('る' | 'り' | 'れ' | 'ら' | 'ろ' | 'っ')),
                        'で' => matches!(next, Some('る' | 'れ' | 'ろ')),
                        'に' => matches!(next, Some('た' | 'ま' | 'そ')),
                        _ => false,
                    };
                if after_particle {
                    matches!(c, 'も' | 'の')
                } else {
                    (after_kanji && !runs_on) || after_katakana || after_word
                }
            }
        };
        if particle {
            roles[i] = Role::Particle;
        }
    }
    roles
}

/// A Japanese line read with `readings`: the kana reading of each query of
/// [`japanese_queries`], in order (`None` where none was found). Kana are
/// read as written, particles apart (see [`particle_roles`]). A line with a
/// kanji run that has no reading (or one that does not fit) gets no rōmaji
/// at all, rather than a guess or a line of bits: the result is empty.
/// Words in other scripts are kept as they are.
pub fn japanese(line: &str, readings: &[Option<String>]) -> Reading {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Builder::default();
    let mut answers = readings.iter();
    let runs = japanese_runs(line);
    let mut next_run = runs.iter().peekable();
    let mut i = 0;
    while i < chars.len() {
        if let Some(&&(a, b)) = next_run.peek().filter(|r| r.0 == i) {
            next_run.next();
            let run = &chars[a..b];
            let reading: Option<Vec<char>> = if run.iter().any(|c| is_han(*c)) { answers.next().cloned().flatten().map(|r| r.chars().collect()) } else { Some(run.to_vec()) };
            let blocks = blocks(run);
            let Some((reading, parts)) = reading.as_deref().and_then(|r| align(run, r).map(|parts| (r, parts))) else {
                return Reading::default();
            };
            // Kana blocks are in the reading as written, one for one.
            let roles = particle_roles(run);
            let mut particle = vec![false; reading.len()];
            for (k, (kind, first, end)) in blocks.iter().enumerate() {
                if *kind == Block::Kana {
                    for j in *first..*end {
                        particle[parts[k].0 + j - first] = roles[j] != Role::Plain;
                    }
                }
            }
            let (text, starts) = romaji(reading, &particle);
            let letters: Vec<char> = text.chars().collect();
            let said = |r0: usize, r1: usize| letters[starts[r0]..starts[r1].max(starts[r0])].iter().collect::<String>();
            for (k, &(kind, first, end)) in blocks.iter().enumerate() {
                let r0 = parts[k].0;
                match kind {
                    // A word likely starts at kanji after kana.
                    Block::Kanji => out.push(&said(r0, parts[k].1), (a + first, a + end), k == 0 || blocks[k - 1].0 == Block::Kana),
                    Block::Kana => {
                        // Cut at the particles: each stands apart, and a
                        // word starts after it. Other kana after a kanji
                        // are its ending (okurigana).
                        let mut from = first;
                        for j in first + 1..=end {
                            if j == end || roles[j] == Role::Particle || roles[j - 1] == Role::Particle {
                                let space = from > first || k == 0 || roles[from] == Role::Particle;
                                out.push(&said(r0 + from - first, r0 + j - first), (a + from, a + j), space);
                                from = j;
                            }
                        }
                    }
                }
            }
            i = b;
        } else if let Some(end) = other_word(&chars, i) {
            out.push(&chars[i..end].iter().collect::<String>(), (i, end), true);
            i = end;
        } else {
            i += 1;
        }
    }
    out.done()
}

// ------------------------------------------------------------------ Korean

const ONSET: [&str; 19] = ["g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t", "p", "h"];
const VOWEL: [&str; 21] = ["a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we", "wi", "yu", "eu", "ui", "i"];

// Initial consonants and vowels by their index in a syllable.
const L_G: usize = 0;
const L_N: usize = 2;
const L_D: usize = 3;
const L_R: usize = 5;
const L_M: usize = 6;
const L_S: usize = 9;
const L_SILENT: usize = 11;
const L_J: usize = 12;
const L_H: usize = 18;
const V_I: usize = 20;

/// How a final consonant sounds at the end of a word or before another
/// consonant: one of k, n, t, l, m, p, ng (or nothing).
fn coda(t: usize) -> &'static str {
    match t {
        1 | 2 | 3 | 9 | 24 => "k",
        4 | 5 | 6 => "n",
        7 | 19 | 20 | 22 | 23 | 25 | 27 => "t",
        8 | 11 | 12 | 13 | 15 => "l",
        10 | 16 => "m",
        14 | 17 | 18 | 26 => "p",
        21 => "ng",
        _ => "",
    }
}

/// The final consonant `t` of one syllable meeting the initial `l` (and
/// vowel `v`) of the next, as spelt: (end of the first, start of the next).
fn meet(t: usize, l: usize, v: usize) -> (&'static str, &'static str) {
    if l == L_SILENT {
        // The final consonant moves over to the vowel; ㄷ ㅌ before 이
        // become ㅈ ㅊ.
        return match t {
            7 if v == V_I => ("", "j"),
            25 if v == V_I => ("", "ch"),
            13 if v == V_I => ("l", "ch"),
            1 => ("", "g"),
            2 => ("", "kk"),
            3 => ("k", "s"),
            4 | 6 => ("", "n"),
            5 => ("n", "j"),
            7 => ("", "d"),
            8 | 15 => ("", "r"),
            9 => ("l", "g"),
            10 => ("l", "m"),
            11 => ("l", "b"),
            12 => ("l", "s"),
            13 => ("l", "t"),
            14 => ("l", "p"),
            16 => ("", "m"),
            17 => ("", "b"),
            18 => ("p", "s"),
            19 => ("", "s"),
            20 => ("", "ss"),
            21 => ("ng", ""),
            22 => ("", "j"),
            23 => ("", "ch"),
            24 => ("", "k"),
            25 => ("", "t"),
            26 => ("", "p"),
            _ => ("", ""),
        };
    }
    if l == L_H {
        // ㄱ ㄷ ㅂ ㅈ meeting ㅎ are aspirated.
        return match t {
            0 => ("", "h"),
            1 | 2 | 24 => ("", "k"),
            9 => ("l", "k"),
            7 | 25 if v == V_I => ("", "ch"),
            22 | 23 => ("", "ch"),
            7 | 19 | 20 | 25 => ("", "t"),
            14 | 17 | 18 | 26 => ("", "p"),
            11 => ("l", "p"),
            6 => ("n", "h"),
            15 => ("l", "h"),
            27 => ("", "h"),
            _ => (coda(t), "h"),
        };
    }
    if matches!(t, 6 | 15 | 27) {
        // ㅎ before ㄱ ㄷ ㅈ aspirates them, before ㄴ becomes ㄴ.
        let kept = match t {
            6 => "n",
            15 => "l",
            _ => "",
        };
        return match l {
            L_G => (kept, "k"),
            L_D => (kept, "t"),
            L_J => (kept, "ch"),
            L_S => (kept, "s"),
            L_N if t == 15 => ("l", "l"),
            L_N => ("n", "n"),
            _ => (coda(t), ONSET[l]),
        };
    }
    let sound = coda(t);
    if l == L_R {
        return match sound {
            "" => ("", "r"),
            "n" | "l" => ("l", "l"),
            "m" | "p" => ("m", "n"),
            "ng" | "k" => ("ng", "n"),
            _ => ("n", "n"),
        };
    }
    if l == L_N && sound == "l" {
        return ("l", "l");
    }
    if l == L_N || l == L_M {
        // A stop before a nasal becomes a nasal.
        let nasal = match sound {
            "k" => "ng",
            "t" => "n",
            "p" => "m",
            other => other,
        };
        return (nasal, ONSET[l]);
    }
    (sound, ONSET[l])
}

/// A line with Korean in it, in Revised Romanization. Within a word (text
/// between spaces) the sound changes between syllables are spelt; each
/// syllable is one piece, so the line lights up with the words.
pub fn korean(line: &str) -> Reading {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Builder::default();
    let mut i = 0;
    while i < chars.len() {
        if is_hangul(chars[i]) {
            let start = i;
            while i < chars.len() && is_hangul(chars[i]) {
                i += 1;
            }
            let jamo: Vec<(usize, usize, usize)> = chars[start..i]
                .iter()
                .map(|c| {
                    let s = *c as usize - 0xAC00;
                    (s / 588, (s % 588) / 28, s % 28)
                })
                .collect();
            let mut onset: &str = ONSET[jamo[0].0];
            for (k, &(_, v, t)) in jamo.iter().enumerate() {
                let (end, next) = match jamo.get(k + 1) {
                    Some(&(l, nv, _)) => meet(t, l, nv),
                    None => (coda(t), ""),
                };
                out.push(&format!("{onset}{}{end}", VOWEL[v]), (start + k, start + k + 1), k == 0);
                onset = next;
            }
        } else if let Some(end) = other_word(&chars, i) {
            out.push(&chars[i..end].iter().collect::<String>(), (i, end), true);
            i = end;
        } else {
            i += 1;
        }
    }
    out.done()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(r: &Reading) -> Vec<(String, (u32, u32))> {
        r.pieces.iter().map(|p| (r.text.chars().skip(p.text.0 as usize).take((p.text.1 - p.text.0) as usize).collect(), p.source)).collect()
    }

    #[test]
    fn korean_revised_romanization() {
        let examples = [
            // Examples given with the official rules (국어의 로마자 표기법).
            ("백마", "baengma"),
            ("종로", "jongno"),
            ("왕십리", "wangsimni"),
            ("별내", "byeollae"),
            ("신라", "silla"),
            ("해돋이", "haedoji"),
            ("같이", "gachi"),
            ("굳히다", "guchida"),
            ("좋고", "joko"),
            ("놓다", "nota"),
            ("잡혀", "japyeo"),
            ("낳지", "nachi"),
            ("압구정", "apgujeong"),
            ("낙동강", "nakdonggang"),
            ("합덕", "hapdeok"),
            ("팔당", "paldang"),
            ("울산", "ulsan"),
            ("구미", "gumi"),
            ("영동", "yeongdong"),
            ("백암", "baegam"),
            ("옥천", "okcheon"),
            ("월곶", "wolgot"),
            ("벚꽃", "beotkkot"),
            ("한밭", "hanbat"),
            ("설악", "seorak"),
            ("칠곡", "chilgok"),
            ("임실", "imsil"),
            ("울릉", "ulleung"),
            ("대관령", "daegwallyeong"),
            ("의정부", "uijeongbu"),
            // Words of songs.
            ("안녕하세요", "annyeonghaseyo"),
            ("사랑해", "saranghae"),
            ("감사합니다", "gamsahamnida"),
            ("읽어", "ilgeo"),
            ("좋아", "joa"),
            ("있어", "isseo"),
            ("앉아", "anja"),
            ("없어", "eopseo"),
            ("맛있다", "masitda"),
            ("국물", "gungmul"),
            ("꽃말", "kkonmal"),
            ("설날", "seollal"),
            ("몰라", "molla"),
            ("한국어", "hangugeo"),
            ("싫어", "sireo"),
            ("많다", "manta"),
            ("놓는", "nonneun"),
        ];
        for (hangul, expected) in examples {
            assert_eq!(korean(hangul).text, expected, "{hangul}");
        }
        // Words are romanised apart; other text is kept, punctuation left out.
        assert_eq!(korean("너를 사랑해, baby!").text, "neoreul saranghae baby");
    }

    #[test]
    fn korean_pieces_follow_the_syllables() {
        let r = korean("음악 좋아");
        assert_eq!(r.text, "eumak joa");
        assert_eq!(said(&r), [("eu".to_string(), (0, 1)), ("mak".to_string(), (1, 2)), ("jo".to_string(), (3, 4)), ("a".to_string(), (4, 5))]);
    }

    #[test]
    fn kana_to_romaji() {
        let r = |s: &str| romaji(&s.chars().collect::<Vec<_>>(), &[]).0;
        assert_eq!(r("さよなら"), "sayonara");
        assert_eq!(r("きょう"), "kyou");
        assert_eq!(r("しゃしん"), "shashin");
        assert_eq!(r("ちょっと"), "chotto");
        assert_eq!(r("まっちゃ"), "matcha");
        assert_eq!(r("がっこう"), "gakkou");
        assert_eq!(r("ラーメン"), "raamen");
        assert_eq!(r("ファイト"), "faito");
        assert_eq!(r("パーティー"), "paatii");
        assert_eq!(r("ヴァイオリン"), "vaiorin");
        assert_eq!(r("じゅう"), "juu");
        assert_eq!(r("つづく"), "tsuzuku");
        assert_eq!(r("きんえん"), "kin'en");
        assert_eq!(r("ほんや"), "hon'ya");
        assert_eq!(r("を"), "o");
        assert_eq!(r("あっ"), "a");
        let (text, starts) = romaji(&"きゃっと".chars().collect::<Vec<_>>(), &[]);
        assert_eq!(text, "kyatto");
        // The doubled consonant is written with the kana after the small tsu.
        assert_eq!(starts, [0, 0, 3, 3, 6]);
    }

    #[test]
    fn japanese_readings_are_aligned_onto_the_text() {
        let line = "君の名は。今日は晴れ";
        assert_eq!(japanese_queries(line), ["君の名は", "今日は晴れ"]);
        let r = japanese(line, &[Some("きみのなは".into()), Some("きょうははれ".into())]);
        assert_eq!(r.text, "kimi no na wa kyou wa hare");
        let piece = |source: (u32, u32)| said(&r).into_iter().find(|p| p.1 == source).map(|p| p.0);
        assert_eq!(piece((0, 1)).as_deref(), Some("kimi"));
        assert_eq!(piece((1, 2)).as_deref(), Some("no"));
        assert_eq!(piece((5, 7)).as_deref(), Some("kyou"));
        assert_eq!(piece((8, 9)).as_deref(), Some("ha"));
        assert_eq!(piece((9, 10)).as_deref(), Some("re"));
        // Kana-only text needs no input method; katakana and words in other
        // scripts are read as they are.
        assert!(japanese_queries("ありがとう ラーメン OK").is_empty());
        assert_eq!(japanese("ありがとう ラーメン OK", &[]).text, "arigatou raamen OK");
        // Okurigana: the kanji takes only its part.
        assert_eq!(japanese("見つめる気持ち", &[Some("みつめるきもち".into())]).text, "mitsumeru kimochi");
        // No reading for a kanji run, or one that does not fit the text: no
        // rōmaji for the line at all, rather than a guess or bits of it.
        assert_eq!(japanese("私の歌", &[None]), Reading::default());
        assert_eq!(japanese("夢を見た", &[Some("ゆめ".into())]), Reading::default());
        assert_eq!(japanese("ありがとう 私の歌", &[None]), Reading::default());
    }

    #[test]
    fn japanese_particles_are_read_as_particles_and_stand_apart() {
        let read = |line: &str, readings: &[&str]| japanese(line, &readings.iter().map(|r| Some(r.to_string())).collect::<Vec<_>>()).text;
        // After a kanji word, also with more kana after the particle.
        assert_eq!(read("僕はいつも", &["ぼくはいつも"]), "boku wa itsumo");
        assert_eq!(read("君がいない", &["きみがいない"]), "kimi ga inai");
        assert_eq!(read("夢へ行こう", &["ゆめへいこう"]), "yume e ikou");
        assert_eq!(read("今日は晴れ", &["きょうははれ"]), "kyou wa hare");
        assert_eq!(read("君のことが好き", &["きみのことがすき"]), "kimi no koto ga suki");
        assert_eq!(read("見てはいけない", &["みてはいけない"]), "mite wa ikenai");
        assert_eq!(read("本を読む", &["ほんをよむ"]), "hon o yomu");
        assert_eq!(read("君にも", &["きみにも"]), "kimi ni mo");
        // Kana that belong to the word before them.
        assert_eq!(read("上がる", &["あがる"]), "agaru");
        assert_eq!(read("冷やす", &["ひやす"]), "hiyasu");
        assert_eq!(read("撫でる", &["なでる"]), "naderu");
        assert_eq!(read("花や鳥", &["はなやとり"]), "hana ya tori");
        // Kana alone: at the end of a word, after a common word, after
        // another particle or a katakana word.
        assert_eq!(read("わたしは うたう", &[]), "watashi wa utau");
        assert_eq!(read("これは ゆめ", &[]), "kore wa yume");
        assert_eq!(read("これはゆめ", &[]), "kore wa yume");
        assert_eq!(read("きみがすき", &[]), "kimi ga suki");
        assert_eq!(read("どこへ", &[]), "doko e");
        assert_eq!(read("ではない", &[]), "de wa nai");
        assert_eq!(read("キミのこえ", &[]), "kimi no koe");
        assert_eq!(read("ロックはいい", &[]), "rokku wa ii");
        // Not particles: a word starting with one, laughter, set phrases.
        assert_eq!(read("はなび", &[]), "hanabi");
        assert_eq!(read("へや", &[]), "heya");
        assert_eq!(read("ははは", &[]), "hahaha");
        assert_eq!(read("こんにちは", &[]), "konnichiwa");
        assert_eq!(read("ドキッと", &[]), "dokitto");
        assert_eq!(read("ありがとう", &[]), "arigatou");
        assert_eq!(read("ほしが ゆめに", &[]), "hoshi ga yume ni");
        assert_eq!(read("まちがい", &[]), "machigai");
        assert_eq!(read("こいでゆく", &[]), "koideyuku");
        // The pieces still say which characters they read.
        let r = japanese("僕はいつも", &[Some("ぼくはいつも".into())]);
        assert_eq!(said(&r), [("boku".to_string(), (0, 1)), ("wa".to_string(), (1, 2)), ("itsumo".to_string(), (2, 5))]);
    }

    #[test]
    fn chinese_lines_take_one_syllable_per_character() {
        let line = "我爱你 baby，2024年！";
        assert_eq!(chinese_query(line), "我爱你年");
        // Traditional is asked for in Simplified, a character for each.
        assert_eq!(chinese_query("銀行行長，唱著歌 還在"), "银行行长唱着歌还在");
        let syllables: Vec<String> = ["wǒ", "ài", "nǐ", "nián"].iter().map(|s| s.to_string()).collect();
        let r = chinese(line, &syllables).unwrap();
        assert_eq!(r.text, "wǒ ài nǐ baby 2024 nián");
        assert_eq!(r.pieces[3].source, (4, 8));
        assert_eq!(r.pieces[5].source, (13, 14));
        assert_eq!(chinese(line, &syllables[..3]), None, "a syllable short");
    }

    #[test]
    fn the_language_of_a_song() {
        assert_eq!(script_of(["把晚风折成一只纸船", "顺着灯火慢慢地划"]), Some(Script::Chinese));
        assert_eq!(script_of(["君の名は", "東京の空"]), Some(Script::Japanese));
        assert_eq!(script_of(["사랑해 너를", "baby"]), Some(Script::Korean));
        assert_eq!(script_of(["Twinkle twinkle little star"]), None);
        // One の among many Chinese characters is not Japanese.
        assert_eq!(script_of(["我的心の歌声在每一个夜晚都轻轻地唱着那首我们一起写下的歌谣你可听见吗"]), Some(Script::Chinese));
    }
}
