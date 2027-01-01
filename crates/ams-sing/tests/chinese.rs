//! Whole lyric lines put into Traditional Chinese, against answers written
//! by hand before anything was converted.
//!
//! `chinese/taiwan-*.tsv` and `chinese/cantonese-*.tsv` hold the Simplified
//! line and, after a tab, the right one; `[ab]` means that both are usual.
//! The word list was improved with the `a` files. The `b` files were kept
//! back until the list was done: of 312 lines for Taiwan 22 had been wrong
//! and 6 still were, of 71 in Cantonese 34 and 8; what they showed was put
//! right after that. The `c` files were written then, as a second blind test:
//! 3 of 141 lines (8 with OpenCC's list alone) and none of 30 (11) were
//! wrong. The `d` files come from the reviewer, who had not made the list:
//! of 373 lines for Taiwan 17 were wrong with OpenCC's list alone and 5 with
//! ours, of 75 in Cantonese 17 and 3; put right since (two lines that do not
//! look Cantonese by themselves need their song). `chinese/phrases.tsv` has
//! everyday phrases whose words meet at an ambiguous character. Run with
//! `--nocapture` to see every wrong line.

use ams_sing::hanzi::{convert, simplified, Form};

/// The answer with each `[ab]` taken as its first form, and whether `line`
/// is the answer or one of its other forms.
fn first(answer: &str) -> String {
    let mut out = String::new();
    let mut choice: Option<usize> = None;
    for c in answer.chars() {
        match (c, choice) {
            ('[', _) => choice = Some(0),
            (']', _) => choice = None,
            (_, Some(n)) => {
                if n == 0 { out.push(c) }
                choice = Some(n + 1);
            }
            _ => out.push(c),
        }
    }
    out
}

fn right(line: &str, answer: &str) -> bool {
    let mut line = line.chars();
    let mut rest = answer.chars();
    while let Some(c) = rest.next() {
        let Some(is) = line.next() else { return false };
        if c == '[' {
            let any: Vec<char> = rest.by_ref().take_while(|c| *c != ']').collect();
            if !any.contains(&is) { return false }
        } else if is != c {
            return false;
        }
    }
    line.next().is_none()
}

/// Two ways of writing one word in Hong Kong count as one: what people
/// type and the official list of forms.
fn typed_in_hong_kong(line: &str) -> String {
    line.chars().map(|c| match c { '説' => '說', '閲' => '閱', '温' => '溫', '税' => '稅', '脱' => '脫', '衞' => '衛', '户' => '戶', '枱' => '檯', '鋭' => '銳', '悦' => '悅', '卧' => '臥', '藴' => '蘊', '鈎' => '鉤', '囱' => '囪', '檐' => '簷', c => c }).collect()
}

struct Set {
    name: &'static str,
    text: &'static str,
}

const TAIWAN: [Set; 4] = [
    Set { name: "taiwan-a", text: include_str!("chinese/taiwan-a.tsv") },
    Set { name: "taiwan-b", text: include_str!("chinese/taiwan-b.tsv") },
    Set { name: "taiwan-c", text: include_str!("chinese/taiwan-c.tsv") },
    Set { name: "taiwan-d", text: include_str!("chinese/taiwan-d.tsv") },
];
const CANTONESE: [Set; 4] = [
    Set { name: "cantonese-a", text: include_str!("chinese/cantonese-a.tsv") },
    Set { name: "cantonese-b", text: include_str!("chinese/cantonese-b.tsv") },
    Set { name: "cantonese-c", text: include_str!("chinese/cantonese-c.tsv") },
    Set { name: "cantonese-d", text: include_str!("chinese/cantonese-d.tsv") },
];

impl Set {
    fn lines(&self) -> impl Iterator<Item = (&'static str, &'static str)> {
        self.text.lines().filter_map(|l| l.split_once('\t'))
    }

    /// How many lines come out wrong; each is printed.
    fn wrong(&self, verb: &str, mut check: impl FnMut(&str, &str) -> Option<String>) -> usize {
        let (mut wrong, mut all) = (0, 0);
        for (from, answer) in self.lines() {
            all += 1;
            if let Some(got) = check(from, answer) {
                wrong += 1;
                println!("  {from}  ->  {got}  ({answer})");
            }
        }
        println!("{} {verb}: {wrong} of {all} wrong", self.name);
        wrong
    }
}

fn in_hong_kong(answer: &str) -> String {
    typed_in_hong_kong(&answer.replace('裡', "裏").replace('著', "着").replace("顯着", "顯著"))
}

#[test]
fn lyric_lines_for_taiwan() {
    let wrong = TAIWAN.map(|set| set.wrong("in Taiwan's form", |from, answer| {
        let got = convert(from, Form::Taiwan);
        (!right(&got, answer)).then_some(got)
    }));
    assert!(wrong.iter().all(|n| *n <= 1), "{wrong:?}");
}

#[test]
fn everyday_phrases() {
    let phrases = Set { name: "phrases", text: include_str!("chinese/phrases.tsv") };
    let wrong = phrases.wrong("in Taiwan's form", |from, answer| {
        let got = convert(from, Form::Taiwan);
        (!right(&got, answer)).then_some(got)
    });
    assert_eq!(wrong, 0);
}

#[test]
fn lyric_lines_for_hong_kong() {
    let wrong = TAIWAN.map(|set| set.wrong("in Hong Kong's form", |from, answer| {
        let got = convert(from, Form::HongKong);
        (!right(&typed_in_hong_kong(&got), &in_hong_kong(answer))).then_some(got)
    }));
    assert!(wrong[0] <= 1 && wrong[1] <= 2 && wrong[2] <= 1 && wrong[3] == 0, "{wrong:?}");
}

#[test]
fn cantonese_lines_for_hong_kong() {
    let wrong = CANTONESE.map(|set| set.wrong("in Hong Kong's form", |from, answer| {
        let got = convert(from, Form::HongKong);
        (!right(&typed_in_hong_kong(&got), &typed_in_hong_kong(answer))).then_some(got)
    }));
    assert!(wrong[..3] == [0, 0, 0] && wrong[3] <= 2, "{wrong:?}");
}

/// As the app has them: all lines of a song at once, which tells the ones
/// that do not look Cantonese by themselves.
#[test]
fn cantonese_songs_for_hong_kong() {
    let wrong = CANTONESE.map(|set| {
        let song: String = set.lines().map(|(from, _)| format!("{from}\n")).collect();
        let song = convert(&song, Form::HongKong);
        let mut lines = song.lines();
        set.wrong("in Hong Kong's form, as one song", |_, answer| {
            let got = lines.next().unwrap_or_default().to_string();
            (!right(&typed_in_hong_kong(&got), &typed_in_hong_kong(answer))).then_some(got)
        })
    });
    assert!(wrong == [0, 0, 0, 0], "{wrong:?}");
}

/// What already is right stays as it is, line by line.
#[test]
fn right_lines_are_not_touched() {
    let mut wrong = Vec::new();
    for set in &TAIWAN {
        wrong.push(set.wrong("already right, Taiwan", |_, answer| {
            let line = first(answer);
            let got = convert(&line, Form::Taiwan);
            (got != line).then_some(got)
        }));
    }
    for set in &CANTONESE {
        for form in [Form::HongKong, Form::Taiwan] {
            wrong.push(set.wrong("already right, Hong Kong", |_, answer| {
                let line = first(answer);
                let got = convert(&line, form);
                // Taiwan writes 裡 and 著; the words stay the same.
                (typed_in_hong_kong(&got).replace('裡', "裏").replace('著', "着") != typed_in_hong_kong(&line)).then_some(got)
            }));
        }
    }
    assert!(wrong.iter().all(|n| *n == 0), "{wrong:?}");
}

#[test]
fn and_back_to_simplified() {
    let mut wrong = Vec::new();
    for set in TAIWAN.iter().chain(&CANTONESE) {
        wrong.push(set.wrong("back in Simplified", |from, answer| {
            let got = simplified(&first(answer));
            (got != from).then_some(got)
        }));
    }
    assert!(wrong.iter().all(|n| *n == 0), "{wrong:?}");
}
