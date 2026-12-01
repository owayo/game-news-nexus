//! クレートの式にあるが一覧に選ばなかったライセンス (MIT を選んだときの Apache-2.0 など) の本文を見分ける。
//!
//! cargo-about は、選んだライセンスと判別できたファイルだけを一覧に入れ、ほかは黙って落とす。落としたものには、
//! 選ばなかったライセンスの本文 (載せなくてよい) と、判別できなかった表示 (内包したコードの著作権表示をまとめた
//! LICENSE-THIRD-PARTY など。載せないといけないことがある) が混ざるので、前者だけをここで見分ける。
//!
//! 似ているだけでは見分けない (Apache-2.0 の本文の後ろに「Portions Copyright …」を足しても、語の 2-gram の
//! Dice 係数は 0.99 を超える)。SPDX の標準の文面と語の並びで比べ、標準の文面に足された語句 (付録の著作権表示
//! など) が、どれも「そのクレートの一覧に載る本文」か「その標準の文面そのもの」にあるものだけを、選ばなかった
//! ライセンスの本文とみなす。標準の文面から消した部分 (付録がないなど) は問わない。
//!
//! 足された語句の行き先に標準の文面そのものを認めるのは、ライセンス自身の言い回しの繰り返しが表示を増やさない
//! ため (題名に添えた SPDX の識別子の `ISC License (ISC)`、標準の文面では `http://www.apache.org/licenses/` と
//! 書くところに `https://www.apache.org/licenses/LICENSE-2.0` と書いたもの。どちらも標準の文面の中に同じ語の
//! 並びがある)。著作権表示は名前と年を伴い、標準の文面に続きの語として出てこないので、これでは通らない。

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

/// 標準の文面との語の 2-gram の Dice 係数の下限 (そのライセンスの本文か)。cargo-about がファイルを
/// ライセンスの本文とみなす既定のしきい値と同じ。
const MIN_DICE: f64 = 0.8;

/// 語の並びを比べるときの、編集 (足した語と消した語) の数の上限。これより違えば本文とみなさない
/// (付録のない Apache-2.0 の本文で 180 ほど)。
const MAX_EDITS: usize = 600;

/// 選ばなかったライセンス 1 つ。
pub struct Alternative {
    /// 表示用の名前 (`Apache-2.0`・`Apache-2.0 WITH LLVM-exception` など)。
    pub name: String,
    words: Vec<String>,
    bigrams: Bigrams,
}

/// クレートの式 (`expressions`。Cargo.toml の license と、一覧に使った式) のライセンスのうち、一覧に選ばなかった
/// (`chosen` にない) もの。SPDX の標準の文面がないもの (LicenseRef-*) と、読めない式は除く。
pub fn alternatives<'a>(
    expressions: impl IntoIterator<Item = &'a str>,
    chosen: &BTreeSet<&str>,
) -> Vec<Alternative> {
    let mut seen = BTreeSet::new();
    let mut alternatives = Vec::new();
    for text in expressions {
        let Ok(expression) = spdx::Expression::parse_mode(text, spdx::ParseMode::LAX) else {
            continue;
        };
        for requirement in expression.requirements() {
            let Some(id) = requirement.req.license.id() else {
                continue;
            };
            if chosen.contains(id.name) {
                continue;
            }
            let mut name = id.name.to_owned();
            let mut canonical = id.text().to_owned();
            if let Some(exception) = requirement.req.addition.as_ref().and_then(|a| a.id()) {
                name = format!("{name} WITH {}", exception.name);
                canonical.push_str("\n\n");
                canonical.push_str(exception.text());
            }
            if seen.insert(name.clone()) {
                let words = words(&canonical);
                alternatives.push(Alternative {
                    name,
                    bigrams: Bigrams::new(&words),
                    words,
                });
            }
        }
    }
    alternatives
}

/// 本文 (`text`) が、選ばなかったライセンスのどれかの本文で、標準の文面に足した語句がどれも `listed`
/// (そのクレートの一覧に載る本文) にあるなら、そのライセンスの名前。
pub fn matching<'a>(
    text: &str,
    alternatives: &'a [Alternative],
    listed: &[&str],
) -> Option<&'a str> {
    let file = words(text);
    let bigrams = Bigrams::new(&file);
    let listed: Vec<Vec<String>> = listed.iter().map(|text| words(text)).collect();
    alternatives
        .iter()
        .find(|alternative| {
            if bigrams.dice(&alternative.bigrams) < MIN_DICE {
                return false;
            }
            let Some(added) = insertions(&alternative.words, &file, MAX_EDITS) else {
                return false;
            };
            added.into_iter().all(|range| {
                let run = &file[range];
                contains(&alternative.words, run) || listed.iter().any(|text| contains(text, run))
            })
        })
        .map(|alternative| alternative.name.as_str())
}

/// 語に分ける。小文字にして英数字以外で区切り、URL の https は http とみなす (標準の文面は http)。
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| if word == "https" { "http" } else { word }.to_owned())
        .collect()
}

/// `haystack` が `needle` (空でない) を連続した語の並びとして含むか。
fn contains(haystack: &[String], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// 語の 2-gram の多重集合。
struct Bigrams {
    counts: HashMap<(String, String), usize>,
    total: usize,
}

impl Bigrams {
    fn new(words: &[String]) -> Self {
        let mut counts = HashMap::new();
        for pair in words.windows(2) {
            *counts
                .entry((pair[0].clone(), pair[1].clone()))
                .or_default() += 1;
        }
        Self {
            counts,
            total: words.len().saturating_sub(1),
        }
    }

    /// Dice 係数 (0.0〜1.0)。
    fn dice(&self, other: &Self) -> f64 {
        let size = self.total + other.total;
        if size == 0 {
            return 0.0;
        }
        let common: usize = self
            .counts
            .iter()
            .map(|(gram, &count)| count.min(other.counts.get(gram).copied().unwrap_or(0)))
            .sum();
        2.0 * common as f64 / size as f64
    }
}

/// `from` を `to` にする最短の編集 (Myers の差分) で、`to` に足された語の範囲 (`to` の添字。続いたものは
/// まとめる)。編集の数が `max_edits` を超えるなら None。
fn insertions(from: &[String], to: &[String], max_edits: usize) -> Option<Vec<Range<usize>>> {
    let n = from.len() as isize;
    let m = to.len() as isize;
    let limit = max_edits.min(from.len() + to.len()) as isize;
    // trace[d] は d 回の編集で届いた先 (斜め k = x - y ごとの最も進んだ x。k は -d..=d)
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut previous: Vec<isize> = vec![0];
    let mut found = None;
    for d in 0..=limit {
        let mut current = vec![0isize; (2 * d + 1) as usize];
        let at = |v: &Vec<isize>, k: isize, d: isize| v[(k + d) as usize];
        for k in (-d..=d).step_by(2) {
            let mut x = if d == 0 {
                0
            } else if k == -d
                || (k != d && at(&previous, k - 1, d - 1) < at(&previous, k + 1, d - 1))
            {
                at(&previous, k + 1, d - 1)
            } else {
                at(&previous, k - 1, d - 1) + 1
            };
            let mut y = x - k;
            while x < n && y < m && from[x as usize] == to[y as usize] {
                x += 1;
                y += 1;
            }
            current[(k + d) as usize] = x;
            if x >= n && y >= m {
                found = Some(d);
                break;
            }
        }
        trace.push(current.clone());
        if found.is_some() {
            break;
        }
        previous = current;
    }
    let edits = found?;

    // 終わりから戻り、足した語 (下へ動いた手) を集める
    let mut added = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..=edits).rev() {
        let v = &trace[(d - 1) as usize];
        let at = |k: isize| v[(k + d - 1) as usize];
        let k = x - y;
        let down = k == -d || (k != d && at(k - 1) < at(k + 1));
        let previous_k = if down { k + 1 } else { k - 1 };
        let previous_x = at(previous_k);
        let previous_y = previous_x - previous_k;
        if down {
            added.push(previous_y as usize);
        }
        x = previous_x;
        y = previous_y;
    }
    added.sort_unstable();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for index in added {
        match ranges.last_mut() {
            Some(range) if range.end == index => range.end += 1,
            _ => ranges.push(index..index + 1),
        }
    }
    Some(ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: &str) -> &'static str {
        spdx::license_id(id).unwrap().text()
    }

    fn chosen(ids: &[&'static str]) -> BTreeSet<&'static str> {
        ids.iter().copied().collect()
    }

    fn mit(holder: &str) -> String {
        text("MIT").replace("<year> <copyright holders>", holder)
    }

    fn apache_with_owner(owner: &str) -> String {
        text("Apache-2.0").replace("[yyyy] [name of copyright owner]", owner)
    }

    #[test]
    fn lists_the_licenses_that_were_not_chosen() {
        let names = |alternatives: Vec<Alternative>| -> Vec<String> {
            alternatives.into_iter().map(|a| a.name).collect()
        };
        assert_eq!(
            names(alternatives(["MIT OR Apache-2.0"], &chosen(&["MIT"]))),
            ["Apache-2.0"]
        );
        // Cargo.toml の式と一覧に使った式の両方から、重ねずに集める
        assert_eq!(
            names(alternatives(
                [
                    "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
                    "MIT/Apache-2.0"
                ],
                &chosen(&["MIT"])
            )),
            ["Apache-2.0 WITH LLVM-exception", "Apache-2.0"]
        );
        assert!(alternatives(["MIT"], &chosen(&["MIT"])).is_empty());
        // AND で選んだライセンスは選ばなかったものに入らない
        assert_eq!(
            names(alternatives(
                ["(MIT OR Apache-2.0) AND BSD-3-Clause"],
                &chosen(&["MIT", "BSD-3-Clause"])
            )),
            ["Apache-2.0"]
        );
        assert!(alternatives(["Unknown", "Ignore"], &chosen(&[])).is_empty());
        assert!(alternatives(["LicenseRef-Proprietary"], &chosen(&[])).is_empty());
    }

    #[test]
    fn recognizes_the_text_of_a_license_that_was_not_chosen() {
        let apache = alternatives(["MIT OR Apache-2.0"], &chosen(&["MIT"]));
        let listed = mit("2016 Example Authors");
        let listed = [listed.as_str()];
        assert_eq!(
            matching(text("Apache-2.0"), &apache, &listed),
            Some("Apache-2.0")
        );
        // 字下げ・改行・URL の https は問わない
        let reformatted = text("Apache-2.0")
            .replace(
                "Apache License\n",
                "                              Apache License\n",
            )
            .replace(
                "http://www.apache.org/licenses/",
                "https://www.apache.org/licenses/",
            )
            .replace(". ", ".\n   ");
        assert_eq!(matching(&reformatted, &apache, &listed), Some("Apache-2.0"));
        // 付録がない (標準の文面から消しただけ)
        let short = text("Apache-2.0").split("APPENDIX").next().unwrap();
        assert_eq!(matching(short, &apache, &listed), Some("Apache-2.0"));
        // 付録の著作権表示が、一覧に載る MIT の本文と同じ
        assert_eq!(
            matching(
                &apache_with_owner("Copyright 2016 Example Authors"),
                &apache,
                &listed
            ),
            Some("Apache-2.0")
        );
        // ライセンス自身の URL の書き方が違う (adler2 2.0.1・proc-macro-crate 3.5.0 の LICENSE-APACHE。
        // 標準の文面の表紙は http://www.apache.org/licenses/ で、付録には LICENSE-2.0 まで書いてある)
        let with_url = text("Apache-2.0").replace(
            "http://www.apache.org/licenses/\n",
            "https://www.apache.org/licenses/LICENSE-2.0\n",
        );
        assert_ne!(with_url, text("Apache-2.0"), "表紙の URL を書き換えた");
        assert_eq!(matching(&with_url, &apache, &listed), Some("Apache-2.0"));
        // 題名に SPDX の識別子を添えている (rustls 0.23.46・hyper-rustls 0.27.10 の LICENSE-ISC)
        let isc = alternatives(["Apache-2.0 OR ISC OR MIT"], &chosen(&["MIT"]));
        let titled = text("ISC").replace("ISC License", "ISC License (ISC)");
        assert_ne!(titled, text("ISC"), "題名を書き換えた");
        assert_eq!(matching(&titled, &isc, &listed), Some("ISC"));
        let llvm = alternatives(
            ["Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT"],
            &chosen(&["MIT"]),
        );
        let with_exception = format!(
            "{}\n\n{}",
            text("Apache-2.0"),
            spdx::exception_id("LLVM-exception").unwrap().text()
        );
        assert_eq!(
            matching(&with_exception, &llvm, &listed),
            Some("Apache-2.0 WITH LLVM-exception")
        );
    }

    #[test]
    fn does_not_drop_notices_missing_from_the_list() {
        let apache = alternatives(["MIT OR Apache-2.0"], &chosen(&["MIT"]));
        let listed = mit("2016 Example Authors");
        let listed = [listed.as_str()];
        // 付録の著作権表示が、一覧に載る本文にない (unicode-script 0.5.9 の LICENSE-APACHE のように)
        assert_eq!(
            matching(
                &apache_with_owner("Copyright 2021 Other Developers"),
                &apache,
                &listed
            ),
            None
        );
        // 短い著作権表示を足しただけでも、一覧にないものは見逃さない
        let portions = format!(
            "{}\nPortions Copyright 2024 Other Authors.\n",
            text("Apache-2.0")
        );
        assert_eq!(matching(&portions, &apache, &listed), None);
        // 内包したコードの MIT の表示を足したもの
        let appended = format!("{}\n\n{}", text("Apache-2.0"), mit("2014 Upstream"));
        assert_eq!(matching(&appended, &apache, &listed), None);
        // 標準の文面にある語だけで書いた著作権表示も、続きの語の並びが標準の文面にないので見逃さない
        let same_words = format!("{}\nCopyright 2004 Apache License\n", text("Apache-2.0"));
        assert_eq!(matching(&same_words, &apache, &listed), None);
        // 選んだライセンスの本文や、選び方だけを書いたファイルは、選ばなかったライセンスの本文ではない
        assert_eq!(matching(&mit("2014 Upstream"), &apache, &listed), None);
        assert_eq!(matching("MIT OR Apache-2.0\n", &apache, &listed), None);
        assert_eq!(matching("", &apache, &listed), None);
        // 選ばなかったライセンスがなければ見分けない
        assert_eq!(matching(text("Apache-2.0"), &[], &listed), None);
    }

    fn word_list(text: &str) -> Vec<String> {
        words(text)
    }

    /// 足した語の範囲 (始まりと終わりの組から作る。`vec![0..2]` は clippy の
    /// single_range_in_vec_init に当たるため)。
    fn ranges(pairs: &[(usize, usize)]) -> Vec<Range<usize>> {
        pairs.iter().map(|&(start, end)| start..end).collect()
    }

    #[test]
    fn finds_the_added_words() {
        let from = word_list("a b c d e");
        assert_eq!(insertions(&from, &from, 10), Some(ranges(&[])));
        assert_eq!(
            insertions(&from, &word_list("x a b y z c e w"), 10),
            Some(ranges(&[(0, 1), (3, 5), (7, 8)]))
        );
        assert_eq!(insertions(&from, &word_list("b d"), 10), Some(ranges(&[])));
        assert_eq!(insertions(&from, &word_list(""), 10), Some(ranges(&[])));
        assert_eq!(
            insertions(&[], &word_list("p q"), 10),
            Some(ranges(&[(0, 2)]))
        );
        assert_eq!(insertions(&from, &word_list("p q r s t"), 3), None);
    }

    #[test]
    fn splits_words_and_compares_bigrams() {
        assert_eq!(
            words("Copyright (c) 2016, https://example.com/A-B"),
            ["copyright", "c", "2016", "http", "example", "com", "a", "b"]
        );
        let a = Bigrams::new(&words("one two three four"));
        assert_eq!(a.total, 3);
        assert_eq!(a.dice(&Bigrams::new(&words("One, two THREE four"))), 1.0);
        assert_eq!(Bigrams::new(&[]).dice(&a), 0.0);
        assert!(contains(&words("a b c d"), &words("b c")));
        assert!(!contains(&words("a b c d"), &words("b d")));
        assert!(!contains(&words("a b"), &[]));
    }
}
