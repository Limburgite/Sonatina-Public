//! What tells the language of a lyric: the characters it is written with
//! and, for the languages in Latin letters, its commonest words. And the
//! characters a language is ordinarily written with, for asking a text
//! model for that language only.

use ams_infer::compose::guess_language;
use std::sync::OnceLock;

/// Common short words of the languages in Latin letters that lyrics are
/// offered in. Italian and Dutch are here only so as not to be taken for
/// one of the others.
const WORDS: [(&str, &str); 7] = [
    ("en", "the and to of in is you my i it that we me your on with for are was be this not all but so where when will from our no they their as at her his she he like just there have has never a an what"),
    ("es", "el la los las de que y en un una es mi tu se no con por para del al lo me te su como más pero sin yo está cuando donde sobre ya hay si todo sus mis nos eres soy fue"),
    ("fr", "le la les des et est un une dans je tu il elle que qui ne pas de du au aux mon ma mes ton ta tes son sa ses nous vous sur pour avec en se ce cette plus où comme mais sans sont ai y"),
    ("de", "der die das und ist ich du ein eine in den dem nicht mit von zu im auf wir mein dein sie er es so wie nur noch durch wenn aber kein für am sind war mich dich mir dir hat habe bin über aus um bei einen einem nach"),
    ("pt", "o a os as de que e em um uma é meu minha teu seu sua não com por para do da dos das no na nos nas se eu você me te como mais mas sem quando onde sobre já há tudo sou foi ao à está"),
    ("it", "il lo la gli le di che e in un una è mio tuo non con per del della nel nella si io ma come più sono ci sul alla dei"),
    ("nl", "de het een en is van in ik je niet met op te dat die voor zijn we mijn jouw maar als naar door ook nog aan er wij was hij zij om bij"),
];

/// For each of [`WORDS`], the share of `text`'s words that are among its
/// commonest ones, the highest first; and how many words there are.
fn shares(text: &str) -> (Vec<(&'static str, f32)>, usize) {
    static LISTS: OnceLock<Vec<(&'static str, Vec<&'static str>)>> = OnceLock::new();
    let lists = LISTS.get_or_init(|| WORDS.iter().map(|(code, words)| (*code, words.split(' ').collect())).collect());
    let mut in_tag = false;
    let text: String = text.to_lowercase().chars().map(|c| {
        // Section tags such as [verse] are not lyrics.
        match c { '[' => in_tag = true, ']' => in_tag = false, _ => {} }
        if in_tag { ' ' } else { c }
    }).collect();
    let words: Vec<&str> = text.split(|c: char| !c.is_alphabetic()).filter(|w| !w.is_empty()).collect();
    let mut found: Vec<_> = lists.iter()
        .map(|(code, list)| (*code, words.iter().filter(|w| list.contains(w)).count() as f32 / words.len().max(1) as f32))
        .collect();
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    (found, words.len())
}

/// The language of a lyric: from the writing system, or for Latin letters
/// from its commonest words. `None` when that does not tell (a few words
/// only, or a language that is not among those above).
pub fn language_of(text: &str) -> Option<&'static str> {
    if let Some(code) = guess_language(text) {
        return Some(code);
    }
    let (found, words) = shares(text);
    let ((code, first), (_, second)) = (found[0], found[1]);
    (words >= 6 && first >= 0.2 && first >= second * 1.3 && !matches!(code, "it" | "nl")).then_some(code)
}

/// Whether a text model's answer is in the language it was asked for.
/// Milder than [`language_of`]: a verse has few of the common words, but no
/// other language may have more of them.
pub fn is_in(text: &str, language: &str) -> bool {
    match language {
        "zh" | "yue" => guess_language(text) == Some("zh") && !text.chars().any(|c| is_kana(c) || is_hangul(c)),
        // A character only Simplified Chinese has is never Japanese.
        "ja" => guess_language(text) == Some("ja") && kanji_only(text),
        "ko" => guess_language(text) == Some("ko") && !text.chars().any(|c| is_kana(c) || is_han(c)),
        _ => {
            if text.chars().any(|c| c.is_alphabetic() && !is_latin(c)) {
                return false;
            }
            let (found, _) = shares(text);
            let own = found.iter().find(|(code, _)| *code == language).map_or(0.0, |(_, share)| *share);
            own >= 0.15 && own >= found[0].1
        }
    }
}

fn is_han(c: char) -> bool { matches!(c as u32, 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF) }
fn is_kana(c: char) -> bool { matches!(c as u32, 0x3041..=0x30FA | 0x31F0..=0x31FF) }
fn is_hangul(c: char) -> bool { matches!(c as u32, 0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3131..=0x318E) }
fn is_latin(c: char) -> bool { matches!(c as u32, 0..=0x24F | 0x1E00..=0x1EFF) }

/// The two bytes of `c` in an older encoding that has it.
fn coded(encoding: &'static encoding_rs::Encoding, c: char) -> Option<(u8, u8)> {
    let mut bytes = [0u8; 4];
    let (coded, _, unknown) = encoding.encode(c.encode_utf8(&mut bytes));
    match *coded {
        [a, b] if !unknown => Some((a, b)),
        _ => None,
    }
}

/// A character of the Japanese standard set (JIS X 0208).
pub fn is_kanji(c: char) -> bool {
    is_han(c) && coded(encoding_rs::SHIFT_JIS, c).is_some_and(|b| b >= (0x88, 0x9F) && b <= (0xEA, 0xA4))
}

/// A character Japanese has and no written Chinese: in the Japanese
/// standard, but in neither the Simplified nor the Traditional one.
pub fn japanese_only(c: char) -> bool {
    is_kanji(c) && coded(encoding_rs::BIG5, c).is_none()
        && !coded(encoding_rs::GBK, c).is_some_and(|(a, b)| (0xB0..=0xF7).contains(&a) && b >= 0xA1)
}

/// Whether a text's Chinese characters are all used in Japanese as well.
pub fn kanji_only(text: &str) -> bool {
    text.chars().all(|c| !is_han(c) || is_kanji(c))
}

/// The characters a language is ordinarily written with, put together as
/// the inside of a character class (`一丁-七`): the 2,965 commoner kanji of
/// the Japanese standard, the 2,350 syllables of the Korean one, and for
/// Chinese the 6,763 of the Simplified one with those Cantonese adds.
/// `None` for the languages in Latin letters.
pub fn class_of(language: &str) -> Option<&'static str> {
    static CLASSES: [OnceLock<String>; 3] = [OnceLock::new(), OnceLock::new(), OnceLock::new()];
    let class = |low: u32, high: u32, used: &dyn Fn(char) -> bool| {
        let mut out = String::new();
        let mut run: Option<(char, char)> = None;
        let mut close = |run: Option<(char, char)>| if let Some((a, b)) = run {
            out.push(a);
            if b as u32 > a as u32 + 1 { out.push('-'); }
            if b != a { out.push(b); }
        };
        for c in (low..=high).filter_map(char::from_u32).filter(|c| used(*c)) {
            run = match run {
                Some((a, b)) if c as u32 == b as u32 + 1 => Some((a, c)),
                done => { close(done); Some((c, c)) }
            };
        }
        close(run);
        out
    };
    Some(match language {
        "ja" => CLASSES[0].get_or_init(|| class(0x4E00, 0x9FFF, &|c| coded(encoding_rs::SHIFT_JIS, c).is_some_and(|b| b >= (0x88, 0x9F) && b <= (0x98, 0x72)))),
        "ko" => CLASSES[1].get_or_init(|| class(0xAC00, 0xD7A3, &|c| coded(encoding_rs::EUC_KR, c).is_some_and(|(a, b)| (0xB0..=0xC8).contains(&a) && b >= 0xA1))),
        "zh" | "yue" => CLASSES[2].get_or_init(|| {
            class(0x4E00, 0x9FFF, &|c| "嘅喺咗冇佢哋嚟唔咁啲嘢攞瞓嗰諗谂攰畀嘞啫嗮噉哂嗌搵揾孭嘥".contains(c)
                || coded(encoding_rs::GBK, c).is_some_and(|(a, b)| (0xB0..=0xF7).contains(&a) && b >= 0xA1))
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINES: [(&str, &str); 8] = [
        ("zh", "雨夜的车站 我还在等"), ("ja", "雨の夜の駅でまだ待っている"), ("ko", "비 오는 밤 역에서 아직 기다려"),
        ("en", "I am still waiting for you at the station in the rain"),
        ("es", "Todavía te espero en la estación bajo la lluvia y no sé por qué"),
        ("fr", "Je t'attends encore à la gare sous la pluie et je ne sais pas où tu es"),
        ("de", "Ich warte noch immer am Bahnhof auf dich und der Regen hört nicht auf"),
        ("pt", "Ainda te espero na estação com a chuva e não sei quando você vem"),
    ];

    #[test]
    fn each_language_is_told_from_the_others() {
        for (code, line) in LINES {
            assert_eq!(language_of(line), Some(code), "{line}");
            assert_eq!(language_of(&format!("[verse]\n{line}\n[chorus]")), Some(code), "{line}");
            for (other, _) in LINES {
                assert_eq!(is_in(line, other), code == other, "{line} as {other}");
            }
        }
        // Too little to tell, or none of ours.
        for text in ["", "lantern", "Oh oh oh baby", "warm acoustic pop, soft voice, 90 BPM, piano", "Ti aspetto ancora alla stazione con la pioggia e non so perché", "Ik wacht nog op het station in de regen en je bent er niet"] {
            assert_eq!(language_of(text), None, "{text}");
        }
        // Simplified characters among kana are not Japanese.
        assert!(!is_in("车站の雨の夜", "ja") && is_in("駅の雨の夜", "ja"));
        assert!(kanji_only("東京夜景") && !kanji_only("东京夜景"));
    }

    #[test]
    fn the_classes_hold_the_standard_sets() {
        let count = |language: &str| {
            let chars: Vec<char> = class_of(language).unwrap().chars().collect();
            chars.iter().enumerate().map(|(i, c)| if *c == '-' { chars[i + 1] as i64 - chars[i - 1] as i64 - 1 } else { 1 }).sum::<i64>()
        };
        assert_eq!((count("ja"), count("ko")), (2965, 2350));
        assert!((6763..6790).contains(&count("zh")), "{}", count("zh"));
        assert_eq!(class_of("en"), None);
    }
}
