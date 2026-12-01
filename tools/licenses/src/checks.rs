//! cargo-about の結果の検査。どれも見つけた問題をすべて返す (1 つ目で止めない)。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::Deserialize;

use crate::about::{Fallback, Metadata};
use crate::allowlist::{self, Allowlist};
use crate::{alternatives, render};

/// crates.io のクレートの `source`。
pub const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// cargo-about の JSON (ひな形に渡すデータ) のうち、検査に使うところ。
#[derive(Deserialize)]
pub struct Report {
    /// 本文ごとの項。同じライセンスでも本文 (著作権表示など) が違えば別の項になる。
    pub licenses: Vec<LicenseText>,
    /// 一覧に載せるクレート (自分のクレートは除く)。
    pub crates: Vec<CrateLicense>,
}

#[derive(Deserialize)]
pub struct LicenseText {
    /// SPDX の識別子。
    pub id: String,
    pub text: String,
    pub used_by: Vec<UsedBy>,
}

#[derive(Deserialize)]
pub struct UsedBy {
    #[serde(rename = "crate")]
    pub krate: Package,
}

#[derive(Deserialize)]
pub struct CrateLicense {
    pub package: Package,
    /// 一覧に使った式 (about.toml の clarify の license か、Cargo.toml の license。決められなければ Unknown)。
    pub license: String,
}

/// cargo metadata のパッケージのうち、使うところ。
#[derive(Clone, Deserialize)]
pub struct Package {
    pub id: String,
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    /// Cargo.toml の license (cargo-about が `/` を ` OR ` に直したもの)。
    pub license: Option<String>,
    /// Cargo.toml の license-file。
    #[serde(default)]
    pub license_file: Option<PathBuf>,
    pub repository: Option<String>,
    pub manifest_path: PathBuf,
}

impl Package {
    fn label(&self) -> String {
        format!("{} {}", self.name, self.version)
    }
}

/// about.toml の clarify の files に書いた、1 つのクレートのパッケージの中のパス (区切りは `/`)。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Clarified {
    /// ファイル全体を載せるもの (start・end のない項がある)。中身が変わると cargo-about が SHA-256 の
    /// 食い違いで警告する。
    pub whole: BTreeSet<String>,
    /// 一部 (start・end の区間) だけを載せるもの。区間の外が変わっても cargo-about は気づかないので、残りを
    /// 載せない理由を allowlist.toml の unlisted-file に、中身の SHA-256 と一緒に書く。
    pub partial: BTreeSet<String>,
}

/// about.toml の clarify の files に書いた、クレートごとのパス。
pub fn clarified_files(about_toml: &str) -> Result<BTreeMap<String, Clarified>> {
    let table: toml::Table = about_toml
        .parse()
        .context("about.toml の書き方が正しくありません")?;
    let mut files = BTreeMap::new();
    for (name, value) in &table {
        let Some(list) = value
            .get("clarify")
            .and_then(|clarify| clarify.get("files"))
            .and_then(toml::Value::as_array)
        else {
            continue;
        };
        let mut clarified = Clarified::default();
        for file in list {
            let Some(path) = file.get("path").and_then(toml::Value::as_str) else {
                continue;
            };
            let path = path.replace('\\', "/");
            if file.get("start").is_none() && file.get("end").is_none() {
                clarified.whole.insert(path);
            } else {
                clarified.partial.insert(path);
            }
        }
        // 同じファイルを全体と区間の両方で載せるなら、全体が載る
        clarified.partial = &clarified.partial - &clarified.whole;
        files.insert(name.clone(), clarified);
    }
    Ok(files)
}

/// 標準の文面に置き換わったクレートが allowlist.toml の standard-text にあるか。使われていない項も問題にする。
pub fn standard_texts(fallbacks: &[Fallback], allowlist: &Allowlist) -> Vec<String> {
    let mut problems = Vec::new();
    for fallback in fallbacks {
        if !allowlist.allows_standard_text(&fallback.name, &fallback.license) {
            problems.push(format!(
                "{} {}: {} の本文が見つからず、SPDX の標準の文面に置き換わりました。about.toml の clarify で原文を\
                 指定するか、原文がないことを確かめて allowlist.toml の standard-text に足してください",
                fallback.name, fallback.version, fallback.license
            ));
        }
    }
    for entry in &allowlist.standard_text {
        for name in &entry.crates {
            let used = fallbacks
                .iter()
                .any(|f| &f.name == name && f.license == entry.license);
            if !used {
                problems.push(format!(
                    "allowlist.toml の standard-text の {name} ({}) は、もう標準の文面に置き換わっていません。消してください",
                    entry.license
                ));
            }
        }
    }
    problems
}

/// 一覧に載せるライセンスが、各クレートの Cargo.toml の式を満たすか。about.toml の clarify は元の式の代わりに
/// 使われるので、上流が式を変えたのに古い clarify で隠していないかをここで確かめる。
pub fn expressions(report: &Report) -> Vec<String> {
    let mut chosen: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for license in &report.licenses {
        for used in &license.used_by {
            chosen
                .entry(used.krate.id.as_str())
                .or_default()
                .insert(license.id.as_str());
        }
    }
    let mut problems = Vec::new();
    for krate in &report.crates {
        let package = &krate.package;
        let Some(ids) = chosen.get(package.id.as_str()) else {
            problems.push(format!(
                "{}: 一覧に本文が 1 つもありません",
                package.label()
            ));
            continue;
        };
        // license のないクレートは、cargo-about がファイルから式を作る (--fail なので、ファイルもなければ止まる)
        let Some(text) = &package.license else {
            continue;
        };
        match spdx::Expression::parse_mode(text, spdx::ParseMode::LAX) {
            Ok(expression) => {
                let satisfied = expression
                    .evaluate(|req| req.license.id().is_some_and(|id| ids.contains(id.name)));
                if !satisfied {
                    problems.push(format!(
                        "{}: 一覧に載せるライセンス ({}) が Cargo.toml の式 ({text}) を満たしません。\
                         about.toml の clarify が古くないか確かめてください",
                        package.label(),
                        ids.iter().copied().collect::<Vec<_>>().join(", ")
                    ));
                }
            }
            Err(error) => problems.push(format!(
                "{}: Cargo.toml のライセンスの式 ({text}) を読めません: {error}",
                package.label()
            )),
        }
    }
    problems
}

/// cargo-about は publish = false のクレートを一覧から外す (自分のクレートを外すため)。第三者のクレートが
/// 外れないよう、publish = false がワークスペースのクレートだけかを確かめる。
pub fn unpublished(metadata: &Metadata) -> Vec<String> {
    let members: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();
    metadata
        .packages
        .iter()
        .filter(|package| {
            package.publish.as_ref().is_some_and(Vec::is_empty)
                && !members.contains(package.id.as_str())
        })
        .map(|package| {
            format!(
                "{} {}: ワークスペースの外のクレートが publish = false で、一覧から外れてしまいます",
                package.name, package.version
            )
        })
        .collect()
}

/// クレートごとにソースの入手先 (crates.io のページか repository) を示せるか。
pub fn links(report: &Report) -> Vec<String> {
    report
        .crates
        .iter()
        .map(|krate| &krate.package)
        .filter(|package| {
            package.source.as_deref() != Some(CRATES_IO)
                && package.repository.as_deref().is_none_or(str::is_empty)
        })
        .map(|package| {
            format!(
                "{}: crates.io のクレートでなく repository もないので、ソースの入手先を示せません",
                package.label()
            )
        })
        .collect()
}

/// ひな形は本文を 4 つのバッククォートの囲みに入れるので、本文に 4 つ以上で始まる行があると囲みが壊れる。
pub fn fences(report: &Report) -> Vec<String> {
    report
        .licenses
        .iter()
        .filter(|license| license.text.lines().any(breaks_fence))
        .map(|license| {
            let crates: Vec<String> = license.used_by.iter().map(|u| u.krate.label()).collect();
            format!(
                "{} の本文 ({}) に ```` で始まる行があり、一覧の囲みが壊れます。about.hbs の囲みを長くしてください",
                license.id,
                crates.join(", ")
            )
        })
        .collect()
}

fn breaks_fence(line: &str) -> bool {
    let trimmed = line.trim_start_matches(' ');
    line.len() - trimmed.len() <= 3 && trimmed.starts_with("````")
}

/// クレートの中のライセンスのファイル (直下と下の階層) が、一覧に入ったか、入れない理由があるか。
///
/// cargo-about は直下のファイルしか見ず (about.toml の max-depth = 1)、直下でも、判別できないファイル
/// (内包したコードの表示をまとめた LICENSE-THIRD-PARTY など) や、選んだライセンスに合わないファイルは黙って
/// 落とす。そこで、ファイルごとに次のどれかに当たるかを確かめ、どれでもなければ問題にする。
///
/// 1. about.toml の clarify の files で、ファイル全体を載せている
/// 2. 本文が、そのクレートの項として一覧にある (cargo-about が拾った)
/// 3. クレートの直下にある、クレートの式にあるが選ばなかったライセンスの本文 (MIT を選んだときの
///    LICENSE-APACHE など) で、標準の文面に足した語句がどれもそのクレートの一覧の本文にある
///    ([`alternatives::matching`])
/// 4. allowlist.toml の unlisted-file にあり、中身が確かめたもの (checksums) か、配布物の写し (copy) と同じ
///
/// unlisted-file のうち、どの版のクレートでも 4 として使われなかったもの (ファイルがない・1〜3 で済む・
/// もうない中身の checksum) も問題にする。`root` はリポジトリ (copy の写しの場所の基準)。
pub fn unlisted_files(
    report: &Report,
    clarified: &BTreeMap<String, Clarified>,
    allowlist: &Allowlist,
    root: &Path,
) -> Result<Vec<String>> {
    // クレートごとの、一覧に載せた本文と、選んだライセンス
    let mut listed: HashMap<&str, BTreeSet<String>> = HashMap::new();
    let mut chosen: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for license in &report.licenses {
        let text = render::tidy_text(&license.text);
        for used in &license.used_by {
            let id = used.krate.id.as_str();
            listed.entry(id).or_default().insert(text.clone());
            chosen.entry(id).or_default().insert(license.id.as_str());
        }
    }
    let no_texts = BTreeSet::new();
    let no_ids = BTreeSet::new();
    let no_files = Clarified::default();

    let mut problems = Vec::new();
    // クレートの名前ごとの、どれかの版にあるライセンスのファイル
    let mut found: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    // allowlist.toml の unlisted-file で外した (クレート, パス) と、使った checksum (項の番号, checksum)
    let mut allowed: BTreeSet<(String, String)> = BTreeSet::new();
    let mut used_checksums: BTreeSet<(usize, String)> = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for krate in &report.crates {
        let package = &krate.package;
        if !seen.insert(&package.manifest_path) {
            continue;
        }
        let crate_root = package
            .manifest_path
            .parent()
            .with_context(|| format!("{} のフォルダが分かりません", package.label()))?;
        let files = license_files(crate_root, package.license_file.as_deref())?;
        let clarified = clarified.get(&package.name).unwrap_or(&no_files);
        let listed = listed.get(package.id.as_str()).unwrap_or(&no_texts);
        let listed_texts: Vec<&str> = listed.iter().map(String::as_str).collect();
        let mut alternatives = None;
        for path in &files {
            if clarified.whole.contains(path) {
                continue;
            }
            let file = crate_root.join(path);
            let bytes =
                fs::read(&file).with_context(|| format!("{} を読めません", file.display()))?;
            let text = String::from_utf8_lossy(&bytes);
            if listed.contains(&render::tidy_text(&text)) {
                continue;
            }
            if may_be_alternative(path) {
                let alternatives = alternatives.get_or_insert_with(|| {
                    let expressions = package.license.iter().map(String::as_str);
                    alternatives::alternatives(
                        expressions.chain([krate.license.as_str()]),
                        chosen.get(package.id.as_str()).unwrap_or(&no_ids),
                    )
                });
                if alternatives::matching(&text, alternatives, &listed_texts).is_some() {
                    continue;
                }
            }
            let label = package.label();
            let Some((index, entry)) = allowlist.unlisted(&package.name, path) else {
                let partial = if clarified.partial.contains(path) {
                    "about.toml の clarify では一部 (start・end の区間) だけを載せています。"
                } else {
                    ""
                };
                problems.push(format!(
                    "{label}: ライセンスのファイル {path} (SHA-256 {}) が一覧に入りません。{partial}\
                     実行ファイルに入るコードやデータの表示なら about.toml の clarify の files に足し、入らない・\
                     一覧のほかの本文で足りるなら、確かめた理由と SHA-256 を allowlist.toml の unlisted-file に\
                     書いてください",
                    allowlist::checksum(&text)
                ));
                continue;
            };
            allowed.insert((package.name.clone(), path.clone()));
            if let Some(copy) = &entry.copy {
                match fs::read(root.join(copy)) {
                    Ok(copied)
                        if render::normalize_newlines(&String::from_utf8_lossy(&copied))
                            == render::normalize_newlines(&text) => {}
                    Ok(_) => problems.push(format!(
                        "{label}: {path} が配布物の写し {copy} と違います。{path} を {copy} に写し直してください"
                    )),
                    Err(error) => problems.push(format!(
                        "{label}: {path} の配布物の写し {copy} を読めません ({error})"
                    )),
                }
                continue;
            }
            let checksum = allowlist::checksum(&text);
            if entry.checksums.contains(&checksum) {
                used_checksums.insert((index, checksum));
            } else {
                problems.push(format!(
                    "{label}: {path} の中身が、allowlist.toml の unlisted-file ({}) で確かめたものと違います \
                     (SHA-256 {checksum})。中身を確かめ、理由が合っていれば checksums を直し、合わなければ \
                     about.toml の clarify に足してください",
                    entry.label()
                ));
            }
        }
        found
            .entry(package.name.as_str())
            .or_default()
            .extend(files);
    }
    for (index, entry) in allowlist.unlisted_file.iter().enumerate() {
        for name in &entry.crates {
            for path in &entry.paths {
                if allowed.contains(&(name.clone(), path.clone())) {
                    continue;
                }
                let exists = found
                    .get(name.as_str())
                    .is_some_and(|paths| paths.contains(path));
                problems.push(if exists {
                    format!(
                        "allowlist.toml の unlisted-file の {name} の {path} は、一覧に入る (clarify にある・\
                         選ばなかったライセンスの本文) ので要りません。消してください"
                    )
                } else {
                    format!(
                        "allowlist.toml の unlisted-file の {name} の {path} は、もうありません。消してください"
                    )
                });
            }
        }
        for checksum in &entry.checksums {
            if !used_checksums.contains(&(index, checksum.clone())) {
                problems.push(format!(
                    "allowlist.toml の unlisted-file ({}) の checksums の {checksum} は、どのファイルの中身でも\
                     ありません (古い版のもの)。消してください",
                    entry.label()
                ));
            }
        }
    }
    Ok(problems)
}

/// 選ばなかったライセンスの本文として見分けてよいファイルか。クレートの直下の、ライセンスの本文の名前
/// (LICENSE・COPYING・UNLICENSE など) のものだけ。下の階層のもの (内包した別の部品のものかもしれない) と、
/// COPYRIGHT・NOTICE・THIRD-PARTY (本文でなく表示) は見分けない。
fn may_be_alternative(relative: &str) -> bool {
    if relative.contains('/') {
        return false;
    }
    let lower = relative.to_ascii_lowercase();
    !is_third_party(&lower)
        && ["license", "licence", "copying", "unlicense", "unlicence"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

/// クレートのフォルダの中の、ライセンスらしいファイル (区切りが `/` の相対パス) と、Cargo.toml の
/// license-file のファイル。統合テスト・ベンチマーク・例 (直下の tests・benches・examples) は依存先の
/// 実行ファイルに入らないので見ない。
fn license_files(root: &Path, license_file: Option<&Path>) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    if let Some(license_file) = license_file {
        let relative = license_file.strip_prefix(root).unwrap_or(license_file);
        if root.join(relative).is_file() {
            found.insert(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let entries =
            fs::read_dir(&dir).with_context(|| format!("{} を読めません", dir.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("{} を読めません", dir.display()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let file_type = entry.file_type()?;
            let relative = format!("{prefix}{name}");
            if file_type.is_dir() {
                let skip = matches!(name.as_str(), ".git" | "target")
                    || (prefix.is_empty()
                        && matches!(name.as_str(), "tests" | "benches" | "examples"));
                if !skip {
                    stack.push((entry.path(), format!("{relative}/")));
                }
            } else if file_type.is_file() && is_license_file(&relative) {
                found.insert(relative);
            }
        }
    }
    Ok(found)
}

/// ソースや画像は名前が似ていても除く (copying.rs など)。
const NOT_LICENSE_EXTENSIONS: &[&str] = &[
    ".rs", ".c", ".h", ".cc", ".cpp", ".hpp", ".s", ".asm", ".py", ".js", ".ts", ".go", ".java",
    ".svg", ".png", ".json", ".toml", ".html", ".css",
];

/// ライセンスや著作権の表示のファイルとみなす名前 (小文字) の語 (`.`・`-`・`_`・空白で区切ったもの) の始まり。
/// LICENSE-MIT・UNLICENSE・COPYRIGHT・MIT-LICENSE・builtin_exceptions.NOTICE など。
const LICENSE_WORDS: &[&str] = &["licen", "unlicen", "copying", "copyright", "notice"];

/// ライセンスや著作権の表示らしいファイルか (直下も下の階層も同じに見る)。名前の語が LICENSE・COPYING・
/// COPYRIGHT・NOTICE などで始まるもの、THIRD…PARTY を含むもの (LICENSE-THIRD-PARTY・THIRD_PARTY_LICENSES.md
/// など)、LICENSES などのフォルダの中のもの。
fn is_license_file(relative: &str) -> bool {
    let (dirs, name) = match relative.rsplit_once('/') {
        Some((dirs, name)) => (Some(dirs), name),
        None => (None, relative),
    };
    let lower = name.to_ascii_lowercase();
    if NOT_LICENSE_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return false;
    }
    // REUSE の LICENSES フォルダなど
    let in_license_dir = dirs.is_some_and(|dirs| {
        dirs.split('/').any(|dir| {
            matches!(
                dir.to_ascii_lowercase().as_str(),
                "license" | "licenses" | ".licenses" | "licence" | "licences"
            )
        })
    });
    in_license_dir
        || is_third_party(&lower)
        || lower
            .split(['.', '-', '_', ' '])
            .any(|word| LICENSE_WORDS.iter().any(|start| word.starts_with(start)))
}

/// 名前 (小文字) が THIRD…PARTY を含むか。
fn is_third_party(lower: &str) -> bool {
    lower
        .find("third")
        .is_some_and(|start| lower[start..].contains("party"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allowlist::StandardText;

    fn package(name: &str, license: Option<&str>) -> Package {
        Package {
            id: format!("{CRATES_IO}#{name}@1.0.0"),
            name: name.into(),
            version: "1.0.0".into(),
            source: Some(CRATES_IO.into()),
            license: license.map(str::to_owned),
            license_file: None,
            repository: None,
            manifest_path: PathBuf::from(format!("/registry/{name}-1.0.0/Cargo.toml")),
        }
    }

    /// その本文を使うクレート (名前と Cargo.toml の license)。
    type Users<'a> = &'a [(&'a str, Option<&'a str>)];

    fn report(entries: &[(&str, Users<'_>)]) -> Report {
        let mut crates = BTreeMap::new();
        let licenses = entries
            .iter()
            .map(|(id, users)| LicenseText {
                id: (*id).into(),
                text: format!("{id} text"),
                used_by: users
                    .iter()
                    .map(|(name, license)| {
                        crates.insert(*name, *license);
                        UsedBy {
                            krate: package(name, *license),
                        }
                    })
                    .collect(),
            })
            .collect();
        Report {
            licenses,
            crates: crates
                .into_iter()
                .map(|(name, license)| CrateLicense {
                    package: package(name, license),
                    license: license.unwrap_or("Unknown").into(),
                })
                .collect(),
        }
    }

    #[test]
    fn chosen_licenses_must_satisfy_the_manifest() {
        let ok = report(&[
            (
                "MIT",
                &[
                    ("a", Some("MIT OR Apache-2.0")),
                    ("b", Some("MIT/Apache-2.0")),
                ],
            ),
            ("BSD-3-Clause", &[("c", Some("BSD-3-Clause OR MIT"))]),
            (
                "Apache-2.0",
                &[("d", Some("Apache-2.0 WITH LLVM-exception"))],
            ),
        ]);
        assert!(expressions(&ok).is_empty(), "{:?}", expressions(&ok));

        // 上流が AND で GPL を足したのに、clarify が MIT だけにしている
        let masked = report(&[("MIT", &[("e", Some("MIT AND GPL-3.0-only"))])]);
        assert_eq!(expressions(&masked).len(), 1);
    }

    #[test]
    fn crates_without_texts_are_reported() {
        let mut report = report(&[("MIT", &[("a", Some("MIT"))])]);
        report.crates.push(CrateLicense {
            package: package("lonely", Some("MIT")),
            license: "MIT".into(),
        });
        let problems = expressions(&report);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("lonely 1.0.0:"));
    }

    #[test]
    fn standard_texts_need_an_entry_and_entries_must_be_used() {
        let allowlist = Allowlist {
            standard_text: vec![StandardText {
                crates: vec!["mac".into(), "gone".into()],
                license: "MIT".into(),
                reason: "原文がない".into(),
            }],
            unlisted_file: Vec::new(),
        };
        let fallbacks = vec![
            Fallback {
                name: "mac".into(),
                version: "0.1.1".into(),
                license: "MIT".into(),
            },
            Fallback {
                name: "new-crate".into(),
                version: "1.0.0".into(),
                license: "MIT".into(),
            },
        ];
        let problems = standard_texts(&fallbacks, &allowlist);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("new-crate 1.0.0:"));
        assert!(problems[1].contains("gone"));
    }

    #[test]
    fn links_need_crates_io_or_a_repository() {
        let mut report = report(&[("MIT", &[("a", Some("MIT"))])]);
        assert!(links(&report).is_empty());
        report.crates[0].package.source = Some("git+https://example.com/a?tag=v1#abc".into());
        assert_eq!(links(&report).len(), 1);
        report.crates[0].package.repository = Some("https://example.com/a".into());
        assert!(links(&report).is_empty());
    }

    #[test]
    fn long_backtick_runs_break_the_fence() {
        assert!(breaks_fence("````"));
        assert!(breaks_fence("   `````text"));
        assert!(!breaks_fence("    ````"));
        assert!(!breaks_fence("```"));
        assert!(!breaks_fence("~~~~"));
    }

    #[test]
    fn third_party_unpublished_crates_are_reported() {
        let metadata: Metadata = serde_json::from_value(serde_json::json!({
            "packages": [
                { "id": "path+file:///w/app#0.1.0", "name": "app", "version": "0.1.0", "publish": [] },
                { "id": "git+https://example.com/x#1.0.0", "name": "x", "version": "1.0.0", "publish": [] },
                { "id": "registry+r#y@1.0.0", "name": "y", "version": "1.0.0", "publish": null },
            ],
            "workspace_members": ["path+file:///w/app#0.1.0"],
        }))
        .unwrap();
        let problems = unpublished(&metadata);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].starts_with("x 1.0.0:"));
    }

    #[test]
    fn classifies_license_files() {
        // 直下も見る (cargo-about は判別できないものを黙って落とす)
        for name in [
            "NOTICE",
            "NOTICE.txt",
            "LICENSE",
            "LICENSE-MIT",
            "license-apache-2.0",
            "LICENSE.spdx",
            "MIT-LICENSE",
            "COPYING",
            "COPYRIGHT",
            "UNLICENSE",
            "LICENSE-THIRD-PARTY",
            "THIRD_PARTY",
            "THIRD_PARTY_LICENSES.md",
            "ThirdPartyNotices.txt",
            "src/spin/LICENSE",
            "src/unicode_tables/LICENSE-UNICODE",
            "src/sentence/builtin_exceptions.NOTICE",
            "third_party/COPYING",
            ".licenses/ChenYuheng-MIT",
            "LICENSES/MIT.txt",
        ] {
            assert!(is_license_file(name), "{name}");
        }
        for name in [
            "README.md",
            "AUTHORS",
            "Cargo.toml",
            "src/copying.rs",
            "src/third_party.rs",
            "assets/icons/copyright.svg",
            "src/lib.rs",
            "src/policy.txt",
            "third_party/zlib/inflate.c",
        ] {
            assert!(!is_license_file(name), "{name}");
        }
    }

    #[test]
    fn only_license_texts_at_the_root_may_be_alternatives() {
        for name in [
            "LICENSE-APACHE",
            "license-apache-2.0",
            "UNLICENSE",
            "COPYING",
        ] {
            assert!(may_be_alternative(name), "{name}");
        }
        for name in [
            "COPYRIGHT",
            "NOTICE",
            "LICENSE-THIRD-PARTY",
            "THIRD_PARTY",
            "vendor/foo/LICENSE-APACHE",
        ] {
            assert!(!may_be_alternative(name), "{name}");
        }
    }

    /// クレートのフォルダを作り、Report の 1 クレートにしたもの。
    struct FakeCrate {
        dir: tempfile::TempDir,
        report: Report,
    }

    /// `files` (パスと中身) を持つクレート `name` (Cargo.toml の式 `license`)。`listed` は一覧に入った本文
    /// (SPDX の識別子と本文)。
    fn fake_crate(
        name: &str,
        license: &str,
        files: &[(&str, &str)],
        listed: &[(&str, &str)],
    ) -> FakeCrate {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let mut package = package(name, Some(license));
        package.manifest_path = dir.path().join("Cargo.toml");
        let licenses = listed
            .iter()
            .map(|(id, text)| LicenseText {
                id: (*id).into(),
                text: (*text).into(),
                used_by: vec![UsedBy {
                    krate: package.clone(),
                }],
            })
            .collect();
        FakeCrate {
            dir,
            report: Report {
                licenses,
                crates: vec![CrateLicense {
                    package,
                    license: license.into(),
                }],
            },
        }
    }

    fn mit(holder: &str) -> String {
        spdx::license_id("MIT")
            .unwrap()
            .text()
            .replace("<year> <copyright holders>", holder)
    }

    fn apache() -> &'static str {
        spdx::license_id("Apache-2.0").unwrap().text()
    }

    const CHOICE: &str = "Licensed under MIT or Apache-2.0, at your option.\n";

    #[test]
    fn license_files_must_be_listed_clarified_or_allowed() {
        let mit_text = mit("2020 Example");
        // normpath 1.5.2 のように、内包したコードの表示をまとめたファイルを cargo-about が判別できずに落とした
        let third_party = format!("{}\n\n{}", mit("2014 Upstream"), apache());
        let krate = fake_crate(
            "dual",
            "MIT OR Apache-2.0",
            &[
                ("Cargo.toml", "[package]"),
                ("LICENSE-MIT", &mit_text),
                ("LICENSE-APACHE", apache()),
                ("LICENSE-THIRD-PARTY", &third_party),
                ("COPYRIGHT", CHOICE),
                ("tests/LICENSE", "テストのデータ"),
            ],
            &[("MIT", &format!("{mit_text}\r\n"))],
        );
        let root = krate.dir.path();
        let problems =
            unlisted_files(&krate.report, &BTreeMap::new(), &Allowlist::default(), root).unwrap();
        // LICENSE-MIT は一覧に入り (改行の違いは問わない)、LICENSE-APACHE は選ばなかったライセンスの本文
        assert_eq!(problems.len(), 2, "{problems:#?}");
        assert!(problems[0].contains("COPYRIGHT"), "{problems:#?}");
        assert!(
            problems[0].contains(&allowlist::checksum(CHOICE)),
            "{problems:#?}"
        );
        assert!(problems[1].contains("LICENSE-THIRD-PARTY"), "{problems:#?}");

        // clarify の files で全体を載せるか、allowlist.toml の unlisted-file に確かめた中身があれば問題にしない
        let clarified = BTreeMap::from([(
            "dual".to_string(),
            Clarified {
                whole: BTreeSet::from(["LICENSE-THIRD-PARTY".to_string()]),
                partial: BTreeSet::new(),
            },
        )]);
        let allowlist = Allowlist::parse(&format!(
            r#"
[[unlisted-file]]
crates = ["dual"]
paths = ["COPYRIGHT"]
checksums = ["{}"]
reason = "ライセンスの選び方を書いただけ"
"#,
            allowlist::checksum(CHOICE)
        ))
        .unwrap();
        let problems = unlisted_files(&krate.report, &clarified, &allowlist, root).unwrap();
        assert!(problems.is_empty(), "{problems:#?}");

        // 一部 (start・end の区間) だけを clarify で載せたファイルは、残りを載せない理由が要る
        let partial = BTreeMap::from([(
            "dual".to_string(),
            Clarified {
                whole: BTreeSet::new(),
                partial: BTreeSet::from(["LICENSE-THIRD-PARTY".to_string()]),
            },
        )]);
        let problems = unlisted_files(&krate.report, &partial, &allowlist, root).unwrap();
        assert_eq!(problems.len(), 1, "{problems:#?}");
        assert!(
            problems[0].contains("一部 (start・end の区間) だけ"),
            "{problems:#?}"
        );
    }

    #[test]
    fn unlisted_files_are_bound_to_the_checked_contents() {
        let krate = fake_crate(
            "dual",
            "MIT OR Apache-2.0",
            &[("COPYRIGHT", "Copyright 2026 New Holder\n")],
            &[],
        );
        let allowlist = Allowlist::parse(&format!(
            r#"
[[unlisted-file]]
crates = ["dual"]
paths = ["COPYRIGHT"]
checksums = ["{}"]
reason = "ライセンスの選び方を書いただけ"
"#,
            allowlist::checksum(CHOICE)
        ))
        .unwrap();
        let problems = unlisted_files(
            &krate.report,
            &BTreeMap::new(),
            &allowlist,
            krate.dir.path(),
        )
        .unwrap();
        // 中身が変わったら確かめ直す。確かめた中身はもうないので、その checksum も問題にする
        assert_eq!(problems.len(), 2, "{problems:#?}");
        assert!(
            problems[0].contains("確かめたものと違います"),
            "{problems:#?}"
        );
        assert!(
            problems[1].contains("どのファイルの中身でも"),
            "{problems:#?}"
        );
    }

    #[test]
    fn copies_must_match_the_file() {
        let notice = "# Third-Party Licenses\r\n\r\n辞書のライセンス\r\n";
        let krate = fake_crate("dict", "MIT", &[("THIRD_PARTY_LICENSES.md", notice)], &[]);
        // 写しはリポジトリの側に置く (クレートのフォルダに置くと、それもクレートのライセンスの
        // ファイルとして見つかる)。
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let allowlist = Allowlist::parse(
            r#"
[[unlisted-file]]
crates = ["dict"]
paths = ["THIRD_PARTY_LICENSES.md"]
copy = "assets/THIRD_PARTY_LICENSES-DICT.md"
reason = "配布物に写している"
"#,
        )
        .unwrap();
        let copy = root.join("assets").join("THIRD_PARTY_LICENSES-DICT.md");
        let problems = unlisted_files(&krate.report, &BTreeMap::new(), &allowlist, root).unwrap();
        assert_eq!(problems.len(), 1, "{problems:#?}");
        assert!(problems[0].contains("を読めません"), "{problems:#?}");

        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fs::write(&copy, "# Third-Party Licenses\n\n古い版\n").unwrap();
        let problems = unlisted_files(&krate.report, &BTreeMap::new(), &allowlist, root).unwrap();
        assert_eq!(problems.len(), 1, "{problems:#?}");
        assert!(problems[0].contains("写し直してください"), "{problems:#?}");

        // 改行の違いは問わない
        fs::write(&copy, notice.replace("\r\n", "\n")).unwrap();
        let problems = unlisted_files(&krate.report, &BTreeMap::new(), &allowlist, root).unwrap();
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn alternatives_must_not_add_notices_missing_from_the_list() {
        // unicode-script 0.5.9 のように、選ばなかったライセンスの付録の著作権者が一覧に載る本文にない
        let mit_text = mit("2019 First Author");
        let other_owner = apache().replace(
            "[yyyy] [name of copyright owner]",
            "2021 The Other Developers",
        );
        let same_owner = apache().replace("[yyyy] [name of copyright owner]", "2019 First Author");
        let other = fake_crate(
            "other",
            "MIT OR Apache-2.0",
            &[("LICENSE-MIT", &mit_text), ("LICENSE-APACHE", &other_owner)],
            &[("MIT", &mit_text)],
        );
        let problems = unlisted_files(
            &other.report,
            &BTreeMap::new(),
            &Allowlist::default(),
            other.dir.path(),
        )
        .unwrap();
        assert_eq!(problems.len(), 1, "{problems:#?}");
        assert!(problems[0].contains("LICENSE-APACHE"), "{problems:#?}");
        let same = fake_crate(
            "same",
            "MIT OR Apache-2.0",
            &[("LICENSE-MIT", &mit_text), ("LICENSE-APACHE", &same_owner)],
            &[("MIT", &mit_text)],
        );
        let problems = unlisted_files(
            &same.report,
            &BTreeMap::new(),
            &Allowlist::default(),
            same.dir.path(),
        )
        .unwrap();
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn unused_unlisted_entries_are_reported() {
        let mit_text = mit("2020 Example");
        let krate = fake_crate(
            "single",
            "MIT OR Apache-2.0",
            &[("LICENSE-MIT", &mit_text), ("LICENSE-APACHE", apache())],
            &[("MIT", &mit_text)],
        );
        let allowlist = Allowlist::parse(&format!(
            r#"
[[unlisted-file]]
crates = ["single", "gone"]
paths = ["LICENSE-MIT", "LICENSE-APACHE"]
checksums = ["{}"]
reason = "試し"
"#,
            allowlist::checksum(&mit_text)
        ))
        .unwrap();
        let problems = unlisted_files(
            &krate.report,
            &BTreeMap::new(),
            &allowlist,
            krate.dir.path(),
        )
        .unwrap();
        assert_eq!(problems.len(), 5, "{problems:#?}");
        assert!(problems[0].contains("single の LICENSE-MIT は、一覧に入る"));
        assert!(problems[1].contains("single の LICENSE-APACHE は、一覧に入る"));
        assert!(problems[2].contains("gone の LICENSE-MIT は、もうありません"));
        assert!(problems[3].contains("gone の LICENSE-APACHE は、もうありません"));
        assert!(problems[4].contains("どのファイルの中身でも"));
    }

    #[test]
    fn reads_clarified_files() {
        let files = clarified_files(
            r#"
accepted = ["MIT"]

[tracing-core.clarify]
license = "MIT"
files = [
    { path = "LICENSE", license = "MIT", checksum = "0" },
    { path = "src/spin/LICENSE", license = "MIT", checksum = "1" },
]

[aws-lc-sys.clarify]
license = "ISC AND MIT"
files = [
    { path = "LICENSE", license = "ISC", start = "AWS", end = "files.", checksum = "2" },
    { path = "LICENSE", license = "MIT", start = "MIT", end = "SOFTWARE.", checksum = "3" },
]

[hasami.clarify]
license = "NAIST-2003 AND BSD-3-Clause"
files = [
    { path = "src/NOTICE", license = "NAIST-2003", checksum = "4" },
    { path = "src/NOTICE", license = "BSD-3-Clause", start = "Copyright", checksum = "5" },
]

[lyon.clarify]
license = "MIT"
git = [{ path = "LICENSE-MIT", license = "MIT", checksum = "6" }]

[regex]
accepted = ["Unicode-DFS-2016"]
"#,
        )
        .unwrap();
        let paths = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>();
        let tracing = &files["tracing-core"];
        assert_eq!(paths(&tracing.whole), ["LICENSE", "src/spin/LICENSE"]);
        assert!(tracing.partial.is_empty());
        let aws = &files["aws-lc-sys"];
        assert!(aws.whole.is_empty());
        assert_eq!(paths(&aws.partial), ["LICENSE"]);
        // 全体と区間の両方で載せるなら、全体が載る
        let hasami = &files["hasami"];
        assert_eq!(paths(&hasami.whole), ["src/NOTICE"]);
        assert!(hasami.partial.is_empty());
        assert!(
            !files.contains_key("lyon"),
            "git のパスはパッケージの中ではない"
        );
        assert!(!files.contains_key("regex"));
    }
}
