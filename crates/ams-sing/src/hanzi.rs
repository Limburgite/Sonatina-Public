//! Simplified and Traditional Chinese.
//!
//! The speech recogniser and the small text model answer in Simplified
//! whatever they are asked, so their Chinese is put into the script the
//! user reads: by phrases first (头发 is 頭髮, 发现 is 發現; the longest
//! phrase of the list wins, unless it would cut a stronger word in two),
//! then by what stands around a character no phrase claims (眼泪都干了 is dry
//! 乾, 你都干了什么 is done 幹), then by characters, then in the forms used in
//! Taiwan or in Hong Kong. Lines in Cantonese have words of their own that
//! count first (系 is 係). The song model, trained mostly on Simplified
//! words, gets them the other way. Every step keeps the number of
//! characters, so times and marks on a line stay where they are.
//!
//! Only call this on text known to be Chinese: Japanese shares characters
//! such as 国 and 会 with Simplified. As a second lock, lines with kana or
//! Hangul are never changed. Text that already is in the script asked for
//! comes back as it was: 后 and 只 are also ordinary Traditional characters
//! (皇后, 只有), so what the rest of the line, or else of the text, is
//! written in decides whether they are converted ([`convert`]).
//!
//! The word lists are OpenCC's with our own words for lyrics
//! (`data/opencc/README.md`, `house.txt`), unpacked the first time they are
//! needed.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Written Chinese as somebody reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Simplified,
    /// Traditional as written in Taiwan.
    Taiwan,
    /// Traditional as written in Hong Kong and Macao.
    HongKong,
}

impl Form {
    pub fn traditional(self) -> bool {
        self != Form::Simplified
    }
}

static PACKED: &[u8] = include_bytes!("../data/opencc/hanzi.bin");

/// Phrases of one direction in code point order: `key` or `key\tvalue`,
/// one per line, found by binary search.
struct Phrases {
    text: String,
    starts: Vec<u32>,
}

impl Phrases {
    fn entry(&self, i: usize) -> (&str, Option<&str>) {
        let line = &self.text[self.starts[i] as usize..self.starts[i + 1] as usize - 1];
        match line.split_once('\t') {
            Some((key, value)) => (key, Some(value)),
            None => (line, None),
        }
    }

    /// The longest phrase `rest` starts with: its bytes, and its
    /// translation where its characters alone do not give it.
    fn longest<'a>(&'a self, rest: &str) -> Option<(usize, Option<&'a str>)> {
        let n = self.starts.len() - 1;
        let (mut lo, mut hi, mut found) = (0, n, None);
        for (at, c) in rest.char_indices() {
            let prefix = &rest[..at + c.len_utf8()];
            // The phrases that begin with `prefix` lie together.
            lo += partition(lo, hi, |i| self.entry(i).0 < prefix);
            hi = lo + partition(lo, hi, |i| self.entry(i).0.starts_with(prefix));
            if lo == hi {
                break;
            }
            let (key, value) = self.entry(lo);
            if key.len() == prefix.len() {
                found = Some((prefix.len(), value));
            }
        }
        found
    }
}

/// How many of `lo..hi`, from the start, satisfy `test` (all those that do
/// come first).
fn partition(lo: usize, hi: usize, test: impl Fn(usize) -> bool) -> usize {
    let (mut a, mut b) = (lo, hi);
    while a < b {
        let middle = a + (b - a) / 2;
        if test(middle) {
            a = middle + 1;
        } else {
            b = middle;
        }
    }
    a - lo
}

/// How a phrase or a character that no phrase claims is written when the
/// text around it says so. Each list is empty or has one that must fit.
struct Near {
    form: String,
    before: Vec<String>,
    after: Vec<String>,
    /// In the same clause: between two spaces or marks.
    around: Vec<String>,
}

impl Near {
    fn fits(&self, before: &str, after: &str) -> bool {
        (self.before.is_empty() || self.before.iter().any(|w| before.ends_with(w.as_str())))
            && (self.after.is_empty() || self.after.iter().any(|w| after.starts_with(w.as_str())))
            && (self.around.is_empty() || {
                let clause = clause(before, after);
                self.around.iter().any(|w| clause.iter().any(|part| part.contains(w.as_str())))
            })
    }
}

/// What stands on both sides in the same clause: up to a space or a mark,
/// and no further than a long clause goes, for text without any marks.
fn clause<'a>(before: &'a str, after: &'a str) -> [&'a str; 2] {
    const REACH: usize = 24;
    let from = before.char_indices().rev().take(REACH).take_while(|(_, c)| c.is_alphanumeric()).last().map_or(before.len(), |(at, _)| at);
    let to = after.char_indices().take(REACH).take_while(|(_, c)| c.is_alphanumeric()).last().map_or(0, |(at, c)| at + c.len_utf8());
    [&before[from..], &after[..to]]
}

struct Tables {
    /// To Traditional; true when the character is Traditional too.
    st: HashMap<char, (char, bool)>,
    st_phrases: Phrases,
    /// Words that a phrase before them may not cut into: 冲刷 in 海浪冲刷,
    /// though 浪冲 is a phrase.
    strong: Phrases,
    near: HashMap<String, Vec<Near>>,
    /// The same as `st` and `st_phrases` for lines in Cantonese.
    yue: HashMap<char, char>,
    yue_phrases: Phrases,
    /// To Simplified; true when the character is Simplified too.
    ts: HashMap<char, (char, bool)>,
    ts_phrases: Phrases,
    tw: HashMap<char, char>,
    hk: HashMap<char, char>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut text = String::new();
        // The data is part of the program: it is read in every test run.
        std::io::Read::read_to_string(&mut flate2::read::DeflateDecoder::new(PACKED), &mut text).expect("the packed word lists");
        let section = |name: &str| {
            let head = format!("{name}\n");
            let from = text.find(&head).map_or(text.len(), |at| at + head.len());
            let to = text[from..].find("\n#").map_or(text.len(), |at| from + at + 1);
            &text[from..to]
        };
        let phrases = |name: &str| {
            let text = section(name).to_string();
            let starts = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at as u32 + 1)).collect();
            Phrases { text, starts }
        };
        let pairs = |name: &str| section(name).lines().filter_map(|l| { let mut c = l.chars(); Some((c.next()?, c.next()?)) }).collect::<HashMap<_, _>>();
        let (tw, hk) = (pairs("#tw"), pairs("#hk"));
        let st = section("#st-char").lines().filter_map(|l| {
            let mut c = l.chars();
            let (key, usual) = (c.next()?, c.next()?);
            // Also Traditional: listed among its own forms (只), or how
            // Taiwan or Hong Kong writes one of them (群 for 羣).
            let own = |t: char| t == key || tw.get(&t) == Some(&key) || hk.get(&t) == Some(&key);
            Some((key, (usual, own(usual) || c.any(own))))
        }).collect();
        let ts = section("#ts-char").lines().filter_map(|l| {
            let mut c = l.chars();
            Some((c.next()?, (c.next()?, c.next() == Some('='))))
        }).collect();
        let mut near: HashMap<String, Vec<Near>> = HashMap::new();
        for line in section("#near").lines() {
            let mut parts = line.split('\t');
            let (Some(key), Some(form)) = (parts.next(), parts.next()) else { continue };
            let mut list = || parts.next().unwrap_or("").split_whitespace().map(str::to_string).collect::<Vec<_>>();
            let rule = Near { form: form.to_string(), before: list(), after: list(), around: list() };
            near.entry(key.to_string()).or_default().push(rule);
        }
        Tables {
            st, st_phrases: phrases("#st-phrase"), strong: phrases("#strong"), near, yue: pairs("#yue-char"), yue_phrases: phrases("#yue-phrase"),
            ts, ts_phrases: phrases("#ts-phrase"), tw, hk,
        }
    })
}

/// Characters that show the script: only Simplified, only Traditional.
#[derive(Clone, Copy, Default)]
struct Signs {
    simplified: usize,
    traditional: usize,
}

fn only_simplified(t: &Tables, c: char) -> bool {
    t.st.get(&c).is_some_and(|(_, both)| !both)
}

fn only_traditional(t: &Tables, c: char) -> bool {
    t.ts.get(&c).is_some_and(|(_, both)| !both) && !t.st.contains_key(&c)
}

fn signs(t: &Tables, line: &str) -> Signs {
    let mut found = Signs::default();
    for c in line.chars().filter(|c| !c.is_ascii()) {
        found.simplified += only_simplified(t, c) as usize;
        found.traditional += only_traditional(t, c) as usize;
    }
    found
}

/// The signs of the lines that are Chinese: 夢 and 東 of a Japanese line
/// say nothing about the script of the others.
fn signs_of<'a>(t: &Tables, lines: impl IntoIterator<Item = &'a str>) -> Signs {
    let mut all = Signs::default();
    for found in lines.into_iter().filter(|line| !in_other_language(line)).map(|line| signs(t, line)) {
        all.simplified += found.simplified;
        all.traditional += found.traditional;
    }
    all
}

fn kana_or_hangul(c: char) -> bool {
    matches!(c as u32, 0x3041..=0x3096 | 0x30A1..=0x30FA | 0x31F0..=0x31FF | 0x1100..=0x11FF | 0x3131..=0x318E | 0xAC00..=0xD7A3)
}

/// A line of another language, by its share of kana or Hangul: the の
/// that Taiwan likes to write for 的 does not make a line Japanese.
fn in_other_language(line: &str) -> bool {
    let theirs = line.chars().filter(|c| kana_or_hangul(*c)).count();
    theirs > 0 && theirs * 5 >= line.chars().filter(|c| !c.is_ascii() && c.is_alphabetic()).count()
}

/// Characters and words that only spoken Cantonese is written with.
const CANTONESE: &str = "嘅咗喺冇嚟啲哋嗰佢唔咁嘢㗎畀俾瞓攰嚿嘥噉嗌啱嬲冧孭揾搵喎啩唞攞乜揸冚掟嗮𠮶谂諗";
const CANTONESE_WORDS: [&str; 22] = ["只系", "都系", "就系", "定系", "真系", "但系", "屋企", "搞掂", "净系", "淨係", "系咪", "係咪", "仲系", "仲係", "仲有", "边个", "邊個", "琴日", "听日", "聽日", "成日", "挂住"];

/// A line in Cantonese, as far as its own words tell. At the end of a
/// clause 喇 does too (but 喇叭 is a horn everywhere), and 晒 when nothing
/// lies in the sun (食晒, but 日晒); at its start 系啦 (but 没关系啦).
fn cantonese(line: &str) -> bool {
    line.chars().any(|c| CANTONESE.contains(c))
        || CANTONESE_WORDS.iter().any(|word| line.contains(word))
        || line.split(|c: char| !c.is_alphanumeric()).any(|clause| {
            clause.ends_with('喇') || ["系啦", "系呀", "系嘅"].iter().any(|yes| clause.starts_with(yes)) || clause.strip_suffix('晒').is_some_and(|left| left.chars().next_back().is_some_and(|c| !"日暴曝晾防翻西照晒".contains(c)))
        })
}

fn to_traditional(t: &Tables, line: &str, form: Form, cantonese: bool) -> String {
    let local = if form == Form::HongKong { &t.hk } else { &t.tw };
    let mut out = String::with_capacity(line.len());
    let mut push = |c: char| out.push(local.get(&c).copied().unwrap_or(c));
    // What stands at the start of `text`: how long it is, and its form.
    let find = |text: &str| {
        let own = cantonese.then(|| t.yue_phrases.longest(text)).flatten();
        own.map(|own| (own, true)).or_else(|| t.st_phrases.longest(text).map(|general| (general, false)))
    };
    let mut at = 0;
    while let Some(c) = line[at..].chars().next() {
        let rest = &line[at..];
        let mut found = find(rest);
        if let Some(((len, _), _)) = found {
            let cut = rest[..len].char_indices().skip(1).map(|(cut, _)| cut)
                .find(|&cut| t.strong.longest(&rest[cut..]).is_some_and(|(strong, _)| cut + strong > len));
            if let Some(cut) = cut {
                found = find(&rest[..cut]);
            }
        }
        let ((len, phrase), own) = found.unwrap_or(((c.len_utf8(), None), false));
        let word = &rest[..len];
        let special = if own { None } else if let (true, Some(form)) = (cantonese && len == c.len_utf8(), t.yue.get(&c)) {
            push(*form);
            at += len;
            continue;
        } else {
            t.near.get(word).and_then(|rules| rules.iter().find(|rule| rule.fits(&line[..at], &rest[len..])))
        };
        match special.map(|rule| rule.form.as_str()).or(phrase) {
            Some(words) => words.chars().for_each(&mut push),
            None => word.chars().map(|c| t.st.get(&c).map_or(c, |(to, _)| *to)).for_each(&mut push),
        }
        at += len;
    }
    out
}

fn to_simplified(t: &Tables, line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let (len, phrase) = t.ts_phrases.longest(rest).unwrap_or((c.len_utf8(), None));
        match phrase {
            Some(words) => out.push_str(words),
            None => out.extend(rest[..len].chars().map(|c| t.ts.get(&c).map_or(c, |(to, _)| *to))),
        }
        rest = &rest[len..];
    }
    out
}

/// What the whole text says about a line that does not tell by itself.
struct Song {
    signs: Signs,
    cantonese: bool,
}

fn song<'a>(t: &Tables, lines: impl Iterator<Item = &'a str> + Clone) -> Song {
    // A song in Cantonese has lines that do not show it (食完饭一齐去).
    let own_words = lines.clone().filter(|line| cantonese(line)).count();
    let words = lines.clone().filter(|line| line.chars().any(|c| !c.is_ascii())).count();
    Song { signs: signs_of(t, lines), cantonese: own_words > 0 && own_words * 3 >= words }
}

/// Chinese `text` in `form`, line by line and character for character. A
/// line already in that script is left alone; one that shows neither
/// (一只, 皇后) goes with the rest of the text, and is converted when
/// nothing there tells either. In a line that mixes both, what is already
/// right stays (頭发 is 頭髮).
pub fn convert(text: &str, form: Form) -> String {
    if text.is_ascii() {
        return text.to_string();
    }
    let t = tables();
    let song = song(t, text.lines());
    text.split_inclusive('\n').map(|line| convert_line(t, line, &song, form)).collect()
}

/// [`convert`] for the lines of one song that are kept one by one.
pub fn convert_lines<'a, I>(lines: I, form: Form) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
    I::IntoIter: Clone,
{
    let (t, lines) = (tables(), lines.into_iter());
    let song = song(t, lines.clone());
    lines.map(|line| convert_line(t, line, &song, form)).collect()
}

fn convert_line(t: &Tables, line: &str, song: &Song, form: Form) -> String {
    let (here, whole) = (signs(t, line), song.signs);
    let cantonese = song.cantonese || cantonese(line);
    // Lines and the text counted alike: signs of the script asked for,
    // and of the other one.
    let (right, wrong, all_right, all_wrong) = if form.traditional() {
        (here.traditional, here.simplified, whole.traditional, whole.simplified)
    } else {
        (here.simplified, here.traditional, whole.simplified, whole.traditional)
    };
    let settled = wrong == 0 && (right > 0 || all_right > all_wrong);
    if settled || line.is_ascii() || line.chars().any(kana_or_hangul) {
        return line.to_string();
    }
    if right == 0 {
        return if form.traditional() { to_traditional(t, line, form, cantonese) } else { to_simplified(t, line) };
    }
    // Through the other script, so that phrases are recognised.
    let back = if form.traditional() {
        to_traditional(t, &to_simplified(t, line), form, cantonese)
    } else {
        to_simplified(t, &to_traditional(t, line, Form::Taiwan, cantonese))
    };
    debug_assert_eq!(back.chars().count(), line.chars().count());
    let mostly_right = right > wrong;
    line.chars().zip(back.chars()).map(|(was, new)| {
        let (is_right, is_wrong) = if form.traditional() {
            (only_traditional(t, was), only_simplified(t, was))
        } else {
            (only_simplified(t, was), only_traditional(t, was))
        };
        if is_right || (mostly_right && !is_wrong) { was } else { new }
    }).collect()
}

/// `text` in Simplified, whatever it is in: for comparing with word lists
/// written in Simplified, and for models trained on it.
pub fn simplified(text: &str) -> String {
    convert(text, Form::Simplified)
}

/// One character as it is compared, whatever script it is in: 愛 and 爱,
/// 裡 and 里 are the same, and so are 妳 and 你, which sound alike and
/// which a recogniser always writes 你. Never shown.
pub fn fold(c: char) -> char {
    if c.is_ascii() {
        return c;
    }
    match c {
        '瞭' => '了',
        '藉' => '借',
        '夥' => '伙',
        '徵' => '征',
        '祇' | '衹' => '只',
        '妳' | '祢' => '你',
        '牠' | '祂' => '它',
        _ => tables().ts.get(&c).map_or(c, |(to, _)| *to),
    }
}

/// The script `text` is written in, as far as the characters of its
/// Chinese lines tell: `Some(true)` for Traditional.
pub fn is_traditional(text: &str) -> Option<bool> {
    if text.is_ascii() {
        return None;
    }
    let found = signs_of(tables(), text.lines());
    match found.traditional.cmp(&found.simplified) {
        std::cmp::Ordering::Greater => Some(true),
        std::cmp::Ordering::Less => Some(false),
        std::cmp::Ordering::Equal => None,
    }
}

/// The characters of `text` that are not written this way in Traditional
/// Chinese (for checks of what is shown).
pub fn simplified_only(text: &str) -> Vec<char> {
    let t = tables();
    text.chars().filter(|c| only_simplified(t, *c)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tw(text: &str) -> String {
        convert(text, Form::Taiwan)
    }

    #[test]
    fn words_decide_which_character_is_right() {
        for (from, to) in [
            ("头发", "頭髮"), ("发现", "發現"), ("干净", "乾淨"), ("干部", "幹部"), ("后面", "後面"), ("皇后", "皇后"),
            ("里程", "里程"), ("这里", "這裡"), ("面条", "麵條"), ("面对", "面對"), ("只有", "只有"), ("一只", "一隻"),
            ("回忆里", "回憶裡"), ("千里之外", "千里之外"), ("松开", "鬆開"), ("松树", "松樹"), ("一见钟情", "一見鍾情"), ("钟声", "鐘聲"),
            ("唱着歌", "唱著歌"), ("云淡风轻", "雲淡風輕"), ("茶几", "茶几"), ("几回", "幾回"), ("恢复", "恢復"), ("复杂", "複雜"),
            ("日历", "日曆"), ("经历", "經歷"), ("舞台上的灯光", "舞台上的燈光"), ("台风", "颱風"), ("为了你", "為了你"), ("什么", "什麼"),
            ("吃饭", "吃飯"), ("一群人", "一群人"), ("乾坤", "乾坤"), ("我只在乎你", "我只在乎你"), ("心脏", "心臟"), ("肮脏", "骯髒"),
        ] {
            assert_eq!(tw(from), to);
            assert_eq!(simplified(to), from, "back from {to}");
        }
        let line = "我背着吉他走过那条街 头发被风吹乱了\n";
        assert_eq!(tw(line), "我揹著吉他走過那條街 頭髮被風吹亂了\n");
        assert_eq!(convert(line, Form::HongKong), "我揹着吉他走過那條街 頭髮被風吹亂了\n");
        assert_eq!(convert("心里的温柔 床前的群山", Form::HongKong), "心裏的温柔 床前的群山");
    }

    #[track_caller]
    fn all(form: Form, lines: &[(&str, &str)]) {
        let wrong: Vec<_> = lines.iter().map(|(from, to)| (convert(from, form), to)).filter(|(got, to)| got != *to).collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// 干 is dry 乾 or do 幹, 准 allow 准 or exact 準: what lyrics have most.
    #[test]
    fn dry_and_do_and_allowed_and_exact() {
        all(Form::Taiwan, &[
            ("我们一起干杯", "我們一起乾杯"), ("今晚 party 一起干杯", "今晚 party 一起乾杯"), ("为明天干杯", "為明天乾杯"), ("一起干杯闯风浪", "一起乾杯闖風浪"),
            ("眼泪已干", "眼淚已乾"), ("泪已干", "淚已乾"), ("哭干了眼泪", "哭乾了眼淚"), ("等到眼泪都干了", "等到眼淚都乾了"), ("落下的眼泪已干", "落下的眼淚已乾"),
            ("眼泪终于干", "眼淚終於乾"), ("衣服还没干", "衣服還沒乾"), ("湿了又干", "濕了又乾"), ("酒干倘卖无", "酒乾倘賣無"),
            ("你都干了什么", "你都幹了什麼"), ("想干就干", "想幹就幹"), ("白干了一天", "白幹了一天"), ("与我何干", "與我何干"), ("别干扰我", "別干擾我"), ("树干", "樹幹"),
            ("你不准走", "你不准走"), ("谁也不准把你带走", "誰也不准把你帶走"), ("不准回头看我", "不准回頭看我"), ("唯独你不准离开", "唯獨你不准離開"),
            ("他说过不准说谎", "他說過不准說謊"), ("时钟总是不准时", "時鐘總是不準時"), ("不准确的答案", "不準確的答案"), ("不准备回来", "不準備回來"), ("猜不准你的心", "猜不準你的心"),
        ]);
    }

    #[test]
    fn hair_and_miles_and_clouds_and_the_rest() {
        all(Form::Taiwan, &[
            ("给你冲一杯咖啡", "給你沖一杯咖啡"), ("怒气冲冲", "怒氣沖沖"), ("冲向终点", "衝向終點"), ("风吹乱了发", "風吹亂了髮"), ("谁的发 谁的笑", "誰的髮 誰的笑"), ("我的发已白", "我的髮已白"),
            ("千万里追寻着你", "千萬里追尋著你"), ("大海里的鱼", "大海裡的魚"), ("诗人云集", "詩人雲集"), ("系在手腕的红绳", "繫在手腕的紅繩"), ("没关系", "沒關係"),
            ("卷卷的头发", "捲捲的頭髮"), ("蛋卷", "蛋捲"), ("试卷", "試卷"), ("子丑寅卯", "子丑寅卯"), ("点赞", "點讚"), ("卧薪尝胆", "臥薪嘗膽"), ("自制的蛋糕", "自製的蛋糕"), ("控制不住", "控制不住"),
            ("今天后悔了", "今天後悔了"), ("明天后天", "明天後天"), ("天后的歌", "天后的歌"), ("去看表演", "去看表演"), ("戴着表", "戴著錶"), ("海浪冲刷", "海浪沖刷"),
            ("这只能怪我", "這只能怪我"), ("那只猫", "那隻貓"), ("比你小几岁", "比你小幾歲"), ("看完电影后来哭了", "看完電影後來哭了"), ("并发现你在哭", "並發現你在哭"),
        ]);
    }

    /// Family names, before a title and after "words by".
    #[test]
    fn names_are_not_words() {
        all(Form::Taiwan, &[
            ("余先生住在隔壁", "余先生住在隔壁"), ("余秋雨", "余秋雨"), ("余生有你", "餘生有你"), ("于小姐请留步", "于小姐請留步"), ("作词：于文文", "作詞：于文文"), ("于是", "於是"),
            ("朴宝英", "朴寶英"), ("钟楚红的电影", "鍾楚紅的電影"), ("钟先生修好了钟", "鍾先生修好了鐘"), ("岳不群", "岳不群"), ("五岳", "五嶽"), ("郁先生很忧郁", "郁先生很憂鬱"), ("作曲：余先生", "作曲：余先生"),
        ]);
    }

    #[test]
    fn cantonese_has_its_own_words() {
        let lines = [
            ("嗰阵时我哋好细个", "嗰陣時我哋好細個"), ("喺嗰度", "喺嗰度"), ("我爱晒你", "我愛晒你"), ("佢睇晒我啲歌", "佢睇晒我啲歌"), ("等吓我啦", "等吓我啦"),
            ("唔系我嘅错", "唔係我嘅錯"), ("佢系边个", "佢係邊個"), ("系咪真系咁好", "係咪真係咁好"), ("系啦 唔使讲", "係啦 唔使講"), ("呢段关系好复杂", "呢段關係好複雜"),
            ("唔该借借", "唔該借借"), ("佢食干炒牛河", "佢食乾炒牛河"), ("我哋钟意你", "我哋鍾意你"), ("着返件衫松晒", "着返件衫鬆晒"),
        ];
        all(Form::HongKong, &lines);
        // What is right already stays, and what comes back has a glyph.
        for (from, to) in lines {
            assert_eq!(convert(to, Form::HongKong), to);
            assert_eq!(simplified(to), from);
            assert_eq!(simplified(from), from);
        }
        all(Form::HongKong, &[("佢想晒太阳", "佢想曬太陽"), ("佢吓亲我", "佢嚇親我"), ("你钟意边个", "你鍾意邊個")]);
        // Elsewhere the two are the sun and a fright.
        all(Form::Taiwan, &[("晒太阳", "曬太陽"), ("晒干的衣服", "曬乾的衣服"), ("吓了一跳", "嚇了一跳"), ("别吓人", "別嚇人"), ("太阳晒你的脸", "太陽曬你的臉"), ("惊吓", "驚嚇")]);
        // A line that does not show it goes with the song.
        assert_eq!(convert("我哋去边度\n食完饭一齐去行吓街\n", Form::HongKong), "我哋去邊度\n食完飯一齊去行吓街\n");
    }

    #[test]
    fn forms_used_in_hong_kong() {
        all(Form::HongKong, &[("启德机场", "啟德機場"), ("启示", "啟示"), ("开启", "開啟"), ("我搵你唔到", "我搵你唔到"), ("群里的床", "群裏的床")]);
    }

    #[test]
    fn text_already_in_the_script_is_not_touched() {
        // Each has characters a plain conversion would change: 后 里 只 干 台
        // 于 斗 余 云 面, and Hong Kong's 裏 着 温 峯.
        for text in [
            "皇后與公里", "我只有妳 隻身走過千里", "臺北的夜 台北的雨", "太后干政 若干星斗", "余光中的詩 人云亦云", "于右任的字\n對面的山谷",
            "心裏想着温柔的説話", "妳彷彿在歎息\n祂聽見了\n牠也是", "山峯上的羣星", "乾隆皇帝慰藉了誰",
        ] {
            assert_eq!(tw(text), text);
            assert_eq!(convert(text, Form::HongKong), text);
        }
        for text in ["皇后与公里", "乾坤大挪移 说来话长", "慰藉我的心灵 著名的歌", "宫商角徵羽 听", "瞭望远方"] {
            assert_eq!(simplified(text), text);
        }
        // Lines that show nothing go with the text they stand in.
        assert_eq!(tw("這是我的歌\n皇后\n一只\n"), "這是我的歌\n皇后\n一只\n");
        assert_eq!(tw("这是我的歌\n皇后\n一只\n"), "這是我的歌\n皇后\n一隻\n");
        assert_eq!(tw("一只"), "一隻");
        // Half and half: what is right stays, the rest is read in context.
        assert_eq!(tw("頭发"), "頭髮");
        assert_eq!(tw("妳彷彿在歎息 听见了"), "妳彷彿在歎息 聽見了");
        assert_eq!(simplified("头髮和爱"), "头发和爱");
    }

    #[test]
    fn other_languages_are_never_converted() {
        for text in ["国会の声", "学校へ行こう", "会いたい", "나는 国", "Lanterns on the river, naïve café", "[verse]\n[chorus]", ""] {
            assert_eq!(tw(text), text);
            assert_eq!(simplified(text), text);
        }
        // Between Chinese lines too.
        assert_eq!(tw("这里\n国の歌\n"), "這裡\n国の歌\n");
    }

    /// 夢 and 東 of the Japanese lines are no sign that the Chinese ones are
    /// Traditional; a の for 的 does not make a line Japanese.
    #[test]
    fn japanese_lines_do_not_tell_the_script() {
        let song = "夢の中で東京\n会えない夢を見た\n听见了吗\n还有那一只\n那一只";
        assert_eq!(tw(song), "夢の中で東京\n会えない夢を見た\n聽見了嗎\n還有那一隻\n那一隻");
        assert_eq!(is_traditional("夢の歌、夜の東京"), None);
        assert_eq!(is_traditional("夢の歌\n写一首歌"), Some(false));
        assert_eq!(is_traditional("寫一首關於雨の歌"), Some(true));
    }

    /// "Yes" in Cantonese, not the end of 关系.
    #[test]
    fn yes_in_cantonese() {
        all(Form::HongKong, &[("系啦", "係啦"), ("系呀 我话唔好", "係呀 我話唔好"), ("没关系啦", "沒關係啦"), ("关系啊 关系", "關係啊 關係")]);
    }

    /// Lines kept one by one are converted as the song they are.
    #[test]
    fn lines_of_a_song_are_converted_together() {
        let song = ["我哋喺度唱歌", "", "今晚松晒领带", "hello", "佢话唔会再返嚟"];
        for form in [Form::HongKong, Form::Taiwan, Form::Simplified] {
            assert_eq!(convert_lines(song, form).join("\n"), convert(&song.join("\n"), form));
        }
        assert_eq!(convert_lines(song, Form::HongKong)[2], "今晚鬆晒領帶");
        assert_ne!(convert_lines(["今晚松晒领带"], Form::HongKong), ["今晚鬆晒領帶"]);
    }

    #[test]
    fn length_and_everything_else_stay() {
        let text = "[00:12.50]爱我，还是他？(oh yeah)\r\n［副歌］ 🎵 别走……\r\n\u{20bb7}\u{3000}干杯";
        let out = tw(text);
        assert_eq!(out, "[00:12.50]愛我，還是他？(oh yeah)\r\n［副歌］ 🎵 別走……\r\n\u{20bb7}\u{3000}乾杯");
        assert_eq!(out.chars().count(), text.chars().count());
    }

    #[test]
    fn the_script_of_a_text() {
        assert_eq!(is_traditional("夜裡的燈"), Some(true));
        assert_eq!(is_traditional("夜里的灯"), Some(false));
        assert_eq!(is_traditional("皇后"), None);
        assert_eq!(is_traditional("hello"), None);
        assert_eq!(simplified_only("這裡的灯，台灣"), vec!['灯']);
    }

    #[test]
    fn characters_compare_across_scripts() {
        let fold_all = |s: &str| s.chars().map(fold).collect::<String>();
        assert_eq!(fold_all("妳瞭解我的藉口嗎？愛著這裡"), fold_all("你了解我的借口吗？爱着这里"));
        assert_eq!(fold_all("abc"), "abc");
    }

    /// Every phrase of the list converts to its translation when it stands
    /// alone, and none changes its length.
    #[test]
    fn the_word_list_is_whole() {
        let t = tables();
        assert_eq!((t.st.len(), t.st_phrases.starts.len() - 1), (3980, 74987));
        assert_eq!((t.ts.len(), t.ts_phrases.starts.len() - 1), (3024, 303));
        // A form no font has says less than what was there.
        assert!(t.ts.values().all(|(to, _)| to.len_utf8() < 4));
        assert!(t.near.values().flatten().all(|rule| !rule.form.is_empty()));
        for phrases in [&t.st_phrases, &t.ts_phrases] {
            for i in 0..phrases.starts.len() - 1 {
                let (key, value) = phrases.entry(i);
                assert_eq!(phrases.longest(key), Some((key.len(), value)), "{key}");
                assert!(value.is_none_or(|v| v.chars().count() == key.chars().count()), "{key}");
                assert!(i == 0 || phrases.entry(i - 1).0 < key, "{key} is out of order");
            }
        }
    }

    /// Text pasted without any marks is one clause of thousands of
    /// characters: looking through all of it at each word took ten seconds.
    #[test]
    fn a_clause_has_an_end() {
        let long = "泪干了".repeat(1000);
        let [before, after] = clause(&long, &long);
        assert_eq!((before.chars().count(), after.chars().count()), (24, 24));
        assert!(long.ends_with(before) && long.starts_with(after));
        assert_eq!(clause("眼泪 一直", "都没干，雨停"), ["一直", "都没干"]);
        assert_eq!(clause("", "，"), ["", ""]);
        assert_eq!(tw(&long), "淚乾了".repeat(1000));
    }

    /// Not a check of speed (computers differ): prints what loading and
    /// converting cost here.
    #[test]
    fn what_it_costs() {
        let start = std::time::Instant::now();
        let t = tables();
        let load = start.elapsed();
        let song = "我背着吉他走过那条街 头发被风吹乱了\n".repeat(60);
        let start = std::time::Instant::now();
        let out = tw(&song);
        println!("load {load:?}, {} characters in {:?}; packed {} bytes, unpacked {} bytes", song.chars().count(), start.elapsed(), PACKED.len(), t.st_phrases.text.len());
        assert_eq!(out.lines().count(), 60);
    }
}
