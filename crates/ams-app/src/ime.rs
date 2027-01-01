//! Readings of Chinese and Japanese text from the Windows input methods
//! (the "reverse conversion" of the COM interface `IFELanguage`).
//!
//! * Chinese, "MSIME.China" (Microsoft Pinyin): its `GetPhonetic` answers
//!   E_NOTIMPL, so `GetJMorphResult` is asked for pinyin (FELANG_REQ_REV,
//!   FELANG_CMODE_PINYIN). It returns the syllables with tone marks run
//!   together, and where each character's syllable starts; polyphonic
//!   characters are read in context (行长 hángzhǎng, 行走 xíngzǒu).
//! * Japanese, "MSIME.Japan": `GetPhonetic` gives the kana reading of a run
//!   of text; when it has none, `GetJMorphResult` is asked the same.
//!
//! The input method is a DLL loaded into whoever asks, and the Chinese one
//! fills some fields of its answer with leftovers (`pwchRead`, `cchRead`
//! are not set). Asking runs in a child process (this program started with
//! `--ime <ProgID>`), so a fault in the input method cannot take the app
//! down: the parent sends the texts on standard input and reads one answer
//! per line. Every pointer in an answer is checked to lie inside the block
//! the input method returned before anything is read through it, and every
//! answer is checked to be what was asked for (pinyin syllables, kana); a
//! child that dies is started again after the text it died on, a few times
//! at most. When the input method is not installed, not usable, or gives no
//! reading for anything, the language has no pronunciation line on this
//! computer and the interface says so.

use ams_sing::reading::Script;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

/// One line of the child's answer.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Line {
    /// The input method cannot be used at all.
    Unavailable(String),
    /// Query `i` read as `reading` (pinyin syllables separated by spaces,
    /// or kana).
    Read { i: usize, reading: String },
    /// Query `i` has no reading.
    Missed { i: usize, why: String },
}

/// The ProgID of the input method that reads `script`.
pub fn progid(script: Script) -> Option<&'static str> {
    match script {
        Script::Chinese => Some("MSIME.China"),
        Script::Japanese => Some("MSIME.Japan"),
        Script::Korean => None,
    }
}

/// A pinyin syllable as the input method writes it: lower-case letters,
/// tone marks on the vowels, ü.
pub fn is_pinyin(s: &str) -> bool {
    let n = s.chars().count();
    (1..=7).contains(&n) && s.chars().all(|c| c.is_ascii_lowercase() || "āáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜüêếềńňǹḿ".contains(c))
}

/// A kana reading: hiragana, katakana and the long-vowel mark only.
pub fn is_kana_reading(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| matches!(c as u32, 0x3041..=0x3096 | 0x309D..=0x309E | 0x30A1..=0x30FA | 0x30FC..=0x30FE))
}

/// Why a language has no readings here.
#[derive(Clone, Debug, PartialEq)]
pub struct Unavailable(pub String);

/// Read `queries` with the input method `progid`, in a child process.
/// Each answer is `None` when there was no reading for that text. Gives up
/// on the whole language when the input method cannot be used or reads
/// nothing at all.
pub fn look_up(progid: &str, queries: &[String]) -> Result<Vec<Option<String>>, Unavailable> {
    let mut answers: Vec<Option<String>> = vec![None; queries.len()];
    if queries.is_empty() {
        return Ok(answers);
    }
    let exe = std::env::current_exe().map_err(|e| Unavailable(e.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(30) + Duration::from_millis(50 * queries.len() as u64);
    let mut next = 0;
    let mut deaths = 0;
    while next < queries.len() {
        let batch = &queries[next..];
        let answered = run_child(&exe, progid, batch, deadline, &mut answers[next..])?;
        if answered >= batch.len() {
            break;
        }
        // The child stopped at `answered`: skip that text and go on.
        deaths += 1;
        if deaths > 3 || Instant::now() >= deadline {
            break;
        }
        next += answered + 1;
    }
    if answers.iter().all(Option::is_none) {
        return Err(Unavailable("no readings".into()));
    }
    Ok(answers)
}

/// Run one child on `batch`; fill in `answers`. Returns how many texts it
/// got through (all of them unless it died or hung).
fn run_child(exe: &std::path::Path, progid: &str, batch: &[String], deadline: Instant, answers: &mut [Option<String>]) -> Result<usize, Unavailable> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(exe);
    command.arg("--ime").arg(progid).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| Unavailable(e.to_string()))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(serde_json::to_string(batch).unwrap_or_default().as_bytes());
    }
    let stdout = child.stdout.take();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let Some(stdout) = stdout else { return };
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut done = 0;
    let mut result = Ok(());
    while done < batch.len() {
        let wait = deadline.saturating_duration_since(Instant::now());
        let Ok(text) = rx.recv_timeout(wait) else { break };
        match serde_json::from_str::<Line>(&text) {
            Ok(Line::Unavailable(why)) => {
                result = Err(Unavailable(why));
                break;
            }
            Ok(Line::Read { i, reading }) if i < batch.len() => {
                answers[i] = Some(reading);
                done = done.max(i + 1);
            }
            Ok(Line::Missed { i, .. }) if i < batch.len() => done = done.max(i + 1),
            _ => {}
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    result.map(|()| done)
}

/// The child: read the texts from standard input, answer each on its own
/// line. Returns the process exit code.
pub fn serve(progid: &str) -> i32 {
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let queries: Vec<String> = serde_json::from_str(&input).unwrap_or_default();
    let mut out = std::io::stdout().lock();
    let mut say = |line: Line| {
        let _ = writeln!(out, "{}", serde_json::to_string(&line).unwrap_or_default());
        let _ = out.flush();
    };
    let chinese = progid == "MSIME.China";
    match com::InputMethod::open(progid) {
        Err(why) => {
            say(Line::Unavailable(why));
            2
        }
        Ok(ime) => {
            for (i, text) in queries.iter().enumerate() {
                let answer = if chinese { ime.pinyin(text).map(|s| s.join(" ")) } else { ime.kana(text) };
                say(match answer {
                    Ok(reading) => Line::Read { i, reading },
                    Err(why) => Line::Missed { i, why },
                });
            }
            0
        }
    }
}

#[cfg(windows)]
mod com {
    use std::ffi::c_void;
    use std::ptr::{addr_of, null_mut};

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Guid(u32, u16, u16, [u8; 8]);

    #[link(name = "ole32", kind = "raw-dylib")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, flags: u32) -> i32;
        fn CoUninitialize();
        fn CLSIDFromProgID(progid: *const u16, clsid: *mut Guid) -> i32;
        fn CoCreateInstance(clsid: *const Guid, outer: *mut c_void, context: u32, iid: *const Guid, out: *mut *mut c_void) -> i32;
        fn CoTaskMemFree(block: *mut c_void);
    }
    #[link(name = "oleaut32", kind = "raw-dylib")]
    extern "system" {
        fn SysAllocStringLen(text: *const u16, len: u32) -> *mut u16;
        fn SysFreeString(text: *mut u16);
        fn SysStringLen(text: *const u16) -> u32;
    }

    /// `IFELanguage` (msime.h): IUnknown, then Open, Close,
    /// GetJMorphResult, GetConversionModeCaps, GetPhonetic, GetConversion.
    #[repr(C)]
    struct Vtbl {
        query_interface: usize,
        add_ref: usize,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        open: unsafe extern "system" fn(*mut c_void) -> i32,
        close: unsafe extern "system" fn(*mut c_void) -> i32,
        morph: unsafe extern "system" fn(*mut c_void, u32, u32, i32, *const u16, *mut u32, *mut *mut Morrslt) -> i32,
        caps: usize,
        phonetic: unsafe extern "system" fn(*mut c_void, *mut u16, i32, i32, *mut *mut u16) -> i32,
        conversion: usize,
    }

    /// `MORRSLT`, byte-packed as msime.h declares it (`#pragma pack(1)`).
    #[repr(C, packed)]
    struct Morrslt {
        size: u32,
        output: *const u16,
        output_len: u16,
        read: *const u16,
        read_len: u16,
        input_pos: *const u16,
        output_word: *const u16,
        read_word: *const u16,
        mono_ruby: *const u16,
        words: *const c_void,
        word_count: i32,
        private: *mut c_void,
    }

    const IID_IFELANGUAGE: Guid = Guid(0x019F_7152, 0xE6DB, 0x11D0, [0x83, 0xC3, 0x00, 0xC0, 0x4F, 0xDD, 0xB8, 0x2E]);
    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const CLSCTX_LOCAL_SERVER: u32 = 0x4;
    const FELANG_REQ_REV: u32 = 0x0003_0000;
    const FELANG_CMODE_HIRAGANAOUT: u32 = 0x0;
    const FELANG_CMODE_PINYIN: u32 = 0x100;

    pub struct InputMethod {
        object: *mut c_void,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    impl InputMethod {
        pub fn open(progid: &str) -> Result<Self, String> {
            // SAFETY: plain COM start-up; every out-pointer is a local.
            unsafe {
                let hr = CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED);
                if hr < 0 {
                    return Err(format!("CoInitializeEx {hr:#x}"));
                }
                let mut clsid = Guid::default();
                let hr = CLSIDFromProgID(wide(progid).as_ptr(), &mut clsid);
                if hr < 0 {
                    return Err(format!("{progid} is not installed ({hr:#x})"));
                }
                let mut object = null_mut();
                let hr = CoCreateInstance(&clsid, null_mut(), CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER, &IID_IFELANGUAGE, &mut object);
                if hr < 0 || object.is_null() {
                    return Err(format!("{progid} cannot be created ({hr:#x})"));
                }
                let ime = InputMethod { object };
                let hr = (ime.vtbl().open)(object);
                if hr < 0 {
                    return Err(format!("{progid} does not open ({hr:#x})"));
                }
                Ok(ime)
            }
        }

        fn vtbl(&self) -> &Vtbl {
            // SAFETY: a COM object starts with its vtable pointer.
            unsafe { &**(self.object as *const *const Vtbl) }
        }

        /// Reverse conversion of `text`: the output string and, per input
        /// character, where its part of the output starts (one more entry
        /// for the end). Only what lies inside the returned block is read.
        fn reverse(&self, text: &str, mode: u32) -> Result<(Vec<u16>, Vec<u16>), String> {
            let input = wide(text);
            let n = input.len() - 1;
            if n == 0 || n > 2000 {
                return Err("empty or too long".into());
            }
            let mut result: *mut Morrslt = null_mut();
            // SAFETY: the input is NUL-terminated (the Chinese input method
            // reads up to the NUL whatever the count says); the result block
            // is checked before it is read and freed with CoTaskMemFree.
            unsafe {
                let hr = (self.vtbl().morph)(self.object, FELANG_REQ_REV, mode, n as i32, input.as_ptr(), null_mut(), &mut result);
                if hr != 0 || result.is_null() {
                    return Err(format!("GetJMorphResult {hr:#x}"));
                }
                let block = result as usize;
                let size = addr_of!((*result).size).read_unaligned() as usize;
                let output = addr_of!((*result).output).read_unaligned();
                let len = addr_of!((*result).output_len).read_unaligned() as usize;
                let ruby = addr_of!((*result).mono_ruby).read_unaligned();
                let inside = |p: *const u16, count: usize| !p.is_null() && (p as usize) >= block && (p as usize) + count * 2 <= block + size && (p as usize) % 2 == 0;
                let answer = if size < std::mem::size_of::<Morrslt>() || size > 1 << 20 || !inside(output, len) {
                    Err("answer out of bounds".to_string())
                } else {
                    let text = std::slice::from_raw_parts(output, len).to_vec();
                    let starts = if inside(ruby, n + 1) { std::slice::from_raw_parts(ruby, n + 1).to_vec() } else { Vec::new() };
                    Ok((text, starts))
                };
                CoTaskMemFree(result as *mut c_void);
                answer
            }
        }

        /// One pinyin syllable per character of `text` (Chinese characters
        /// only).
        pub fn pinyin(&self, text: &str) -> Result<Vec<String>, String> {
            let (output, starts) = self.reverse(text, FELANG_CMODE_PINYIN)?;
            let n = text.encode_utf16().count();
            let ok = starts.len() == n + 1 && starts[0] == 0 && starts[n] as usize == output.len() && starts.windows(2).all(|w| w[0] < w[1]);
            if !ok {
                return Err("syllables do not line up with the characters".into());
            }
            let syllables: Vec<String> = starts.windows(2).map(|w| String::from_utf16_lossy(&output[w[0] as usize..w[1] as usize])).collect();
            if !syllables.iter().all(|s| super::is_pinyin(s)) {
                return Err(format!("not pinyin: {syllables:?}"));
            }
            Ok(syllables)
        }

        /// The kana reading of `text`.
        pub fn kana(&self, text: &str) -> Result<String, String> {
            let units: Vec<u16> = text.encode_utf16().collect();
            // SAFETY: the BSTR is made and freed here; the answer is a BSTR
            // the caller frees.
            let phonetic = unsafe {
                let bstr = SysAllocStringLen(units.as_ptr(), units.len() as u32);
                let mut out: *mut u16 = null_mut();
                let hr = (self.vtbl().phonetic)(self.object, bstr, 1, -1, &mut out);
                SysFreeString(bstr);
                if hr == 0 && !out.is_null() {
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(out, SysStringLen(out) as usize));
                    SysFreeString(out);
                    Some(s)
                } else {
                    if !out.is_null() {
                        SysFreeString(out);
                    }
                    None
                }
            };
            let reading = match phonetic {
                Some(s) => s,
                None => String::from_utf16_lossy(&self.reverse(text, FELANG_CMODE_HIRAGANAOUT)?.0),
            };
            if super::is_kana_reading(&reading) {
                Ok(reading)
            } else {
                Err(format!("not kana: {reading}"))
            }
        }
    }

    impl Drop for InputMethod {
        fn drop(&mut self) {
            // SAFETY: the object was opened in `open`.
            unsafe {
                (self.vtbl().close)(self.object);
                (self.vtbl().release)(self.object);
                CoUninitialize();
            }
        }
    }
}

#[cfg(not(windows))]
mod com {
    pub struct InputMethod;
    impl InputMethod {
        pub fn open(_progid: &str) -> Result<Self, String> {
            Err("input methods are read through Windows".into())
        }
        pub fn pinyin(&self, _text: &str) -> Result<Vec<String>, String> {
            Err(String::new())
        }
        pub fn kana(&self, _text: &str) -> Result<String, String> {
            Err(String::new())
        }
    }
}

/// Ask the input method in this process (tests only: the app always asks
/// through a child).
#[cfg(test)]
fn in_process(progid: &str, queries: &[&str]) -> Result<Vec<Result<String, String>>, String> {
    let ime = com::InputMethod::open(progid)?;
    Ok(queries.iter().map(|q| if progid == "MSIME.China" { ime.pinyin(q).map(|s| s.join(" ")) } else { ime.kana(q) }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_pinyin_and_kana() {
        assert!(is_pinyin("zhuāng") && is_pinyin("lǜ") && is_pinyin("le") && is_pinyin("ńg"));
        assert!(!is_pinyin("") && !is_pinyin("Zhang") && !is_pinyin("ni3") && !is_pinyin("你") && !is_pinyin("abcdefgh"));
        assert!(is_kana_reading("きょうはラーメン"));
        assert!(!is_kana_reading("今日") && !is_kana_reading("") && !is_kana_reading("kyou"));
    }

    /// The input methods of the computer the tests run on, for real. What
    /// is installed differs from computer to computer: this prints what it
    /// found, and checks the readings of any that work.
    #[test]
    fn input_methods_of_this_computer() {
        let chinese = in_process("MSIME.China", &["银行行长在行走", "把晚风折成一只纸船", "重庆的重量", "你", "绿", "了解好了吗"]);
        println!("MSIME.China: {chinese:?}");
        if let Ok(answers) = &chinese {
            let read: Vec<&str> = answers.iter().filter_map(|a| a.as_deref().ok()).collect();
            if !read.is_empty() {
                // Polyphones in context.
                assert_eq!(read[0], "yín háng háng zhǎng zài xíng zǒu");
                assert_eq!(answers[2].as_deref(), Ok("chóng qìng de zhòng liàng"));
                assert_eq!(answers[3].as_deref(), Ok("nǐ"));
            }
        }
        let japanese = in_process("MSIME.Japan", &["今日は晴れ", "東京"]);
        println!("MSIME.Japan: {japanese:?}");
        if let Ok(answers) = &japanese {
            if let Some(Ok(reading)) = answers.first() {
                assert_eq!(reading, "きょうははれ");
            }
        }
        // A ProgID that does not exist is a clean refusal.
        assert!(in_process("MSIME.Nowhere", &["x"]).is_err());
    }
}
