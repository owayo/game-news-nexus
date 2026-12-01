//! ひな形 (about.hbs) から一覧を書き出す。

use std::collections::BTreeSet;

use anyhow::{Context as _, Result};
use handlebars::Handlebars;
use serde_json::Value;

use crate::allowlist::StandardText;

/// cargo-about の JSON をひな形に当てはめる。cargo-about がひな形に渡すデータと同じものに、
/// 標準の文面を載せたクレート (`standard_texts`) を足して渡す。改行は LF にそろえる
/// (CRLF の本文のファイルを持つクレートがある)。
pub fn render(template: &str, mut data: Value, standard_texts: &[StandardText]) -> Result<String> {
    if let Some(licenses) = data.get_mut("licenses").and_then(Value::as_array_mut) {
        for license in licenses {
            if let Some(Value::String(text)) = license.get_mut("text") {
                *text = tidy_text(text);
            }
        }
    }
    recount_overview(&mut data);
    data["standard_texts"] = serde_json::to_value(standard_texts)?;
    let mut handlebars = Handlebars::new();
    // ひな形が持たない値を参照したら止める (書き誤りを見つける)
    handlebars.set_strict_mode(true);
    let rendered = handlebars
        .render_template(template, &data)
        .context("ひな形 (about.hbs) を当てはめられません")?;
    let mut out = normalize_newlines(&rendered).trim_end().to_owned();
    out.push('\n');
    Ok(out)
}

/// 「ライセンスごとのクレートの数」を、異なるクレートの数に数え直す。
///
/// cargo-about の `overview` の数は本文ごとの使用元の数なので、1 つのクレートが同じライセンスの本文を
/// 2 つ持つ (選ばなかったライセンスの本文を `clarify` で足したときなど) と 2 回数える。
fn recount_overview(data: &mut Value) {
    let per_license: Vec<BTreeSet<String>> = data
        .get("licenses")
        .and_then(Value::as_array)
        .map(|licenses| {
            licenses
                .iter()
                .map(|license| {
                    license
                        .get("used_by")
                        .and_then(Value::as_array)
                        .map(|used| {
                            used.iter()
                                .filter_map(|entry| {
                                    Some(entry.get("crate")?.get("id")?.as_str()?.to_owned())
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let Some(overview) = data.get_mut("overview").and_then(Value::as_array_mut) else {
        return;
    };
    for entry in overview {
        let indices: Vec<usize> = entry
            .get("indices")
            .and_then(Value::as_array)
            .map(|indices| {
                indices
                    .iter()
                    .filter_map(|index| usize::try_from(index.as_u64()?).ok())
                    .collect()
            })
            .unwrap_or_default();
        let crates: BTreeSet<&String> = indices
            .iter()
            .filter_map(|index| per_license.get(*index))
            .flatten()
            .collect();
        if !crates.is_empty() {
            entry["count"] = Value::from(crates.len());
        }
    }
}

/// 本文の改行を LF にし、先頭の空行と末尾の空白を除く (囲みのすぐ内側に空行を作らない)。中身は変えない。
pub fn tidy_text(text: &str) -> String {
    let text = normalize_newlines(text);
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if !line.trim().is_empty() {
            break;
        }
        start += line.len();
    }
    text[start..].trim_end().to_owned()
}

pub fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tidies_texts_without_changing_them() {
        assert_eq!(
            tidy_text("\r\n\r\n   Apache License\r\n  text  \r\n\r\n"),
            "   Apache License\n  text"
        );
        assert_eq!(tidy_text("MIT\n"), "MIT");
        assert_eq!(tidy_text(""), "");
    }

    /// 1 つのクレートが同じライセンスの本文を 2 つ持っても、表のクレートの数は 1 件で数える。
    #[test]
    fn the_overview_counts_crates_not_texts() {
        let package = |name: &str| {
            json!({
                "name": name, "version": "1.0.0",
                "id": format!("{}#{name}@1.0.0", crate::checks::CRATES_IO),
                "source": crate::checks::CRATES_IO, "repository": null, "license": "MIT",
            })
        };
        let text = |used: Vec<&str>| {
            json!({
                "name": "MIT License", "id": "MIT", "first_of_kind": true,
                "text": "MIT License\n", "source_path": null,
                "used_by": used.into_iter().map(|name| json!({ "crate": package(name), "path": null })).collect::<Vec<_>>(),
            })
        };
        let data = json!({
            // cargo-about の数は本文ごとの使用元の数 (a を 2 回数えている)
            "overview": [
                { "count": 3, "name": "MIT License", "id": "MIT", "indices": [0, 1], "text": "x" },
            ],
            "licenses": [text(vec!["a", "b"]), text(vec!["a"])],
            "crates": [],
        });
        let out = render(
            include_str!("../../../packaging/licenses/about.hbs"),
            data,
            &[],
        )
        .unwrap();
        assert!(out.contains("| MIT License | MIT | 2 |"), "{out}");
    }

    /// 実際のひな形が、cargo-about の JSON の形で当てはめられるか。
    #[test]
    fn renders_the_template() {
        let template = include_str!("../../../packaging/licenses/about.hbs");
        let package = |name: &str, source: &str, repository: Option<&str>| {
            json!({
                "name": name, "version": "1.0.0", "id": format!("{source}#{name}@1.0.0"),
                "source": source, "repository": repository, "license": "MIT",
            })
        };
        let data = json!({
            "overview": [
                { "count": 2, "name": "MIT License", "id": "MIT", "indices": [0], "text": "x" },
            ],
            "licenses": [
                {
                    "name": "MIT License", "id": "MIT", "first_of_kind": true,
                    "text": "\r\nMIT License\r\n\r\nCopyright (c) 2026 a\r\n", "source_path": null,
                    "used_by": [
                        { "crate": package("a", crate::checks::CRATES_IO, None), "path": null },
                        { "crate": package("g", "git+https://example.com/g?tag=v1#abc", Some("https://example.com/g")), "path": null },
                    ],
                },
            ],
            "crates": [],
        });
        let standard = vec![StandardText {
            crates: vec!["mac".into(), "seahash".into()],
            license: "MIT".into(),
            reason: "原文がない".into(),
        }];
        let out = render(template, data, &standard).unwrap();
        assert!(out.contains("| MIT License | MIT | 2 |"), "{out}");
        assert!(
            out.contains("[a 1.0.0](https://crates.io/crates/a/1.0.0)"),
            "{out}"
        );
        assert!(out.contains("[g 1.0.0](https://example.com/g)"), "{out}");
        assert!(
            out.contains("````text\nMIT License\n\nCopyright (c) 2026 a\n````\n"),
            "{out}"
        );
        assert!(out.contains("mac・seahash"), "{out}");
        assert!(!out.contains('\r'));
        assert!(out.ends_with("````\n"), "{out}");
    }
}
