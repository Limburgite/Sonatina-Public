use super::{App, Reference, Pressed, LANGUAGES, LONGEST, SHORTEST, tr, theme, widgets, Pill, ICE, DIM};
use crate::chinese;
use crate::lyric_tools::Task;
use ams_sing::hanzi;
use eframe::egui::{self, pos2, vec2, Sense, Ui};

pub(super) struct Job {
    task: Task,
    pub writing: bool,
    lyrics_only: bool,
    // Snapshot when the user requests generation. Switching tracks while
    // the local model is running must not select a different source.
    source: Option<Reference>,
}

#[derive(Debug, PartialEq)]
enum Action { Song, Lyrics, Instrumental, Compose, Arrange, Backing }

/// What the user wrote, for looking up the words below: they are listed in
/// Simplified, and stand for the Traditional ones too (只寫歌詞, 不要人聲).
fn wording(caption: &str) -> String {
    hanzi::simplified(caption).to_lowercase()
}

fn action(instruction: &str, prediction: &str) -> Option<Action> {
    use Action::*;
    let prompt: String = wording(instruction).chars().filter(|c| !c.is_whitespace()).collect();
    let has = |parts: &[&str]| parts.iter().any(|s| prompt.contains(s));
    // Explicit restrictions take precedence over a small model's guess.
    if has(&["只写词","只写歌词","仅作词","只作词","仅写歌词","不要作曲","不作曲","lyricsonly","onlylyrics","onlythelyrics","justthelyrics",
        "歌詞だけ","歌詞のみ","가사만","nurdentext","nurtext","nurdenliedtext","sololaletra","sólolaletra","seulementlesparoles","apenasaletra","sóaletra"]) {
        return Some(Lyrics);
    }
    let arrange = has(&["改编","重新编曲","原曲旋律","原唱旋律","保留旋律","remix","rearrange"]);
    let instrumental = has(&["纯音乐","不要人声","无人声","无需人声","无歌词","不要歌词","instrumental","novocals",
        "インスト","歌なし","연주곡","보컬없이","ohnegesang","sinvoz","sansvoix","sansparoles","semvoz"])
        && !has(&["不要纯音乐","不是纯音乐","notinstrumental","インストではな","keininstrumental","noinstrumental","pasinstrumental","nãoinstrumental"]);
    if instrumental { return Some(if arrange { Backing } else { Instrumental }); }
    if arrange { return Some(Arrange); }
    if has(&["仅作曲","只作曲","只谱曲","保留歌词","用已有歌词","不要作词","composeonly"]) { return Some(Compose); }
    if has(&["重新作词","重写歌词","重新填词","改写歌词","生成新歌词","writenewlyrics","词曲","作词作曲","作曲作词","完整歌曲","一首歌","有歌词","带歌词","不要纯音乐","withvocals"]) {
        return Some(Song);
    }
    Some(match prediction {
        "song" => Song, "lyrics" => Lyrics, "instrumental" => Instrumental,
        "compose" => Compose, "arrange" => Arrange, "backing" => Backing, _ => return None,
    })
}

// The planner is advisory. If its result is malformed, keep explicit
// instructions and supplied lyrics, then use the form's normal song path.
// Never infer source access or an instrumental switch from a partial label.
fn resolve_plan<'a>(caption: &str, output: &'a str, supplied: bool) -> (Action, &'a str) {
    let mut fields = output.split_whitespace();
    let prediction = fields.next().unwrap_or_default();
    let code = fields.next().unwrap_or_default();
    let valid = fields.next().is_none() && (code == "auto" || LANGUAGES.iter().any(|(c,_)| *c == code))
        && action("", prediction).is_some();
    let (label, language) = if valid { (prediction, code) } else { ("song", "auto") };
    let mut mode = intent(caption, label, supplied).unwrap_or(Action::Song);
    // A guessed "compose" cannot be carried out without lyrics. Keep
    // explicit compose-only requests strict, otherwise draft new words.
    if mode == Action::Compose && !supplied && action(caption, "").is_none() {
        mode = Action::Song;
    }
    // "ein Lied über den Winter, Klavier": the planner takes the piano for
    // the whole wish. A song that was asked for is sung.
    if mode == Action::Instrumental && action(caption, "").is_none() && names_a_song(caption) {
        mode = Action::Song;
    }
    (mode, language)
}

/// The request names a song and denies nothing: words such as "no" or
/// "without" may mean the voice, and are left to the planner.
fn names_a_song(caption: &str) -> bool {
    let prompt = wording(caption);
    let words: Vec<&str> = prompt.split(|c: char| !c.is_alphanumeric()).collect();
    let word = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let part = |list: &[&str]| list.iter().any(|s| prompt.contains(s));
    (word(&["song", "lied", "canción", "cancion", "chanson", "canção"]) || part(&["歌", "노래"]))
        && !word(&["no", "not", "nobody", "without", "ohne", "kein", "keine", "nicht", "niemand", "sin", "nadie", "sans", "pas", "personne", "sem", "não", "ninguém"])
        && !part(&["不", "没", "无", "別", "别", "無", "なし", "ない", "なく", "없", "않", "말"])
}

fn needs_planner(caption: &str, ai_words: bool, instrumental: bool, supplied: bool) -> bool {
    if !ai_words || instrumental { return false; }
    match action(caption, "") {
        Some(Action::Compose | Action::Instrumental | Action::Backing) => false,
        Some(Action::Lyrics) => true,
        _ => !supplied || wants_rewrite(caption),
    }
}

fn wants_rewrite(caption: &str) -> bool {
    // A negated request must never replace a user's own lyrics. Treat
    // punctuation and smart apostrophes consistently across pasted prompts.
    let prompt: String = wording(caption).chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '\'' | '’' | '‘')).collect();
    ["重新作词","重写歌词","重新填词","改写歌词","生成新歌词","writenewlyrics"].iter().any(|s| prompt.contains(s))
        && !["不要重","不要改","不改","不重","保留歌词","不换词","不要生成新歌词","禁止重","禁止改","禁止生成新歌词","无需重","不必重","不用重","无需生成新歌词","不必生成新歌词",
             "保留原词","保留原歌词","notwritenewlyrics","dontwritenewlyrics","neverwritenewlyrics",
             "keepmylyrics","keepthelyrics","keeporiginallyrics","keeptheoriginallyrics","withoutrewriting"]
            .iter().any(|s| prompt.contains(s))
}

fn intent(prompt: &str, prediction: &str, supplied: bool) -> Option<Action> {
    let explicit = action(prompt, "");
    if explicit.is_some() { return explicit; }
    if supplied {
        return Some(match prediction {
            "arrange" | "backing" => Action::Arrange,
            _ => Action::Compose,
        });
    }
    action(prompt, prediction)
}

/// Only used for new text in the combined workflow. The text model
/// sometimes repeats the entire verse/chorus pair several times even
/// when asked for a short clip. Never cut a line in half or shorten a
/// user-supplied lyric, an imported lyric or a standalone preview.
fn fit_generated_draft(text: String, secs: f32, bpm: Option<u32>) -> String {
    if secs <= 0. || secs > 100. { return text; }
    let beats = secs * bpm.unwrap_or(96).clamp(60, 160) as f32 / 60.;
    let pairs = if secs <= 15. { 1 } else if secs <= 35. { 2 } else { 4 };
    let limit = pairs.min(((beats - 8.) / 14.).floor().max(1.) as usize);
    let mut groups: Vec<(&str, Vec<&str>)> = vec![];
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if line.starts_with('[') && line.ends_with(']') {
            groups.push((line, vec![]));
        } else {
            if groups.is_empty() { groups.push(("[verse]", vec![])); }
            if let Some((_, lines)) = groups.last_mut() { lines.push(line); }
        }
    }
    groups.retain(|(_, lines)| !lines.is_empty());
    let Some((tag, first)) = groups.first() else { return text };
    if groups.iter().map(|(_, lines)| lines.len()).sum::<usize>() <= limit * 2 { return text; }
    let chorus = groups.iter().skip(1).find(|(t, _)| {
        let t = t.to_lowercase();
        t.starts_with("[chorus") || t.starts_with("[refrain") || t.starts_with("[副歌")
    }).or_else(|| groups.get(1));
    let block = |label: &str, lines: &[&str], n| format!("{label}\n{}", lines[..lines.len().min(n)].join("\n"));
    match chorus {
        Some((hook, lines)) => format!("{}\n\n{}", block(tag, first, limit), block(hook, lines, limit)),
        None => block(tag, first, limit * 2),
    }
}

fn number_before(s: &str, suffix: &str) -> Option<u32> {
    s.match_indices(suffix).find_map(|(i,_)| {
        let part = s[..i].trim_end();
        let token = part.rsplit(|c: char| !c.is_ascii_digit()).next()?;
        if !token.is_empty() { return token.parse().ok(); }
        let digit = |c| "零一二三四五六七八九".chars().position(|v| v == c).map(|p| p as u32).or((c == '两').then_some(2));
        let mut chars = part.chars().rev();
        let c = chars.next()?;
        if c == '十' { return Some(chars.next().and_then(digit).unwrap_or(1)*10); }
        let ones = digit(c)?;
        if chars.next() == Some('十') { Some(chars.next().and_then(digit).unwrap_or(1)*10 + ones) } else { Some(ones) }
    })
}

pub(super) fn requested_bpm(caption: &str) -> Option<u32> {
    let lower = caption.to_lowercase();
    let before = number_before(&lower, "bpm");
    let after: Option<u32> = lower.split_once("bpm").and_then(|(_, tail)| {
        let v = tail.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '：' | '='));
        v.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
    });
    before.filter(|b| (30..=300).contains(b)).or(after.filter(|b| (30..=300).contains(b)))
}

/// An explicit request to sing the original voice over the new backing.
fn wants_original_voice(caption: &str) -> bool {
    let prompt = wording(caption);
    prompt.contains("保留原唱人声") && !["不要","不保留","无需","禁止","仅作词","只写词"].iter().any(|s| prompt.contains(s))
}

/// The lyric language the description names (a code of [`LANGUAGES`]), in
/// any language of the interface. Plain 中文 is the script the user reads.
pub(super) fn named_language(caption: &str) -> Option<&'static str> {
    let mut prompt = wording(caption);
    // Instruments and countries, not languages.
    for name in ["germany", "deutschland", "french horn", "spanish guitar", "portuguese guitar", "guitarra española", "guitarra portuguesa", "guitare espagnole", "spanische gitarre"] {
        prompt = prompt.replace(name, " ");
    }
    // A text with kana is not put into Simplified: both forms are listed.
    let names: [(&str, &[&str]); 11] = [(chinese::TRADITIONAL, &["繁体","繁體","正体中文","traditional chinese"]), (chinese::SIMPLIFIED, &["简体","簡体","simplified chinese"]),
        ("en", &["英语","英文","英語","영어","english","englisch","anglais","inglés","ingles","inglês"]),
        ("ja", &["日语","日文","日本语","日本語","일본어","japanese","japanisch","japonais","japonés","japonês"]),
        ("ko", &["韩语","韩文","韩国语","韓国語","한국어","한국말","korean","koreanisch","coréen","coreano"]),
        (chinese::CANTONESE, &["粤语","广东话","广东语","広東語","광둥어","cantonese","kantonesisch","cantonais","cantonés","cantonês"]),
        ("de", &["德语","德文","ドイツ語","독일어","german","deutsch","allemand","alemán","alemão"]),
        ("fr", &["法语","法文","フランス語","프랑스어","french","französisch","français","francés","francês"]),
        ("es", &["西班牙语","西语","スペイン語","스페인어","spanish","spanisch","espagnol","español","espanhol"]),
        ("pt", &["葡萄牙语","葡语","ポルトガル語","포르투갈어","portuguese","portugiesisch","portugais","portugués","português"]),
        ("", &["中文","国语","华语","中国语","中国語","중국어","mandarin","chinese","chinesisch","chinois","chino","chinês"])];
    // A name in letters begins a word: deutscher, but not capuchino.
    let named = |word: &str| prompt.match_indices(word).any(|(at, _)| {
        !word.starts_with(|c: char| (c as u32) < 0x250) || !prompt[..at].ends_with(char::is_alphabetic)
    });
    names.into_iter().find(|(_, words)| words.iter().any(|word| named(word)))
        .map(|(lang, _)| if lang.is_empty() { chinese::code(caption) } else { lang })
}

fn duration(s: &str) -> Option<f32> {
    let lower = wording(s);
    // Read a complete quantity. Looking only at the digits immediately
    // before "min" turned 1.5 minutes into five and "2 minor" into two.
    let amount = |units: &[&str]| {
        units.iter().find_map(|&unit| lower.match_indices(unit).find_map(|(i, _)| {
            let tail = &lower[i + unit.len()..];
            if unit.is_ascii() && tail.starts_with(|c: char| c.is_ascii_alphabetic()) { return None; }
            let prefix = lower[..i].trim_end();
            let digits = prefix.rsplit(|c: char| !c.is_ascii_digit()).next()?;
            if unit == "分" && tail.starts_with('贝') { return None; }
            if unit == "s" && !digits.is_empty() && prefix[..prefix.len()-digits.len()].ends_with("the ") { return None; }
            let n = if digits.is_empty() {
                if unit.is_ascii() { return None; }
                number_before(&lower[..i + unit.len()], unit)? as f32
            } else {
                let whole = &prefix[..prefix.len()-digits.len()];
                let decimal = whole.strip_suffix(['.', ',']).and_then(|s| {
                    let head = s.rsplit(|c: char| !c.is_ascii_digit()).next()?;
                    (!head.is_empty()).then(|| format!("{head}.{digits}"))
                });
                decimal.as_deref().unwrap_or(digits).parse::<f32>().ok()?
            };
            Some((n, tail.trim_start().starts_with('半')))
        }))
    };
    let seconds = amount(&["秒","seconds","second","secs","sec","초","sekunden","sek","segundos","seg","s"]).map_or(0., |v| v.0);
    let (minutes, half) = amount(&["分钟","分","minutes","minute","minuten","minutos","mins","min","분","m"]).unwrap_or((0.,false));
    let mut secs = minutes * 60. + seconds + if half { 30. } else { 0. };
    if secs == 0. && lower.contains("半分钟") { secs = 30.; }
    // Accept mm:ss only with a duration cue or as the full input, so
    // titles and descriptions such as "a train at 2:30" stay unchanged.
    if secs == 0. {
        for (i, _) in lower.match_indices(':') {
            let head = &lower[..i];
            let m = head.rsplit(|c: char| !c.is_ascii_digit()).next()?;
            let s = lower[i+1..].split(|c: char| !c.is_ascii_digit()).next()?;
            if m.is_empty() || m.len()>2 || s.len()!=2 || s >= "60" { continue; }
            let cue = head[..head.len()-m.len()].trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ':'|'：'|'='));
            if (cue.is_empty() && lower[i+1+s.len()..].trim().is_empty())
                || ["时长","长度","duration","length"].iter().any(|word| cue.ends_with(word)) {
                secs = m.parse::<f32>().ok()? * 60. + s.parse::<f32>().ok()?;
                break;
            }
        }
    }
    (secs.is_finite() && secs > 0.).then(|| secs.round().clamp(SHORTEST, LONGEST))
}

impl App {
    pub(super) fn assisted_controls(&mut self, ui: &mut Ui, width: f32, editable: bool, pressed: &mut Vec<Pressed>) {
        let can = editable && self.writer.lyric_job.is_none();
        let row = ui.allocate_exact_size(vec2(width, 36.0), Sense::hover()).0;
        let y = row.center().y;
        let (smart, _) = widgets::pill(ui, "smart", pos2(row.left(),y), 30.0, Some(&crate::icons::WAND),
            tr("智能创作"), Pill::Peach, can && (self.writer.instrumental || self.writer.preserve_lead || self.writer.lyric_draft.is_none()));
        let x = smart.rect.right() + 8.0;
        let hint = if self.writer.ai_words { tr("根据描述分析任务、生成歌词并作曲。支持纯音乐和独立作词。") }
            else { tr("AI 作词已关闭，智能创作将保留现有歌词。") };
        if smart.on_hover_text(hint).clicked() {
            pressed.push(Pressed::Smart);
        }
        let attached = self.writer.reference.is_some();
        let label = if attached { tr("解除引用") } else { tr("旋律改编") };
        let (button, _) = widgets::pill(ui, "arrange", pos2(x, y), 30.0, None, label,
            if attached { Pill::On } else { Pill::Frost }, can);
        let next = button.rect.right() + 8.0;
        if button.on_hover_text(tr("引用当前歌曲的原唱旋律作为乐谱条件。仅限有权使用的素材。")).clicked() {
            if attached {
                self.writer.detach_reference();
            } else if self.song.is_none() {
                pressed.push(Pressed::PickSource);
                self.info(tr("请先在曲库打开一首有原唱旋律的歌曲。"));
            } else if let Some(source) = self.song.as_ref().and_then(Reference::from_song) {
                self.writer.attach_reference(source);
            } else { self.error(tr("请先在曲库打开一首有原唱旋律的歌曲。")); }
        }
        if let Some(r) = &self.writer.reference {
            let import = tr("引用原词");
            let fits = next + widgets::pill_width(ui.painter(),import,false,28.0) < row.right();
            let at = if fits { pos2(next,y) } else { ui.allocate_exact_size(vec2(width,32.),Sense::hover()).0.left_center() };
            if widgets::pill(ui, "source-words", at, 28.0, None, import, Pill::Frost, can && !self.writer.preserve_lead && !r.words.trim().is_empty()).0.clicked() {
                let words = r.words.clone();
                self.writer.old_lyrics = Some(std::mem::replace(&mut self.writer.lyrics, words));
                self.writer.instrumental = false;
                self.writer.lyric_draft = None;
                self.writer.ai_words = false;
                self.writer.language.clear();
            }
            let label = format!("{} · {}  ·  {} BPM  ·  4/4", tr("原唱旋律"), r.title, r.bpm);
            ui.label(egui::RichText::new(label).size(12.5).color(ICE));
            if r.vocal.is_some() {
                ui.add_enabled_ui(can, |ui| {
                    ui.checkbox(&mut self.writer.preserve_lead, tr("保留原唱人声并生成新伴奏"));
                });
            }
        } else if let Some(song) = &self.song {
            let name = widgets::elide(ui.painter(), song.name(), theme::sans(12.0), (row.right()-next).max(0.0));
            ui.painter().text(pos2(next,y),egui::Align2::LEFT_CENTER,name,theme::sans(12.0),DIM);
        }
        ui.add_space(4.);
    }

    pub(crate) fn start_smart(&mut self, ctx: &egui::Context) {
        if self.writer.running() || self.writer.lyric_job.is_some() { return; }
        if self.writer.caption.trim().is_empty() {
            self.info(tr("请输入创作主题、风格或配器要求。"));
            return;
        }
        if self.writer.preserve_lead {
            if let Some(reason) = self.writer.blocked() { self.error(reason); return; }
            self.write_song(ctx);
            return;
        }
        if !self.writer.ai_words && !self.writer.instrumental {
            let instruction = action(&self.writer.caption, "");
            if instruction == Some(Action::Lyrics) || wants_rewrite(&self.writer.caption) {
                self.info(tr("AI 作词已关闭，智能创作将保留现有歌词。"));
                return;
            }
        }
        // Before minutes of work, not after them.
        if !self.may_use_ai(super::Pending::Smart) { return; }
        self.clear_lyric_error();
        // A manual or explicitly instrumental request needs no text model.
        // Preserve the warm composer and avoid analysing the loaded track
        // unless its melody could actually be needed.
        let w = &mut self.writer;
        let plan = needs_planner(&w.caption, w.ai_words, w.instrumental, !w.lyrics.trim().is_empty());
        let may_arrange = plan || matches!(action(&w.caption, ""), Some(Action::Arrange | Action::Backing))
            || wording(&w.caption).contains("保留原唱人声");
        let source = if may_arrange && w.reference.is_none() {
            self.song.as_ref().and_then(Reference::from_song)
        } else { None };
        // Said in so many words, the request decides whatever a model makes
        // of it: none is started for that (5 s on a card, 12 without).
        if !plan || action(&w.caption, "").is_some() {
            self.apply_smart(ctx, source, false, false, String::new());
            return;
        }
        let idle = w.take_idle_worker();
        w.smart = Some(Job { task: Task::plan(ctx.clone(), w.caption.clone(), idle), writing: false,
            lyrics_only: false, source });
    }

    pub(super) fn poll_smart(&mut self, ctx: &egui::Context) {
        let Some(result) = self.writer.smart.as_ref().and_then(|j| j.task.poll()) else { return };
        let Some(job) = self.writer.smart.take() else { return };
        let output = match result {
            Ok(value) => value,
            // The plan only advises: when its model could not answer (slow
            // computer, no memory left), the request is read from its own
            // words, as it already is when the answer makes no sense.
            Err(_) if !job.writing => String::new(),
            Err(e) => { self.error(e); return; }
        };
        self.apply_smart(ctx, job.source, job.writing, job.lyrics_only, output);
    }

    fn apply_smart(&mut self, ctx: &egui::Context, source: Option<Reference>, writing: bool, lyrics_only: bool, output: String) {
        let check = cfg!(debug_assertions) && self.launch.screenshot.is_some() && self.launch.screen.as_deref() == Some("write-smart");
        if writing {
            if lyrics_only {
                self.writer.instrumental = false;
                self.writer.lyric_draft = Some(output);
                if check { self.notes.push("smart: lyrics draft ready".into()); }
                return;
            }
            let words = fit_generated_draft(output, self.writer.duration, self.writer.bpm_for_request());
            self.writer.adopt_words(words);
        } else {
            let (mut mode, _) = resolve_plan(&self.writer.caption, &output,
                !self.writer.instrumental && !self.writer.lyrics.trim().is_empty());
            if self.writer.instrumental && mode != Action::Lyrics {
                // An explicit switch to instrumental also overrides generic
                // requests such as "write a song" in the description.
                mode = if matches!(mode, Action::Arrange | Action::Backing) { Action::Backing } else { Action::Instrumental };
            }
            if check { self.notes.push(format!("smart: {output:?} -> {mode:?}")); }
            // The classifier cannot opt the user into reusing a recording.
            // This requires the checkbox or an explicit source-vocal request.
            let keep = wants_original_voice(&self.writer.caption)
                && matches!(mode, Action::Arrange | Action::Backing | Action::Song);
            if keep { mode = Action::Backing; }
            if matches!(mode, Action::Arrange | Action::Backing) && self.writer.reference.is_none() {
                let Some(source) = source else {
                    self.error(tr("请先在曲库打开一首有原唱旋律的歌曲。")); return;
                };
                self.writer.attach_reference(source);
            }
            let w = &mut self.writer;
            if keep {
                if w.reference.as_ref().is_none_or(|r| r.vocal.is_none()) {
                    self.error(tr("请先在曲库打开一首有原唱旋律的歌曲。")); return;
                }
                w.preserve_lead = true;
            }
            if w.reference.is_none() {
                if let Some(d) = duration(&w.caption) { w.duration = d; }
            }
            let only = mode == Action::Lyrics;
            w.instrumental = matches!(mode, Action::Instrumental | Action::Backing);
            let rewrite = mode != Action::Compose && wants_rewrite(&w.caption);
            if mode == Action::Compose && w.lyrics.trim().is_empty() {
                self.error(tr("仅作曲模式需要提供歌词。"));
                return;
            }
            if mode == Action::Arrange && !rewrite && w.lyrics.trim().is_empty() {
                if let Some(r) = &w.reference { w.lyrics = r.words.clone(); }
            }
            if only || (!w.instrumental && (w.lyrics.trim().is_empty() || rewrite)) {
                if !w.ai_words {
                    self.info(if only || rewrite { tr("AI 作词已关闭，智能创作将保留现有歌词。") }
                        else { tr("请填写歌词或开启 AI 作词。") });
                    return;
                }
                // An explicit choice in the language picker takes priority over inference.
                if w.language.is_empty() {
                    // By the words of the request. The planner's guess is not
                    // used: it says "auto" for a request in Japanese or
                    // Korean, and "ko" for a quiet piano instrumental.
                    if let Some(lang) = named_language(&w.caption) { w.language = lang.into(); }
                }
                let (lang, form) = w.words_language();
                let idle = w.take_idle_worker();
                w.smart = Some(Job { task: Task::write(ctx.clone(),w.caption.clone(),lang.to_owned(),form,w.duration,idle),
                    writing:true, lyrics_only:only, source:None });
                return;
            }
        }
        if let Some(reason) = self.writer.blocked() { self.error(reason); return; }
        if check {
            let req = self.writer.request();
            self.notes.push(format!("smart: lyrics={} instrumental={} reference={} duration={} bpm={:?}", req.lyrics.lines().count(),req.instrumental,req.reference_abc.is_some(),req.duration,req.bpm));
            let started = self.writer.generate(&self.env.library,ctx);
            if let Err(e) = started { self.error(e); }
        } else {
            self.write_song(ctx);
        }
    }
}

/// Where the request itself decides, no answer of the planner changes
/// anything: it need not be asked.
#[test]
fn a_plain_request_needs_no_answer_from_the_planner() {
    for caption in ["只写歌词", "写一首歌，词曲", "纯音乐，钢琴", "改编这首歌", "重新填词，女声", "instrumental piano", "only lyrics, about rain"] {
        assert!(action(caption, "").is_some(), "{caption}");
        for supplied in [false, true] {
            let without = resolve_plan(caption, "", supplied).0;
            for said in ["song auto", "lyrics en", "instrumental auto", "compose zh", "arrange auto", "backing auto", "nonsense"] {
                assert_eq!(resolve_plan(caption, said, supplied).0, without, "{caption}: {said}");
            }
        }
    }
}

#[test]
fn pasted_requests_preserve_words_and_parse_durations_as_whole_values() {
    for s in ["Do not write new lyrics", "Don’t write new lyrics", "不要生成新歌词", "保留原词，禁止重新填词"] {
        assert!(!wants_rewrite(s), "{s}");
    }
    assert!(wants_rewrite("write\nnew lyrics"));
    assert_eq!(action("only\nlyrics", ""), Some(Action::Lyrics));
    for (prompt, secs) in [("1.5分钟",90.),("0.5 min",30.),("一分半",90.),("2分30秒",150.),
        ("半分钟",30.),("2m30s",150.),("时长 2:30",150.),("duration: 01:45",105.),("90s, 100 BPM",90.)] {
        assert_eq!(duration(prompt),Some(secs),"{prompt}");
    }
    for s in ["a train at 2:30","2 minor chords","4 strings","20分贝","时长 1:79","story of the 80s rock scene"] {
        assert_eq!(duration(s),None,"{s}");
    }
}

#[test]
fn explicit_constraints_override_an_incorrect_planner_label() {
    assert_eq!(intent("温柔清晰的女声", "instrumental", true),Some(Action::Compose));
    assert_eq!(intent("纯音乐，无人声", "song", true),Some(Action::Instrumental));
    assert_eq!(intent("只作曲，保留歌词", "lyrics", true),Some(Action::Compose));
    assert_eq!(action("只写歌词，不要作曲", "song"),Some(Action::Lyrics));
    assert_eq!(action("改编这首歌，纯音乐", "song"),Some(Action::Backing));
    assert_eq!(action("保留歌词，只作曲", "song"),Some(Action::Compose));
    assert_eq!(action("春天的抒情钢琴", "instrumental"),Some(Action::Instrumental));
    assert_eq!(action("雨天", "unknown"),None);
    assert_eq!(intent("中文民谣", "lyrics", true),Some(Action::Compose));
    assert_eq!(intent("仅作词", "song", true),Some(Action::Lyrics));
    assert!(wants_rewrite("重新填词，女声独唱"));
    assert!(!wants_rewrite("不要改写歌词"));
    assert_eq!(duration("一首 2分30秒 的歌"), Some(150.));
    assert_eq!(duration("20 seconds, 110 BPM"),Some(20.));
    assert_eq!(duration("三分钟摇滚"),Some(180.));
    assert_eq!(duration("四十五秒"),Some(45.));
    assert_eq!(duration("三十秒"),Some(30.));
}

/// The same requests in Traditional: they were not understood at all.
#[test]
fn requests_are_understood_in_traditional_chinese() {
    assert_eq!(action("只寫歌詞，不要作曲", "song"), Some(Action::Lyrics));
    assert_eq!(action("純音樂，不要人聲", "song"), Some(Action::Instrumental));
    assert_eq!(action("改編這首歌，純音樂", "song"), Some(Action::Backing));
    assert_eq!(action("重新編曲", "song"), Some(Action::Arrange));
    assert_eq!(action("保留歌詞，只譜曲", "song"), Some(Action::Compose));
    assert_eq!(action("寫一首關於雨的歌，有歌詞", ""), Some(Action::Song));
    assert!(wants_rewrite("重新填詞，女聲獨唱") && !wants_rewrite("不要改寫歌詞"));
    assert!(wants_original_voice("保留原唱人聲，改成爵士") && !wants_original_voice("不要保留原唱人聲"));
    assert_eq!(duration("兩分鐘的搖滾"), Some(120.));
    for (caption, code) in [("英語搖滾", "en"), ("韓語抒情", "ko"), ("粵語老歌", "yue"), ("德語民謠", "de"), ("繁體中文民謠", "zh-hant"), ("繁体中文民谣", "zh-hant"), ("簡體中文民謠", "zh"), ("國語民謠", "zh-hant")] {
        assert_eq!(named_language(caption), Some(code), "{caption}");
    }
    assert_eq!(named_language("雨夜的民謠"), None);
}

/// Named in any language of the interface; an instrument is not a language.
#[test]
fn a_language_is_found_by_its_name_in_every_interface_language() {
    for (code, captions) in [
        ("en", ["英语摇滚", "英語の歌、海", "영어로 된 팝송", "a song in English", "una canción en inglés", "une chanson en anglais", "ein englisches Lied", "uma música em inglês"]),
        ("ja", ["日语抒情", "日本語のロック", "일본어 발라드", "a Japanese ballad", "en japonés", "en japonais", "japanischer Pop", "em japonês"]),
        ("ko", ["韩语舞曲", "韓国語の歌", "한국어 노래", "Korean pop", "en coreano", "en coréen", "auf Koreanisch", "em coreano"]),
        ("de", ["德语民谣", "ドイツ語で", "독일어 노래", "sung in German", "en alemán", "en allemand", "auf Deutsch", "em alemão"]),
        ("fr", ["法语香颂", "フランス語で", "프랑스어로", "in French", "en francés", "en français", "auf Französisch", "em francês"]),
        ("es", ["西班牙语", "スペイン語で", "스페인어로", "in Spanish", "en español", "en espagnol", "auf Spanisch", "em espanhol"]),
        ("pt", ["葡萄牙语", "ポルトガル語で", "포르투갈어로", "in Portuguese", "en portugués", "en portugais", "auf Portugiesisch", "em português"]),
        ("yue", ["粤语老歌", "広東語の歌", "광둥어 노래", "in Cantonese", "en cantonés", "en cantonais", "auf Kantonesisch", "em cantonês"]),
    ] {
        for caption in captions { assert_eq!(named_language(caption), Some(code), "{caption}"); }
    }
    for caption in ["French horn and strings", "Spanish guitar at night", "ein Zug durch Deutschland", "un capuchino por la mañana", "雨の夜の駅", "비 오는 밤", "quiet piano instrumental"] {
        assert_eq!(named_language(caption), None, "{caption}");
    }
    for caption in ["歌詞だけ書いて、雨の歌", "가사만 써 줘", "nur den Text schreiben", "just the lyrics, please"] { assert_eq!(action(caption, "song"), Some(Action::Lyrics), "{caption}"); }
    for caption in ["ピアノのインスト", "피아노 연주곡", "Klavier ohne Gesang", "piano sin voz"] { assert_eq!(action(caption, "song"), Some(Action::Instrumental), "{caption}"); }
    assert_eq!((duration("30초"), duration("2분"), duration("45 Sekunden"), duration("30 segundos")), (Some(30.), Some(120.), Some(45.), Some(30.)));
}

#[test]
fn short_generated_songs_keep_the_hook_and_drop_repeated_sections() {
    let repeated = "[verse]\nA\nB\nC\nD\n\n[bridge]\nX\nY\n\n[chorus]\nE\nF\nG\nH\n\n[verse]\nI\nJ".to_owned();
    assert_eq!(fit_generated_draft(repeated.clone(),25.,Some(96)), "[verse]\nA\nB\n\n[chorus]\nE\nF");
    assert_eq!(fit_generated_draft(repeated.clone(),15.,None), "[verse]\nA\n\n[chorus]\nE");
    assert_eq!(fit_generated_draft(repeated.clone(),60.,None), "[verse]\nA\nB\nC\nD\n\n[chorus]\nE\nF\nG\nH");
    assert_eq!(fit_generated_draft(repeated.clone(),0.,None), repeated);
    assert_eq!(fit_generated_draft(repeated.clone(),180.,None), repeated);
    assert_eq!(fit_generated_draft("[verse]\nA\nB\nC\nD".into(),10.,None), "[verse]\nA\nB");
}

#[test]
fn manual_and_instrumental_requests_skip_the_text_model() {
    assert!(!needs_planner("中文民谣", true, false, true));
    assert!(!needs_planner("只谱曲", true, false, false));
    assert!(!needs_planner("一首歌", true, true, false));
    assert!(!needs_planner("伴奏", false, false, false));
    assert!(!needs_planner("改编这首歌，纯音乐", true, false, false));
    assert!(needs_planner("重新填词", true, false, true));
    assert!(needs_planner("只写歌词", true, false, true));
    assert!(needs_planner("描述中国北方一个资源枯竭的小镇", true, false, false));
}

#[test]
fn incomplete_plan_uses_form_and_preserves_user_constraints() {
    let town = "描述中国北方一个资源枯竭的小镇";
    for invalid in ["", "arrange", "invalid fr", "instrumental unknown", "song auto ???"] {
        assert_eq!(resolve_plan(town, invalid, false), (Action::Song, "auto"));
        assert_eq!(resolve_plan(town, invalid, true), (Action::Compose, "auto"));
        assert_eq!(resolve_plan("只写歌词", invalid, false), (Action::Lyrics, "auto"));
    }
    assert_eq!(resolve_plan(town, "song auto", false), (Action::Song, "auto"));
    assert_eq!(resolve_plan(town, "compose zh", false), (Action::Song, "zh"));
    assert_eq!(resolve_plan("只谱曲，保留歌词", "compose zh", false), (Action::Compose, "zh"));
    assert_eq!(resolve_plan("改编这首歌", "song zh", false), (Action::Arrange, "zh"));
}

/// An instrument in the request made the planner say "instrumental".
#[test]
fn a_song_that_was_asked_for_is_sung() {
    for caption in ["ein Lied über den Winter, Klavier", "a song about rain, solo piano", "una canción sobre el mar, guitarra", "une chanson d'hiver, violon", "uma canção de verão, violão", "冬の歌、ピアノ", "겨울 노래, 피아노", "写首歌，钢琴"] {
        assert_eq!(resolve_plan(caption, "instrumental auto", false).0, Action::Song, "{caption}");
    }
    for caption in ["Klavier zum Einschlafen, das Lied singt niemand", "a song nobody sings, piano", "a song without words", "歌は入れないで、ピアノ", "钢琴，不用唱歌", "노래 없이 피아노", "春天的抒情钢琴", "songbirds, harp"] {
        assert_eq!(resolve_plan(caption, "instrumental auto", false).0, Action::Instrumental, "{caption}");
    }
    assert_eq!(resolve_plan("a song about rain, instrumental", "song en", false).0, Action::Instrumental);
}
