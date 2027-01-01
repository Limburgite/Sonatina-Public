//! Interface languages.
//!
//! The text in the source is Simplified Chinese. Everything shown to the
//! user goes through [`tr`] (fixed text) or `tf!` (text with values in it),
//! which look the Chinese up in the table of the language in use; the
//! tables are in `lang/`. A test checks that every text used in the source
//! has an entry in every table and that the values named in it match.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

mod de;
mod en;
mod es;
mod fr;
mod ja;
mod ko;
mod pt;
mod zh_hant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    ZhHans,
    ZhHant,
    En,
    Ja,
    Ko,
    Es,
    Fr,
    De,
    /// Portuguese as written in Brazil.
    Pt,
}

impl Lang {
    pub const ALL: [Lang; 9] = [Lang::ZhHans, Lang::ZhHant, Lang::En, Lang::Ja, Lang::Ko, Lang::Es, Lang::Fr, Lang::De, Lang::Pt];

    /// The tag stored in the settings.
    pub fn code(self) -> &'static str {
        match self {
            Lang::ZhHans => "zh-Hans",
            Lang::ZhHant => "zh-Hant",
            Lang::En => "en",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::De => "de",
            Lang::Pt => "pt-BR",
        }
    }

    /// The language's name in itself, for the menu.
    pub fn name(self) -> &'static str {
        match self {
            Lang::ZhHans => "简体中文",
            Lang::ZhHant => "繁體中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::Es => "Español",
            Lang::Fr => "Français",
            Lang::De => "Deutsch",
            Lang::Pt => "Português (Brasil)",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        Lang::ALL.into_iter().find(|l| l.code().eq_ignore_ascii_case(code))
    }

    /// From a locale name such as `zh_TW.UTF-8`, `en-GB` or `ja`.
    pub fn from_locale(locale: &str) -> Option<Lang> {
        let lower = locale.to_ascii_lowercase().replace('_', "-");
        let language = lower.split(['-', '.']).next().unwrap_or("");
        Some(match language {
            "zh" if lower.contains("hans") => Lang::ZhHans,
            "zh" if ["-tw", "-hk", "-mo", "hant"].iter().any(|t| lower.contains(t)) => Lang::ZhHant,
            "zh" => Lang::ZhHans,
            "en" => Lang::En,
            "ja" => Lang::Ja,
            "ko" => Lang::Ko,
            "es" => Lang::Es,
            "fr" => Lang::Fr,
            "de" => Lang::De,
            "pt" => Lang::Pt,
            _ => return None,
        })
    }

    /// The language the system's interface is in, when it is one of ours;
    /// English otherwise.
    pub fn system() -> Lang {
        #[cfg(windows)]
        {
            #[link(name = "kernel32")]
            extern "system" {
                fn GetUserDefaultUILanguage() -> u16;
            }
            // SAFETY: takes no arguments and only returns a language id.
            let id = unsafe { GetUserDefaultUILanguage() };
            let (primary, sub) = (id & 0x3ff, id >> 10);
            match primary {
                // Taiwan, Hong Kong and Macao write Traditional; 0x1f is
                // Traditional Chinese without a region.
                0x04 => return if matches!(sub, 0x01 | 0x03 | 0x05 | 0x1f) { Lang::ZhHant } else { Lang::ZhHans },
                0x09 => return Lang::En,
                0x11 => return Lang::Ja,
                0x12 => return Lang::Ko,
                0x0a => return Lang::Es,
                0x0c => return Lang::Fr,
                0x07 => return Lang::De,
                0x16 => return Lang::Pt,
                _ => {}
            }
        }
        ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|v| std::env::var(v).ok()).find_map(|v| Lang::from_locale(&v)).unwrap_or(Lang::En)
    }

    /// The language a settings value stands for; `auto` follows the system.
    pub fn resolve(setting: &str) -> Lang {
        Lang::from_code(setting).unwrap_or_else(Lang::system)
    }

    fn table(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Lang::ZhHans => &[],
            Lang::ZhHant => zh_hant::TABLE,
            Lang::En => en::TABLE,
            Lang::Ja => ja::TABLE,
            Lang::Ko => ko::TABLE,
            Lang::Es => es::TABLE,
            Lang::Fr => fr::TABLE,
            Lang::De => de::TABLE,
            Lang::Pt => pt::TABLE,
        }
    }

    fn lookup(self) -> &'static HashMap<&'static str, &'static str> {
        static MAPS: [OnceLock<HashMap<&'static str, &'static str>>; 9] = [const { OnceLock::new() }; 9];
        MAPS[self as usize].get_or_init(|| self.table().iter().copied().collect())
    }

    /// `source` in this language; the source itself where the table has
    /// nothing, so a gap shows as Chinese rather than as nothing.
    pub fn text(self, source: &'static str) -> &'static str {
        self.lookup().get(source).copied().unwrap_or(source)
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// For tests: written by one that changes the language, read by those that
/// look for a text on the screen.
#[cfg(test)]
pub static IN_USE: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// For a test that changes the language: alone, once nobody reads. It does
/// not queue for the lock: a test that holds it for reading and asks for it
/// again would wait behind the queue, and the queue for that test.
#[cfg(test)]
pub fn alone() -> std::sync::RwLockWriteGuard<'static, ()> {
    loop {
        match IN_USE.try_write() {
            Ok(guard) => return guard,
            Err(std::sync::TryLockError::Poisoned(e)) => return e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
}

pub fn set(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

pub fn current() -> Lang {
    Lang::ALL[CURRENT.load(Ordering::Relaxed) as usize % Lang::ALL.len()]
}

/// What goes between two sentences: nothing in Chinese and Japanese, whose
/// full stops already carry the space; a space everywhere else.
pub fn sentence_gap() -> &'static str {
    match current() {
        Lang::ZhHans | Lang::ZhHant | Lang::Ja => "",
        _ => " ",
    }
}

/// Fixed interface text in the language in use.
pub fn tr(source: &'static str) -> &'static str {
    current().text(source)
}

/// Marks interface text in a constant, where [`tr`] cannot be called; the
/// text is passed to `tr` where it is shown.
pub const fn tk(source: &'static str) -> &'static str {
    source
}

/// Whether a language counts `value` in the singular.
fn single(value: &str) -> bool {
    match value.trim_start_matches(['+', '-', '\u{2212}']) {
        "1" => true,
        "0" => current() == Lang::Fr,
        _ => false,
    }
}

/// Put values into a text: every `{name}` is replaced by its value, and
/// `{name|song|songs}` by the first word when the value is one, by the
/// second otherwise. Names without a value are left as they are.
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}').map(|close| (&after[..close], close)) {
            Some((name, close)) => match values.iter().find(|(k, _)| *k == name.split('|').next().unwrap_or(name)) {
                Some((_, value)) => {
                    out.push_str(match name.split('|').collect::<Vec<_>>()[..] {
                        [_, one, many] => if single(value) { one } else { many },
                        _ => *value,
                    });
                    rest = &after[close + 1..];
                }
                None => {
                    out.push('{');
                    rest = after;
                }
            },
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Interface text with values in it: `tf!("已导入 {n} 句歌词。", n = count)`.
/// A translation may put the values in any order.
macro_rules! tf {
    ($source:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::lang::fill($crate::lang::tr($source), &[$((stringify!($name), &($value).to_string())),*])
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn values_go_where_their_names_are() {
        assert_eq!(fill("{b} 之后是 {a}", &[("a", "1"), ("b", "2")]), "2 之后是 1");
        assert_eq!(fill("{a}{a} {未知} {", &[("a", "x")]), "xx {未知} {");
        assert_eq!(fill("没有值", &[]), "没有值");
    }

    #[test]
    fn one_song_is_not_one_songs() {
        let text = "{n} {n|song|songs}, {m} {m|line is|lines are} new";
        for (n, m, wanted) in [("1", "2", "1 song, 2 lines are new"), ("0", "1", "0 songs, 1 line is new"), ("11", "+1", "11 songs, +1 line is new")] {
            assert_eq!(fill(text, &[("n", n), ("m", m)]), wanted);
        }
        // In every table: the count of songs, of one song.
        for lang in Lang::ALL {
            let one = fill(lang.text("{len} 首"), &[("len", "1")]);
            assert!(!["songs", "canciones", "morceaux", "músicas"].iter().any(|many| one.to_lowercase().ends_with(many)), "{one}");
        }
        assert_eq!(fill(Lang::En.text("{len} 首"), &[("len", "1")]), "1 song");
        assert_eq!(fill(Lang::En.text("{len} 首"), &[("len", "2")]), "2 songs");
        assert_eq!(fill(Lang::De.text("{n} 句"), &[("n", "1")]), "1 Zeile");
        assert_eq!(fill(Lang::Es.text("已修复 {n} 个文件，重新打开 Sonatina 后生效。"), &[("n", "1")]), "Se reparó 1 archivo; vuelve a abrir Sonatina para que surta efecto.");
    }

    #[test]
    fn locales_map_to_languages() {
        assert_eq!(Lang::from_locale("zh_TW.UTF-8"), Some(Lang::ZhHant));
        assert_eq!(Lang::from_locale("zh-Hant-HK"), Some(Lang::ZhHant));
        assert_eq!(Lang::from_locale("zh-MO"), Some(Lang::ZhHant));
        assert_eq!(Lang::from_locale("zh_CN"), Some(Lang::ZhHans));
        assert_eq!(Lang::from_locale("zh-Hans-HK"), Some(Lang::ZhHans));
        assert_eq!(Lang::from_locale("es-MX"), Some(Lang::Es));
        assert_eq!(Lang::from_locale("fr_FR"), Some(Lang::Fr));
        assert_eq!(Lang::from_locale("pt_PT.UTF-8"), Some(Lang::Pt));
        assert_eq!(Lang::from_locale("it_IT"), None);
        assert_eq!(Lang::resolve("ko"), Lang::Ko);
        for lang in Lang::ALL {
            assert_eq!(Lang::from_code(lang.code()), Some(lang));
        }
    }

    /// The program's source files, in subfolders too.
    fn source_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                source_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    /// Every text passed to `tr(...)` or `tf!(...)` in the source.
    fn texts_in_source() -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut files = Vec::new();
        source_files(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        for path in files {
            if path.file_name().and_then(|n| n.to_str()) == Some("lang.rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for marker in ["tr(\"", "tf!(\"", "tk(\""] {
                let mut rest = source.as_str();
                while let Some(at) = rest.find(marker) {
                    let body = &rest[at + marker.len()..];
                    // `from_str("…")` is not `tr("…")`.
                    if rest[..at].chars().next_back().map_or(false, |c| c.is_alphanumeric() || c == '_') {
                        rest = body;
                        continue;
                    }
                    // To the closing quote, minding escapes.
                    let mut end = 0;
                    let bytes = body.as_bytes();
                    while end < bytes.len() && bytes[end] != b'"' {
                        end += if bytes[end] == b'\\' { 2 } else { 1 };
                    }
                    found.insert(body[..end].replace("\\\"", "\"").replace("\\n", "\n"));
                    rest = &body[end..];
                }
            }
        }
        found
    }

    /// The values a text asks for. A choice (`{n|song|songs}`) has two words
    /// and goes with a value that is shown as well.
    fn names(text: &str) -> BTreeSet<String> {
        let all = places(text);
        let shown: BTreeSet<_> = all.iter().filter(|name| !name.contains('|')).cloned().collect();
        for choice in all.iter().filter(|name| name.contains('|')) {
            let parts: Vec<_> = choice.split('|').collect();
            assert!(parts.len() == 3 && shown.contains(parts[0]), "{{{choice}}} in: {text}");
        }
        shown
    }

    fn places(text: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = text;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            match after.find('}') {
                Some(close) => {
                    out.insert(after[..close].to_string());
                    rest = &after[close + 1..];
                }
                None => break,
            }
        }
        out
    }

    /// The Traditional interface shows no character that only Simplified
    /// has. A translation may of course name the other script.
    #[test]
    fn traditional_texts_have_no_simplified_characters() {
        use ams_sing::hanzi::{convert, simplified, simplified_only, Form};
        // Right in Taiwan as they are, though OpenCC would write another.
        const RIGHT: [&str; 5] = ["控制台", "游標", "發布", "弦樂", "最多只"];
        let mut problems = Vec::new();
        for (_, text) in Lang::ZhHant.table() {
            let found = simplified_only(text);
            if !found.is_empty() {
                problems.push(format!("{found:?} in: {text}"));
            }
            // Characters both scripts have, in a word that wants another one
            // in Traditional (后面, 一只).
            let text = RIGHT.iter().fold(text.to_string(), |text, word| text.replace(word, "·"));
            let again = convert(&simplified(&text), Form::Taiwan);
            for (at, (here, there)) in text.chars().zip(again.chars()).enumerate() {
                if here != there && simplified(&here.to_string()) == here.to_string() {
                    let around: String = text.chars().skip(at.saturating_sub(4)).take(9).collect();
                    problems.push(format!("{here} should be {there} in: {around}"));
                }
            }
        }
        assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    }

    /// Words of the Mainland that Taiwan has others for (list and
    /// replacements).
    #[test]
    fn traditional_texts_use_the_words_of_taiwan() {
        const MAINLAND: &str = "顯存 內存 說唱 晚上好 幀 電平 安裝包 校驗 渲染 匹配 時長 裁剪 吸附 欠載 豎條 外放 毛刺 跑偏 協議 日語 調節 自檢 閾值 \
            拖動 拖拽 點擊 打開 軟件 硬件 硬盤 磁盤 光盤 視頻 默認 設置 網絡 信息 文件夾 鼠標 屏幕 圖標 菜單 用戶 賬 激活 導入 導出 加載 \
            兼容 粘貼 撤銷 刷新 搜索 登錄 採樣 混響 窗口 運行 優化 實時 線程 進程 服務器 接口 插件 卸載 質量 聲卡 顯卡 話筒";
        let table = Lang::ZhHant.table();
        let found: Vec<_> = table.iter().flat_map(|(_, text)| MAINLAND.split_whitespace().filter(|word| text.contains(word)).map(move |word| format!("{word}: {text}"))).collect();
        assert!(found.is_empty(), "{} texts:\n{}", found.len(), found.join("\n"));
        assert!(table.iter().all(|(_, text)| text.matches("薩克斯").count() == text.matches("薩克斯風").count()));
    }

    #[test]
    fn every_text_is_translated_into_every_language() {
        let texts = texts_in_source();
        assert!(texts.len() > 200, "found only {} texts: the scan is broken", texts.len());
        let mut problems = Vec::new();
        for lang in Lang::ALL.into_iter().filter(|l| *l != Lang::ZhHans) {
            let map = lang.lookup();
            assert_eq!(map.len(), lang.table().len(), "{}: the same text is listed twice", lang.code());
            for text in &texts {
                match map.get(text.as_str()) {
                    None => problems.push(format!("{}: missing: {text}", lang.code())),
                    Some(t) if t.trim().is_empty() => problems.push(format!("{}: empty: {text}", lang.code())),
                    Some(t) if names(t) != names(text) => problems.push(format!("{}: values differ: {text} -> {t}", lang.code())),
                    Some(_) => {}
                }
            }
            for (source, _) in lang.table() {
                if !texts.contains(*source) {
                    problems.push(format!("{}: no longer used: {source}", lang.code()));
                }
            }
        }
        assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    }
}
