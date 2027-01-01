//! Which written Chinese the user reads, and putting what the models write
//! into it (`ams_sing::hanzi` converts). A recogniser and a text model
//! answer in Simplified whatever they are asked; their words are converted
//! once, where they come in, so that everything made from them afterwards
//! (the editor, the title, the draft, tags, LRC and MIDI files) is in the
//! right script. Words the user typed or imported are never converted.

use crate::lang::{self, Lang};
use ams_sing::hanzi::{self, Form};

/// Lyric language codes: written Chinese has two, as the user picks them.
/// The models know only `zh` ([`model_code`]).
pub(crate) const SIMPLIFIED: &str = "zh";
pub(crate) const TRADITIONAL: &str = "zh-hant";
pub(crate) const CANTONESE: &str = "yue";

/// The code a model is told.
pub(crate) fn model_code(code: &str) -> &str {
    if code == TRADITIONAL { SIMPLIFIED } else { code }
}

/// The script of the Chinese in `text`, true for Traditional; `None` for
/// what is written in Japanese or Korean, where 夢 and 東 say nothing.
pub(crate) fn is_traditional(text: &str) -> Option<bool> {
    match ams_infer::compose::guess_language(text) {
        Some("ja" | "ko") => None,
        _ => hanzi::is_traditional(text),
    }
}

/// The region Windows is set to, as `zh-TW` or `en-US`.
fn locale() -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultLocaleName(name: *mut u16, len: i32) -> i32;
        }
        let mut name = [0u16; 85];
        // SAFETY: writes at most the 85 units it is told of.
        let len = unsafe { GetUserDefaultLocaleName(name.as_mut_ptr(), name.len() as i32) };
        return String::from_utf16_lossy(&name[..(len.max(1) - 1) as usize]);
    }
    #[cfg(not(windows))]
    std::env::var("LANG").unwrap_or_default()
}

/// The script for Chinese words in the lyric language `code` (empty or
/// `auto` when the user left it open); `None` for other languages, and when
/// nothing tells: then the words stay as the model wrote them.
///
/// What was picked counts first. Cantonese is Traditional as in Hong Kong,
/// but Simplified for a Simplified interface, as Guangdong writes it. Left
/// open, it is Traditional when the interface is, or when `sample` (what
/// the user wrote) is; then what the interface or the region says.
fn form_for(code: &str, interface: Lang, locale: &str, sample: &str) -> Option<Form> {
    let region = Lang::from_locale(locale);
    let locale = locale.to_ascii_lowercase();
    let here = if ["-hk", "-mo"].iter().any(|t| locale.contains(t)) { Form::HongKong } else { Form::Taiwan };
    match code {
        SIMPLIFIED => Some(Form::Simplified),
        TRADITIONAL => Some(here),
        CANTONESE if interface == Lang::ZhHans => Some(Form::Simplified),
        CANTONESE => Some(Form::HongKong),
        "" | "auto" | "unknown" => match (is_traditional(sample), interface, region) {
            (Some(true), _, _) | (_, Lang::ZhHant, _) => Some(here),
            (Some(false), _, _) | (_, Lang::ZhHans, _) => Some(Form::Simplified),
            (_, _, Some(Lang::ZhHant)) => Some(here),
            (_, _, Some(Lang::ZhHans)) => Some(Form::Simplified),
            _ => None,
        },
        _ => None,
    }
}

/// [`form_for`] with the interface language and the region in use.
pub(crate) fn form(code: &str, sample: &str) -> Option<Form> {
    form_for(code, lang::current(), &locale(), sample)
}

/// The code of written Chinese the user reads: for a language that was
/// guessed as plain `zh`.
pub(crate) fn code(sample: &str) -> &'static str {
    if form("", sample).is_some_and(Form::traditional) { TRADITIONAL } else { SIMPLIFIED }
}

/// The code for the language of `words`, as far as they tell: Chinese by
/// the script they are in, Latin letters by the commonest words.
pub(crate) fn code_of(words: &str) -> Option<&'static str> {
    script_code(words).or_else(|| ams_sing::letters::language_of(words))
}

/// [`code_of`] from the characters alone.
pub(crate) fn script_code(words: &str) -> Option<&'static str> {
    match ams_infer::compose::guess_language(words)? {
        SIMPLIFIED => Some(match hanzi::is_traditional(words) {
            Some(true) => TRADITIONAL,
            Some(false) => SIMPLIFIED,
            None => code(""),
        }),
        code => Some(code),
    }
}

/// Text of the app's own that is not in the tables (what the lyric box says
/// for an empty description, the website's notes on an update): written in
/// Simplified, read in the script of the interface.
pub(crate) fn own(text: &str) -> String {
    own_for(text, lang::current())
}

pub(crate) fn own_for(text: &str, interface: Lang) -> String {
    match form_for(TRADITIONAL, interface, &locale(), "") {
        Some(form) if interface == Lang::ZhHant => hanzi::convert(text, form),
        _ => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_picked_decides_then_the_interface_then_the_region() {
        use Form::{HongKong, Simplified, Taiwan};
        use Lang::{En, Ja, ZhHans, ZhHant};
        for (code, interface, locale, sample, wanted) in [
            // Picked in the menu.
            (TRADITIONAL, ZhHans, "zh-CN", "", Some(Taiwan)),
            (SIMPLIFIED, ZhHant, "zh-TW", "妳還在", Some(Simplified)),
            (TRADITIONAL, En, "zh-HK", "", Some(HongKong)),
            (CANTONESE, ZhHant, "zh-TW", "", Some(HongKong)),
            (CANTONESE, En, "en-US", "", Some(HongKong)),
            (CANTONESE, ZhHans, "zh-CN", "", Some(Simplified)),
            ("en", ZhHant, "zh-TW", "", None),
            ("ja", ZhHant, "zh-TW", "", None),
            // Left open.
            ("", ZhHant, "zh-TW", "", Some(Taiwan)),
            ("auto", ZhHant, "zh-MO", "", Some(HongKong)),
            ("auto", ZhHant, "en-US", "写一首歌", Some(Taiwan)),
            ("auto", ZhHans, "zh-CN", "", Some(Simplified)),
            ("", ZhHans, "zh-CN", "寫一首關於雨的歌", Some(Taiwan)),
            ("", En, "en-US", "寫一首關於雨的歌", Some(Taiwan)),
            ("", En, "en-US", "写一首关于雨的歌", Some(Simplified)),
            ("auto", En, "zh-TW", "", Some(Taiwan)),
            ("auto", Ja, "zh-CN", "", Some(Simplified)),
            ("auto", En, "en-US", "", None),
            // What is written in Japanese or Korean says nothing about it.
            ("", ZhHans, "zh-CN", "夢の歌、夜の東京", Some(Simplified)),
            ("auto", ZhHans, "zh-CN", "國會 국회", Some(Simplified)),
            ("", ZhHant, "zh-TW", "会社の歌", Some(Taiwan)),
            ("", En, "en-US", "夢の歌、夜の東京", None),
        ] {
            assert_eq!(form_for(code, interface, locale, sample), wanted, "{code:?} {interface:?} {locale} {sample:?}");
        }
    }

    #[test]
    fn the_apps_own_words_follow_the_interface() {
        let text = "修复了后台录音的问题";
        assert_eq!(own_for(text, Lang::ZhHant), "修復了後臺錄音的問題".replace('臺', "台"));
        assert_eq!(own_for(text, Lang::ZhHans), text);
        assert_eq!(own_for(text, Lang::Ja), text);
    }

    #[test]
    fn models_are_told_chinese_whichever_script_was_picked() {
        assert_eq!((model_code(TRADITIONAL), model_code(SIMPLIFIED), model_code(CANTONESE), model_code("auto")), ("zh", "zh", "yue", "auto"));
        assert_eq!(code_of("夜裡的燈火"), Some(TRADITIONAL));
        assert_eq!(code_of("夜里的灯火"), Some(SIMPLIFIED));
        assert_eq!(code_of("夜の灯り"), Some("ja"));
        assert_eq!(code_of("lantern"), None);
        assert!(locale().is_ascii());
    }
}
