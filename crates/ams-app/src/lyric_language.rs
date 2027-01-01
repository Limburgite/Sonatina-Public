//! Asking the local text model for a lyric in one language, and checking
//! that this is what came back.
//!
//! The request is written in the language wanted, the grammar allows only
//! the writing of that language, and one short example (written for
//! Sonatina) comes before the request, as an earlier turn of the
//! conversation: it keeps the lines short and sung.
//!
//! A theme in another language is put into the lyric's own first, as an
//! opening line of the same answer ([`opens_with_theme`]): one start of the
//! program instead of two (6 s instead of 11), and without that line German
//! lyrics on Chinese themes came out in English. The smaller model of
//! earlier packages is asked for the translation alone ([`translation`]).

use crate::lyric_model::Turns;
use ams_sing::letters;

/// How long a lyric is asked for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Length { Short, Normal, Long }

impl Length {
    pub(crate) fn of(secs: f32) -> Length {
        if secs > 0.0 && secs <= 35.0 { Length::Short } else if secs == 0.0 || secs > 100.0 { Length::Long } else { Length::Normal }
    }
    pub(crate) fn sections(self) -> &'static [&'static str] {
        if self == Length::Long { &["[verse]", "[chorus]", "[verse]", "[bridge]", "[chorus]"] } else { &["[verse]", "[chorus]"] }
    }
    pub(crate) fn lines(self) -> usize { if self == Length::Short { 2 } else { 4 } }
}

/// The code of a language by its own name, as the lyric menu and the menu
/// of interface languages (`Português (Brasil)`) write it.
pub(crate) fn code(name: &str) -> &'static str {
    match name {
        "粵語" => "yue", "English" => "en", "日本語" => "ja", "한국어" => "ko", "Español" => "es",
        "Français" => "fr", "Deutsch" => "de", _ if name.starts_with("Português") => "pt", _ => "zh",
    }
}

/// The request for a lyric on `theme`, in the language itself.
fn wanted(language: &str, theme: &str, length: Length) -> String {
    let (tags, n) = (length.sections().join(" "), length.lines());
    match language {
        "en" => format!("Write original song lyrics in English. Theme and style: {theme}. Only the lyrics: no explanation, no title. Structure: {tags}, {n} lines each. Short lines that rhyme, with concrete images."),
        "ja" => format!("日本語でオリジナルの歌詞を書いてください。テーマと曲調：{theme}。歌詞だけを書き、説明や題名は書かないでください。構成：{tags}、それぞれ{n}行。一行は短く、具体的な情景を入れてください。"),
        "ko" => format!("한국어로 창작 가사를 써 주세요. 주제와 스타일: {theme}. 가사만 쓰고 설명이나 제목은 쓰지 마세요. 구성: {tags}, 각 {n}줄. 한 줄은 짧게, 구체적인 장면을 담아 주세요."),
        "es" => format!("Escribe la letra original de una canción en español. Tema y estilo: {theme}. Solo la letra, sin explicaciones ni título. Estructura: {tags}, {n} líneas cada una. Líneas cortas, con rima e imágenes concretas."),
        "fr" => format!("Écris les paroles originales d'une chanson en français. Thème et style : {theme}. Seulement les paroles, sans explication ni titre. Structure : {tags}, {n} lignes chacune. Lignes courtes, rimées, avec des images concrètes."),
        "de" => format!("Schreibe einen eigenen Liedtext auf Deutsch. Thema und Stil: {theme}. Nur den Text, keine Erklärung, kein Titel. Aufbau: {tags}, je {n} Zeilen. Kurze Zeilen mit Reim und konkreten Bildern."),
        "pt" => format!("Escreva a letra original de uma canção em português. Tema e estilo: {theme}. Apenas a letra, sem explicação nem título. Estrutura: {tags}, {n} linhas cada. Linhas curtas, com rima e imagens concretas."),
        _ => {
            let name = if language == "yue" { "粵語" } else { "中文" };
            let form = match length {
                Length::Short => "[verse] [chorus]，每段2行",
                Length::Normal => "[verse] [chorus]，每段4行",
                Length::Long => "[verse] [chorus] [verse] [bridge] [chorus]，每段4行，副歌重复",
            };
            // Without these words the lyric is standard written Chinese.
            let spoken = if language == "yue" { "用日常講嘅口語（例如「我哋」「喺度」「唔好」「嘅」），" } else { "" };
            format!("用{name}写一首原创歌词。主题和风格：{theme}。只写歌词，不要解释，不要标题。结构：{form}。{spoken}每行一句，简短押韵，有具体的画面。")
        }
    }
}

/// The example: its theme, verse and chorus. Chinese needs none.
fn example(language: &str) -> Option<(&'static str, &'static str)> {
    const THEME: &str = "a park in autumn, meeting old friends again, folk";
    Some(match language {
        "en" => (THEME, "Leaves are falling on the path\nWe walk slowly through the park\nYou still laugh the way you did\nAnd the grey sky turns to gold\n\n[chorus]\nStay a little longer now\nTime can wait another hour\nOld friends and an old song\nNo one has to go back home"),
        "ja" => ("秋の公園、昔の友だちとの再会、フォーク", "落ち葉の道をゆっくり歩く\n君は昔と同じ顔で笑う\nベンチに座って缶コーヒー\n曇り空も少し明るい\n\n[chorus]\nもう少しだけ一緒にいよう\n時間はまだ残っているから\n古い友だち、古い歌\n今日はまだ帰りたくない"),
        "ko" => (THEME, "노란 잎이 길 위에 쌓이고\n우리는 천천히 걸어가네\n너는 아직도 그때처럼 웃고\n흐린 하늘도 환해 보여\n\n[chorus]\n조금만 더 같이 걷자\n시간은 아직 많으니까\n오래된 친구, 오래된 노래\n오늘은 집에 가지 말자"),
        "es" => (THEME, "Caen las hojas en el camino\nCaminamos despacio por el parque\nTodavía ríes como antes\nY el cielo gris se vuelve claro\n\n[chorus]\nQuédate un rato más conmigo\nEl tiempo nos puede esperar\nViejos amigos, vieja canción\nHoy nadie quiere regresar"),
        "fr" => (THEME, "Les feuilles tombent sur le chemin\nOn marche lentement dans le parc\nTu ris encore comme autrefois\nEt le ciel gris devient plus clair\n\n[chorus]\nReste encore un peu avec moi\nLe temps peut bien attendre un soir\nVieux amis, vieille chanson\nPersonne ne veut rentrer chez soi"),
        "de" => (THEME, "Die Blätter fallen auf den Weg\nWir gehen langsam durch den Park\nDu lachst noch immer so wie früher\nUnd plötzlich ist der Tag nicht grau\n\n[chorus]\nKomm, wir bleiben noch ein Stück\nDie Zeit läuft uns nicht weg\nAlte Freunde, altes Lied\nUnd keiner muss nach Haus"),
        "pt" => (THEME, "Caem as folhas no caminho\nAndamos devagar pelo parque\nVocê ainda ri como antes\nE o céu cinzento fica claro\n\n[chorus]\nFica mais um pouco comigo\nO tempo pode esperar\nVelhos amigos, velha canção\nHoje ninguém quer voltar"),
        _ => return None,
    })
}

/// Asks for the theme in the lyric's language as the first line; and the
/// theme of the example in that language.
fn first_line(language: &str) -> Option<(&'static str, &'static str)> {
    Some(match language {
        "en" => ("On the first line, write the theme translated into English.", "A park in autumn, meeting old friends again, folk"),
        "ja" => ("最初の行に、テーマを日本語に訳して書いてください。", "秋の公園、昔の友だちとの再会、フォーク"),
        "ko" => ("첫 줄에는 주제를 한국어로 번역해서 써 주세요.", "가을 공원, 옛 친구들과의 재회, 포크"),
        "es" => ("Escribe en la primera línea el tema traducido al español.", "Un parque en otoño, reencuentro con viejos amigos, folk"),
        "fr" => ("Écris sur la première ligne le thème traduit en français.", "Un parc en automne, retrouvailles avec de vieux amis, folk"),
        "de" => ("Schreibe in die erste Zeile das Thema auf Deutsch.", "Ein Park im Herbst, Wiedersehen mit alten Freunden, Folk"),
        "pt" => ("Escreva na primeira linha o tema traduzido para o português.", "Um parque no outono, reencontro com velhos amigos, folk"),
        _ => return None,
    })
}

/// Whether the answer begins with the theme in the lyric's language: when
/// the user wrote it in another one. Chinese lyrics need no such line, as
/// their characters leave no other language open.
pub(crate) fn opens_with_theme(theme: &str, language: &str) -> bool {
    let from = letters::language_of(theme);
    first_line(language).is_some() && from != Some(language) && (language != "en" || from.is_some())
}

/// The whole prompt; the model goes on after the opening `[verse]`, or with
/// the theme when the answer `opens` with it.
pub(crate) fn prompt(turns: &Turns, language: &str, theme: &str, length: Length, opens: bool) -> String {
    let Turns { user, model, end } = turns;
    if let Some((ask, own)) = first_line(language).filter(|_| opens) {
        // The example shows a translation too.
        let words = example(language).map_or("", |(_, words)| words);
        let shown = wanted(language, "秋天的公园，和老朋友重逢，民谣", Length::Normal);
        return format!("{user}{shown}\n{ask}{model}[theme]\n{own}\n\n[verse]\n{words}{end}{user}{}\n{ask}{model}[theme]\n", wanted(language, theme, length));
    }
    let earlier = example(language).map_or_else(String::new, |(theme, words)|
        format!("{user}{}{model}[verse]\n{words}{end}", wanted(language, theme, Length::Normal)));
    format!("{earlier}{user}{}{model}[verse]\n", wanted(language, theme, length))
}

/// The letters of a language in Latin script beyond A to Z.
fn accents(language: &str) -> &'static str {
    match language {
        "es" => "ÁÉÍÑÓÚÜáéíñóúü¿¡",
        "fr" => "ÀÂÇÈÉÊËÎÏÔÙÛÜŒàâçèéêëîïôùûüÿœ«»",
        "de" => "ÄÖÜäöüßé„“",
        "en" => "é",
        "pt" => "ÀÁÂÃÇÉÊÍÓÔÕÚàáâãçéêíóôõú",
        _ => "",
    }
}

/// The form of the lyric and the writing of its language, and nothing else:
/// no digits (lists), no colons and brackets (remarks).
///
/// Whole blocks of characters, not lists of the common ones: each time the
/// model picks something else, its 262,144 pieces are held against every
/// range of the class, which took up to 5 s for a lyric with the 2,667
/// ranges of the common kanji (0.03 s now), and good words such as 滲む and
/// 啱啱 could not be written. What no Japanese or Chinese text has is left
/// to [`fits`]. For the same reason no line can be read in two ways.
pub(crate) fn grammar(language: &str, length: Length, opens: bool) -> String {
    let sections: Vec<String> = length.sections().iter().enumerate()
        .map(|(i, tag)| if i == 0 { "verse".into() } else { format!(r#""\n\n{tag}\n" verse"#) }).collect();
    let line = match language {
        // Kana in every line: Chinese has none.
        "ja" => "line ::= (kanji mixed{0,11})? kana ja{1,22}\nkanji ::= [々一-龠]\nkana ::= [ぁ-ゖァ-ヺ]\nmixed ::= [ー々一-龠 、。！？…]\nja ::= [ぁ-ゖァ-ヺー々一-龠 、。！？…]".to_string(),
        "ko" => "line ::= [가-힣] ko{3,29}\nko ::= [가-힣 ,.!?…]".to_string(),
        "zh" | "yue" => "line ::= [一-龥㗎] zh{1,27}\nzh ::= [一-龥㗎 ，。！？、…·]".to_string(),
        language => {
            let own = accents(language);
            format!("line ::= [A-Za-z{own}'] rest{{6,70}}\nrest ::= [A-Za-z{own} ,.;!?'’…-]")
        }
    };
    let (theme, rule) = if opens {
        let (letters, most) = match language {
            "ja" => ("ぁ-ゖァ-ヺー々一-龠 、。・", 120),
            "ko" => ("가-힣 ", 120),
            language => (accents(language), 220),
        };
        (r#"theme "\n\n[verse]\n" "#, format!("\ntheme ::= [{letters}A-Za-z0-9] about{{1,{most}}}\nabout ::= [{letters}A-Za-z0-9 ,.'&-]"))
    } else { ("", String::new()) };
    format!("root ::= {theme}{}\nverse ::= {}\n{line}{rule}", sections.join(" "), vec!["line"; length.lines()].join(r#" "\n" "#))
}

/// The theme has to be put into another language first: the prompt and
/// grammar for that. `None` when the model follows it as it is.
///
/// Only for the smaller model of earlier packages. Japanese lyrics need a
/// Japanese theme there (with a Chinese one the words come out half
/// Chinese), the other languages an English one: it translates into English
/// well, into German or Korean badly.
pub(crate) fn translation(turns: &Turns, caption: &str, language: &str) -> Option<(String, String)> {
    let from = letters::language_of(caption);
    let to = match language { "zh" | "yue" => "zh", "ja" => "ja", _ => "en" };
    let same = |code: &str| code == to || code == language;
    if from.is_some_and(same) || (to != "ja" && matches!(from, None | Some("en"))) {
        return None;
    }
    const SOURCES: [&str; 5] = ["秋天的公园，和老朋友重逢，民谣", "冬のさびしい道、家へ帰るドライブ、カントリー", "missing my late grandmother, piano ballad", "un week-end à la plage entre amis, musique de danse joyeuse", "회사에서 해고된 뒤의 새로운 시작, 힘찬 록"];
    let (ask, answers, class, longest) = match to {
        "zh" => ("把歌曲主题翻译成中文。", ["秋天的公园，和老朋友重逢，民谣", "冬天孤独的公路，开车回家，乡村音乐", "想念去世的外婆，抒情钢琴", "周末和朋友去海边玩，欢快的舞曲", "失业后重新开始，励志摇滚"],
            format!("{} ，。、", letters::class_of("zh")?), 120),
        "ja" => ("歌のテーマを日本語に訳してください。", ["秋の公園、昔の友だちとの再会、フォーク", "冬のさびしい道、家へ帰るドライブ、カントリー", "亡くなった祖母への思い、ピアノバラード", "週末に友だちと海へ行く、楽しいダンス曲", "会社をクビになってからの再出発、力強いロック"],
            format!("ぁ-ゖァ-ヺー々{} 、。", letters::class_of("ja")?), 120),
        _ => ("Translate the song theme into English.", ["a park in autumn, meeting old friends again, folk", "a lonely road in winter, driving home, country", "missing my late grandmother, piano ballad", "a weekend at the beach with friends, happy dance music", "starting over after losing my job, inspiring rock"],
            "A-Za-z0-9 ,.'&-".to_string(), 260),
    };
    let mut prompt = String::new();
    for (i, (source, answer)) in SOURCES.iter().zip(answers).enumerate() {
        let ask = if i == 0 { format!("{ask}\n") } else { String::new() };
        prompt += &format!("{}{ask}{source}{}{answer}{}", turns.user, turns.model, turns.end);
    }
    prompt += &format!("{}{caption}{}", turns.user, turns.model);
    Some((prompt, format!("root ::= c{{2,{longest}}}\nc ::= [{class}]")))
}

/// A lyric in the language it was asked for, without the model's own
/// remarks around it.
pub(crate) fn fits(words: &str, language: &str) -> bool {
    let first = words.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('[')).unwrap_or_default().to_lowercase();
    let remark = ["here is", "here are", "here's the", "sure,", "certainly", "voici les", "voici une", "voici la", "aquí tienes", "aquí está la", "aqui está", "aqui estão", "hier ist", "hier sind",
        "以下", "这是一首", "好的", "다음은", "아래는", "물론"].iter().any(|s| first.starts_with(s));
    // Characters only Japanese has (駅, 気) are no Chinese lyric.
    let foreign = matches!(language, "zh" | "yue") && words.chars().any(letters::japanese_only);
    !remark && !foreign && letters::is_in(words, language)
}

/// The form asked for, and not the same lines over and over.
pub(crate) fn complete(words: &str, length: Length) -> bool {
    let blocks: Vec<Vec<String>> = words.split("\n\n").map(|b| b.lines().skip(1).map(str::to_lowercase).collect()).collect();
    if blocks.len() != length.sections().len() || blocks.iter().any(|b| b.len() != length.lines()) {
        return false;
    }
    let distinct = |lines: &mut dyn Iterator<Item = &String>| lines.collect::<std::collections::HashSet<_>>().len();
    distinct(&mut blocks[..2].iter().flatten()) + 1 >= 2 * length.lines()
        && blocks.iter().all(|b| distinct(&mut b.iter()) + 1 >= length.lines())
        && (length != Length::Long || blocks[0] != blocks[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_of_the_menus_has_its_own_request() {
        for (code_, name) in crate::write::LANGUAGES {
            assert_eq!(code(name), if code_ == crate::chinese::TRADITIONAL { "zh" } else { code_ });
        }
        // An open choice asks in the language of the interface, under the
        // name that menu gives it.
        for lang in crate::lang::Lang::ALL {
            let wanted = match lang.code() { "zh-Hans" | "zh-Hant" => "zh", "pt-BR" => "pt", other => other };
            assert_eq!(code(lang.name()), wanted, "{}", lang.name());
        }
        for language in ["en", "ja", "ko", "es", "fr", "de", "pt"] {
            for length in [Length::Short, Length::Normal, Length::Long] {
                for turns in [crate::lyric_model::MODEL.turns, crate::lyric_model::EARLIER.turns] {
                    let text = prompt(&turns, language, "folk", length, false);
                    let request = text.rsplit(turns.user).next().unwrap().split(turns.model).next().unwrap();
                    assert!(letters::language_of(request) == Some(language) && !request.contains("写"), "{request}");
                    assert!(text.ends_with(&format!("{}[verse]\n", turns.model)), "{text}");
                }
            }
            let (_, words) = example(language).unwrap();
            assert!(fits(&format!("[verse]\n{words}"), language) && complete(&format!("[verse]\n{words}"), Length::Normal), "{words}");
        }
    }

    /// What Windows takes on a command line: 32,767 characters in all.
    #[test]
    fn grammars_hold_the_letters_of_one_language_and_fit_the_command_line() {
        for (language, own, foreign) in [("ja", "駅夜", "这车"), ("ko", "역밤", "驛뷁"), ("zh", "这车", "駅의"), ("yue", "嘅佢", "駅の")] {
            let class = letters::class_of(language).unwrap();
            let chars: Vec<char> = class.chars().collect();
            let holds = |c: char| (0..chars.len()).any(|i| match chars[i] {
                '-' => chars[i - 1] <= c && c <= chars[i + 1],
                one => one == c,
            });
            assert!(own.chars().all(holds) && !foreign.chars().any(holds), "{language}");
            let text = grammar(language, Length::Long, false);
            assert!(text.encode_utf16().count() < 12_000, "{language}: {}", text.encode_utf16().count());
            assert_eq!(text.matches("verse").count(), 7, "{language}");
        }
        let german = grammar("de", Length::Short, false);
        let class = german.rsplit("rest ::= ").next().unwrap();
        assert!(class.contains('ß') && !class.contains([':', '0', '9', 'ñ']), "{german}");
    }

    #[test]
    fn a_theme_is_translated_only_where_the_model_needs_it() {
        for (caption, language, to) in [
            ("雨夜的车站，民谣", "zh", None), ("雨夜的车站，民谣", "yue", None), ("雨の夜の駅、フォーク", "ja", None), ("비 오는 밤의 역", "ko", None),
            ("Regennacht am Bahnhof und ich bin nicht mit dir", "de", None),
            ("雨夜的车站，民谣", "ja", Some("歌のテーマ")), ("雨夜的车站，民谣", "de", Some("into English")), ("雨夜的车站，民谣", "en", Some("into English")),
            ("雨の夜の駅、フォーク", "ko", Some("into English")), ("雨の夜の駅、フォーク", "zh", Some("翻译成中文")),
            ("a rainy night, folk", "ja", Some("歌のテーマ")), ("a rainy night, folk", "zh", None), ("a rainy night, folk", "fr", None),
        ] {
            let turns = crate::lyric_model::EARLIER.turns;
            let made = translation(&turns, caption, language);
            assert_eq!(made.is_some(), to.is_some(), "{caption} for {language}");
            if let (Some((prompt, _)), Some(to)) = (made, to) {
                assert!(prompt.contains(to) && prompt.ends_with(&format!("{caption}{}", turns.model)), "{prompt}");
            }
        }
    }

    /// A small reader of the grammar notation, enough for the grammars made
    /// here: every end a rule can reach in `text` from `at`, once per way.
    mod gbnf {
        use std::collections::HashMap;
        #[derive(Debug, Clone)]
        enum Part { Text(Vec<char>), Class(Vec<(char, char)>), Rule(String), Group(Vec<Vec<(Part, usize, usize)>>) }
        type Way = Vec<(Part, usize, usize)>;
        pub struct Grammar(HashMap<String, Vec<Way>>);

        fn ways(s: &[char], i: &mut usize) -> Vec<Way> {
            let mut out = vec![vec![]];
            while *i < s.len() && s[*i] != ')' {
                match s[*i] {
                    ' ' => { *i += 1; continue }
                    '|' => { *i += 1; out.push(vec![]); continue }
                    _ => {}
                }
                let escaped = |i: &mut usize| { let c = s[*i]; *i += 1; if c != '\\' { return c } *i += 1; if s[*i - 1] == 'n' { '\n' } else { s[*i - 1] } };
                let part = match s[*i] {
                    '"' => { *i += 1; let mut t = vec![]; while s[*i] != '"' { t.push(escaped(i)); } *i += 1; Part::Text(t) }
                    '[' => {
                        *i += 1;
                        let mut class = vec![];
                        while s[*i] != ']' {
                            let low = escaped(i);
                            if s[*i] == '-' && s[*i + 1] != ']' { *i += 1; class.push((low, escaped(i))); } else { class.push((low, low)); }
                        }
                        *i += 1;
                        Part::Class(class)
                    }
                    '(' => { *i += 1; let group = ways(s, i); *i += 1; Part::Group(group) }
                    _ => { let mut name = String::new(); while *i < s.len() && s[*i].is_alphanumeric() { name.push(s[*i]); *i += 1; } assert!(!name.is_empty(), "{:?}", &s[*i..]); Part::Rule(name) }
                };
                let (mut low, mut high) = (1, 1);
                if s.get(*i) == Some(&'?') { *i += 1; low = 0; }
                if s.get(*i) == Some(&'{') {
                    let end = *i + s[*i..].iter().position(|c| *c == '}').unwrap();
                    let range: String = s[*i + 1..end].iter().collect();
                    let (a, b) = range.split_once(',').unwrap();
                    (low, high) = (a.parse().unwrap(), b.parse().unwrap());
                    *i = end + 1;
                }
                out.last_mut().unwrap().push((part, low, high));
            }
            out
        }

        impl Grammar {
            pub fn new(text: &str) -> Grammar {
                Grammar(text.lines().map(|line| {
                    let (name, body) = line.split_once(" ::= ").unwrap();
                    (name.to_string(), ways(&body.chars().collect::<Vec<_>>(), &mut 0))
                }).collect())
            }
            fn ends(&self, all: &[Way], text: &[char], at: usize) -> Vec<usize> {
                all.iter().flat_map(|way| {
                    let mut now = vec![at];
                    for (part, low, high) in way {
                        let mut kept = if *low == 0 { now.clone() } else { vec![] };
                        for n in 1..=*high {
                            now = now.into_iter().flat_map(|at| match part {
                                Part::Text(t) => if text[at..].starts_with(t) { vec![at + t.len()] } else { vec![] },
                                Part::Class(class) => if text.get(at).is_some_and(|c| class.iter().any(|(a, b)| a <= c && c <= b)) { vec![at + 1] } else { vec![] },
                                Part::Rule(name) => self.ends(&self.0[name], text, at),
                                Part::Group(group) => self.ends(group, text, at),
                            }).collect();
                            if now.is_empty() { break; }
                            if n >= *low { kept.extend(&now); }
                        }
                        now = kept;
                    }
                    now
                }).collect()
            }
            /// In how many ways `text` as a whole is an instance of `rule`.
            pub fn count(&self, rule: &str, text: &str) -> usize {
                let text: Vec<char> = text.chars().collect();
                self.ends(&self.0[rule], &text, 0).into_iter().filter(|end| *end == text.len()).count()
            }
        }
    }

    /// Lines with words the lists of common characters did not have, in one
    /// way each (two ways double the work for every piece the model tries).
    #[test]
    fn grammars_take_real_words_and_nothing_foreign() {
        for (language, lines) in [
            ("ja", &["ネオンが滲む駅前", "憂鬱な夜、僕は彷徨う", "蝋燭の灯が揺らめく", "躊躇いながら囁いた", "時々、誰かの声がする", "檸檬の香り", "ラーメン屋の暖簾をくぐる", "今日も一ヶ月ぶりの雨……", "あの日", "君と珈琲を飲む。"][..]),
            ("ko", &["뜨거운 햇살이 쏟아져", "됐어, 이제 괜찮아", "꿰맨 옷자락을 붙잡고", "펭귄처럼 뒤뚱거리네", "흩어진 꽃잎을 밟으며", "쌓인 눈 위를 걷는다"][..]),
            ("zh", &["窗外的雨，慢慢落下", "饕餮的夜", "我们都是彷徨的人", "踽踽独行在霓虹里", "听见了吗？", "囍字还贴在门上"][..]),
            ("yue", &["啱啱落完雨", "佢哋仲喺度等", "攰到瞓着咗", "唔好嬲啦，好冇", "冚好張被，早啲瞓", "靚嘅夜景㗎", "食埋啖餸先啦", "我諗緊你"][..]),
            ("de", &["Über den Dächern wächst das Grün", "Im Café steht dein Stuhl noch leer", "Größer als die Angst, süß und müd’", "„Bleib“, sagst du"][..]),
            ("fr", &["Où es-tu, mon cœur, ma sœur ?", "L’été s'en va, déjà, ça brûle", "Noël, le maïs, l'aiguë", "« Reviens », dit-elle à l'île"][..]),
            ("es", &["¿Dónde está mi corazón?", "¡Qué vergüenza, niño!", "Mañana será otro día"][..]),
            ("pt", &["Coração, não me deixe à toa", "Três avós, você e o pão", "Às vezes, lá fora, põe-se o sol"][..]),
            ("en", &["Don't let the café lights go down", "We’re half-way home, my love"][..]),
        ] {
            let grammar = gbnf::Grammar::new(&grammar(language, Length::Normal, false));
            for line in lines { assert_eq!(grammar.count("line", line), 1, "{language}: {line}"); }
            for (other, line) in [("zh", "窗外的雨慢慢落下"), ("ja", "雨の夜の駅で"), ("ko", "비 오는 밤 역에서"), ("en", "Here are the lyrics"), ("", "1. The first line"), ("", "Chorus: again"), ("", "<b>so it goes"), ("", "")] {
                let chinese = |l| matches!(l, "zh" | "yue");
                let latin = |l| matches!(l, "en" | "de" | "fr" | "es" | "pt");
                let own = language == other || (chinese(language) && chinese(other)) || (latin(language) && latin(other));
                assert_eq!(grammar.count("line", line) > 0, own, "{language}: {line}");
            }
        }
    }

    /// Whole answers, in every length, with and without the theme in front.
    #[test]
    fn grammars_give_the_form_that_is_checked() {
        for language in ["zh", "yue", "ja", "ko", "en", "de", "fr", "es", "pt"] {
            let line = match language { "zh" => "窗外的雨慢慢落下", "yue" => "佢哋仲喺度等", "ja" => "雨の夜の駅で待つ", "ko" => "비 오는 밤 역에서", _ => "La la la, oh my love" };
            for length in [Length::Short, Length::Normal, Length::Long] {
                let part = vec![line; length.lines()].join("\n");
                let text: Vec<String> = length.sections().iter().enumerate().map(|(i, tag)| if i == 0 { part.clone() } else { format!("{tag}\n{part}") }).collect();
                let text = text.join("\n\n");
                assert_eq!(gbnf::Grammar::new(&grammar(language, length, false)).count("root", &text), 1, "{language}");
                let Some((_, own)) = first_line(language) else { continue };
                let opens = gbnf::Grammar::new(&grammar(language, length, true));
                assert_eq!((opens.count("root", &format!("{own}\n\n[verse]\n{text}")), opens.count("root", &text)), (1, 0), "{language}");
                assert_eq!(opens.count("theme", "R&B, 90 BPM, lo-fi"), 1, "{language}");
            }
        }
    }

    /// The grammar allows whole blocks of characters; these are refused
    /// afterwards, whatever wrote them.
    #[test]
    fn characters_of_another_script_are_refused() {
        let sung = |line: &str| format!("[verse]\n{line}\n{line}");
        for line in ["车站の雨の夜", "这の夜に歌う", "听こえる声と时间"] { assert!(!fits(&sung(line), "ja"), "{line}"); }
        for line in ["駅の雨の夜に滲む", "檸檬と憂鬱の歌", "国の歌、学校の声"] { assert!(fits(&sung(line), "ja"), "{line}"); }
        for line in ["駅前的雨慢慢落下", "天気很好", "我读了一本読物"] { assert!(!fits(&sung(line), "zh") && !fits(&sung(line), "yue"), "{line}"); }
        for line in ["窗外的雨慢慢落下", "頭髮被風吹亂了", "国学会来，声与画"] { assert!(fits(&sung(line), "zh"), "{line}"); }
        for line in ["啱啱落完雨", "靚嘅夜景㗎", "佢哋仲喺度等，唔好嬲"] { assert!(fits(&sung(line), "yue"), "{line}"); }
    }

    /// The theme in another language opens the answer; its own does not.
    #[test]
    fn a_theme_in_another_language_is_put_into_it_first() {
        for (theme, language, opens) in [
            ("雨夜的车站，民谣", "de", true), ("雨夜的车站，民谣", "ja", true), ("雨夜的车站，民谣", "en", true), ("雨夜的车站，民谣", "zh", false), ("雨夜的车站，民谣", "yue", false),
            ("a rainy night at the station, and you are not with me", "zh", false), ("a rainy night at the station, and you are not with me", "fr", true),
            ("a rainy night at the station, and you are not with me", "en", false), ("a rainy night, folk", "en", false), ("a rainy night, folk", "ko", true),
            ("비 오는 밤의 역", "ko", false), ("雨の夜の駅、フォーク", "ja", false), ("Regennacht am Bahnhof und ich bin nicht mit dir", "de", false), ("Regennacht am Bahnhof und ich bin nicht mit dir", "es", true),
        ] {
            assert_eq!(opens_with_theme(theme, language), opens, "{theme} for {language}");
            let Turns { user, model, end } = crate::lyric_model::MODEL.turns;
            let text = prompt(&crate::lyric_model::MODEL.turns, language, theme, Length::Normal, opens);
            // Gemma's turns, and none of another model's.
            assert!(text.starts_with(user) && text.ends_with(&format!("{model}{}", if opens { "[theme]\n" } else { "[verse]\n" })), "{text}");
            assert!(!text.contains('｜') && !text.contains("<|User|>"), "{text}");
            // Cantonese as it is spoken is asked for, and only there.
            assert_eq!(text.contains("喺度"), language == "yue", "{text}");
            let request = text.rsplit(user).next().unwrap();
            assert!(request.contains(theme), "{text}");
            if matches!(language, "zh" | "yue") { continue; }
            // One example, whose answer the checks would take.
            assert_eq!((text.matches(user).count(), text.matches(end).count()), (2, 3), "{text}");
            let answer = text.split(model).nth(1).unwrap().split(end).next().unwrap();
            let words = answer.split_once("[verse]").unwrap().1;
            assert!(fits(&format!("[verse]{words}"), language) && complete(&format!("[verse]{words}"), Length::Normal), "{answer}");
            assert_eq!(gbnf::Grammar::new(&grammar(language, Length::Normal, opens)).count("root", if opens { answer.strip_prefix("[theme]\n").unwrap() } else { words.trim_start() }), 1, "{answer}");
        }
    }
}
