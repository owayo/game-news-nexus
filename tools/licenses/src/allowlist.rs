//! packaging/licenses/allowlist.toml: cargo-about の設定 (about.toml) では原文を指定できないものの扱い。

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::render;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allowlist {
    /// 原文を取得できないので、SPDX の標準の文面を載せるクレート。
    #[serde(default, rename = "standard-text")]
    pub standard_text: Vec<StandardText>,
    /// 一覧に入れない、クレートの中のライセンスのファイル。
    #[serde(default, rename = "unlisted-file")]
    pub unlisted_file: Vec<UnlistedFile>,
}

/// ひな形にもそのまま渡す (標準の文面を載せたクレートの節)。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StandardText {
    pub crates: Vec<String>,
    /// SPDX の識別子。
    pub license: String,
    pub reason: String,
}

/// 一覧に入れないファイル。`crates` のそれぞれの (どれかの版の) `paths` のそれぞれに当てはめる。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlistedFile {
    pub crates: Vec<String>,
    /// クレートのフォルダからの相対パス (区切りは `/`)。
    pub paths: Vec<String>,
    /// 理由を確かめたときの中身の SHA-256 ([`checksum`]。改行を LF にそろえた本文)。中身が変わったら
    /// 確かめ直す (理由が合わなくなっていることがある)。`copy` と一緒には書かない。
    #[serde(default)]
    pub checksums: Vec<String>,
    /// 同じ中身を配布物に入れている写し (リポジトリからの相対パス)。写しと同じ (改行の違いは問わない) なら
    /// 一覧に入れなくてよい。`checksums` と一緒には書かない。
    #[serde(default)]
    pub copy: Option<String>,
    pub reason: String,
}

impl Allowlist {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("{} を読めません", path.display()))?;
        Self::parse(&text).with_context(|| format!("{} の書き方が正しくありません", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }

    /// 書き方の誤り (理由がない・同じものが 2 回ある・checksums と copy の書き誤り) を返す。
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let mut standard = BTreeSet::new();
        for entry in &self.standard_text {
            if entry.reason.trim().is_empty() || entry.crates.is_empty() {
                problems.push(format!(
                    "allowlist.toml の standard-text ({}) にクレートか理由がありません",
                    entry.license
                ));
            }
            for name in &entry.crates {
                if !standard.insert((name.as_str(), entry.license.as_str())) {
                    problems.push(format!(
                        "allowlist.toml の standard-text に {name} ({}) が 2 回あります",
                        entry.license
                    ));
                }
            }
        }
        let mut unlisted = BTreeSet::new();
        for entry in &self.unlisted_file {
            let label = entry.label();
            if entry.reason.trim().is_empty() || entry.crates.is_empty() || entry.paths.is_empty() {
                problems.push(format!(
                    "allowlist.toml の unlisted-file ({label}) にクレートかパスか理由がありません"
                ));
            }
            match (entry.checksums.is_empty(), &entry.copy) {
                (true, None) | (false, Some(_)) => problems.push(format!(
                    "allowlist.toml の unlisted-file ({label}) には checksums か copy のどちらか 1 つを書いてください"
                )),
                _ => {}
            }
            let mut checksums = BTreeSet::new();
            for checksum in &entry.checksums {
                if !is_checksum(checksum) {
                    problems.push(format!(
                        "allowlist.toml の unlisted-file ({label}) の checksums の {checksum} は SHA-256 (小文字の 16 進 64 桁) ではありません"
                    ));
                }
                if !checksums.insert(checksum) {
                    problems.push(format!(
                        "allowlist.toml の unlisted-file ({label}) の checksums に {checksum} が 2 回あります"
                    ));
                }
            }
            for name in &entry.crates {
                for path in &entry.paths {
                    if !unlisted.insert((name.as_str(), path.as_str())) {
                        problems.push(format!(
                            "allowlist.toml の unlisted-file に {name} の {path} が 2 回あります"
                        ));
                    }
                }
            }
        }
        problems
    }

    /// 標準の文面を載せてよいか。
    pub fn allows_standard_text(&self, name: &str, license: &str) -> bool {
        self.standard_text
            .iter()
            .any(|entry| entry.license == license && entry.crates.iter().any(|c| c == name))
    }

    /// そのクレートのファイルに当てはまる unlisted-file の項 (番号と項)。
    pub fn unlisted(&self, name: &str, path: &str) -> Option<(usize, &UnlistedFile)> {
        self.unlisted_file.iter().enumerate().find(|(_, entry)| {
            entry.crates.iter().any(|c| c == name) && entry.paths.iter().any(|p| p == path)
        })
    }
}

impl UnlistedFile {
    /// 問題の文で項を指す名前 (クレートとパスの最初のもの)。
    pub fn label(&self) -> String {
        format!(
            "{} の {}",
            self.crates.first().map_or("?", String::as_str),
            self.paths.first().map_or("?", String::as_str)
        )
    }
}

/// allowlist.toml の checksums に書く SHA-256 (改行を LF にそろえた本文の、小文字の 16 進)。
pub fn checksum(text: &str) -> String {
    hex::encode(Sha256::digest(render::normalize_newlines(text).as_bytes()))
}

fn is_checksum(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_finds_entries() {
        let allowlist = Allowlist::parse(
            r#"
[[standard-text]]
crates = ["mac", "seahash"]
license = "MIT"
reason = "原文がない"

[[unlisted-file]]
crates = ["fontdb", "fontdb-extra"]
paths = ["tests/fonts/LICENSE.txt", "COPYING"]
checksums = ["e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"]
reason = "テストのデータ"

[[unlisted-file]]
crates = ["hasami"]
paths = ["THIRD_PARTY_LICENSES.md"]
copy = "crates/gnn-app/assets/licenses/THIRD_PARTY_LICENSES-HASAMI.md"
reason = "配布物に写している"
"#,
        )
        .unwrap();
        assert!(
            allowlist.problems().is_empty(),
            "{:?}",
            allowlist.problems()
        );
        assert!(allowlist.allows_standard_text("seahash", "MIT"));
        assert!(!allowlist.allows_standard_text("seahash", "Apache-2.0"));
        assert!(allowlist.unlisted("fontdb-extra", "COPYING").is_some());
        assert!(
            allowlist
                .unlisted("fontdb", "tests/fonts/LICENSE.txt")
                .is_some()
        );
        assert!(allowlist.unlisted("fontdb", "LICENSE").is_none());
        let (index, entry) = allowlist
            .unlisted("hasami", "THIRD_PARTY_LICENSES.md")
            .unwrap();
        assert_eq!(index, 1);
        assert_eq!(
            entry.copy.as_deref(),
            Some("crates/gnn-app/assets/licenses/THIRD_PARTY_LICENSES-HASAMI.md")
        );
    }

    #[test]
    fn reports_duplicates_and_missing_reasons() {
        let allowlist = Allowlist::parse(
            r#"
[[standard-text]]
crates = ["mac"]
license = "MIT"
reason = ""

[[standard-text]]
crates = ["mac"]
license = "MIT"
reason = "2 回目"
"#,
        )
        .unwrap();
        assert_eq!(allowlist.problems().len(), 2, "{:?}", allowlist.problems());
    }

    #[test]
    fn unlisted_files_need_either_checksums_or_a_copy() {
        let allowlist = Allowlist::parse(
            r#"
[[unlisted-file]]
crates = ["a"]
paths = ["COPYRIGHT"]
reason = "どちらもない"

[[unlisted-file]]
crates = ["b"]
paths = ["COPYRIGHT"]
checksums = ["e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"]
copy = "x"
reason = "両方ある"

[[unlisted-file]]
crates = ["c", "a"]
paths = ["COPYRIGHT"]
checksums = ["E3B0", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"]
reason = "書き誤り"
"#,
        )
        .unwrap();
        let problems = allowlist.problems();
        assert_eq!(problems.len(), 5, "{problems:#?}");
        assert!(problems[0].contains("(a の COPYRIGHT) には checksums か copy"));
        assert!(problems[1].contains("(b の COPYRIGHT) には checksums か copy"));
        assert!(problems[2].contains("E3B0 は SHA-256"));
        assert!(problems[3].contains("が 2 回あります"));
        assert!(problems[4].contains("a の COPYRIGHT が 2 回あります"));
    }

    #[test]
    fn checksums_ignore_line_endings() {
        assert_eq!(checksum("a\r\nb\n"), checksum("a\nb\n"));
        assert_ne!(checksum("a\nb\n"), checksum("a\nb"));
        assert_eq!(
            checksum(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(is_checksum(&checksum("x")));
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Allowlist::parse("[[standard-text]]\ncrates = []\nlicense = \"MIT\"\nreason = \"x\"\nversion = \"1\"\n").is_err());
        assert!(
            Allowlist::parse(
                "[[unlisted-file]]\ncrate = \"a\"\npaths = [\"x\"]\nchecksums = []\nreason = \"x\"\n"
            )
            .is_err(),
            "crate (1 つ) は crates に変えた"
        );
    }
}
