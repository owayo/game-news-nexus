//! テンプレート (`{{...}}`) の展開。
//!
//! 書き方は `gnn_core::source::template_parts` が決める。ここでは値を差し込む。

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use gnn_core::Secrets;
use gnn_core::source::{ItemField, Placeholder, TemplatePart, template_parts};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use serde_json::Value;

use crate::json::{pointer, scalar_to_string};

/// URL の中に差し込む値で符号化する文字。`/` と `:` は残す (パスや時刻をそのまま渡すため)。
const URL_VALUE: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// 一覧で読んだ記事の値。詳細の URL に差し込む。
#[derive(Debug, Clone, Default)]
pub struct ItemValues {
    pub id: Option<String>,
    pub url: Option<String>,
    pub title: Option<String>,
}

/// 差し込める値。
#[derive(Default, Clone, Copy)]
pub struct Scope<'a> {
    pub vars: Option<&'a BTreeMap<String, String>>,
    pub item: Option<&'a ItemValues>,
    /// `{{/pointer}}` で読む JSON。
    pub json: Option<&'a Value>,
    pub page: Option<&'a str>,
    pub value: Option<&'a str>,
    /// `{{secret:名前}}` に入れる値。秘密の値を使ってよい取得のヘッダを展開するときだけ渡す。
    pub secrets: Option<&'a Secrets>,
}

/// 値の差し込み方。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Escape {
    /// そのまま入れる。
    None,
    /// URL の一部として符号化する。テンプレート全体が 1 つの差し込みなら (`{{item.url}}`)
    /// URL そのものなので符号化しない。
    Url,
}

/// テンプレートを展開する。値のない差し込みがあれば誤り。
///
/// `{{secret:名前}}` は `scope.secrets` の値に置き換え、渡されていなければ誤りにする。置き換えるのは
/// テンプレートに書いた部分だけで、差し込んだ値 (取得先の応答から読んだ変数や記事の URL など) の中の
/// `{{secret:` はそのまま残す (取得先が書いた参照で、利用者の秘密の値を送らないため)。
pub fn render(template: &str, scope: &Scope<'_>, escape: Escape) -> Result<String> {
    let parts = template_parts(template).map_err(|message| anyhow!(message))?;
    let whole = parts.len() == 1 && matches!(parts[0], TemplatePart::Placeholder(_));
    let mut out = String::with_capacity(template.len());
    for part in &parts {
        match part {
            TemplatePart::Text(text) => out.push_str(text),
            TemplatePart::Placeholder(Placeholder::Secret(name)) => {
                let secrets = scope.secrets.ok_or_else(|| {
                    anyhow!("この取得定義では秘密の値 (`{{{{secret:{name}}}}}`) を使えません")
                })?;
                out.push_str(secrets.get(name)?);
            }
            TemplatePart::Placeholder(placeholder) => {
                let value = lookup(placeholder, scope).ok_or_else(|| {
                    anyhow!("`{}` の値がありません ({template})", describe(placeholder))
                })?;
                if escape == Escape::Url && !whole {
                    out.extend(utf8_percent_encode(&value, URL_VALUE));
                } else {
                    out.push_str(&value);
                }
            }
        }
    }
    Ok(out)
}

/// 変数だけを先に差し込み、ほかの差し込みは `{{...}}` の形で残す。
pub fn bind_vars(template: &str, vars: &BTreeMap<String, String>) -> Result<String> {
    let parts = template_parts(template).map_err(|message| anyhow!(message))?;
    let mut out = String::with_capacity(template.len());
    for part in &parts {
        match part {
            TemplatePart::Text(text) => out.push_str(text),
            TemplatePart::Placeholder(Placeholder::Var(name)) => out.push_str(
                vars.get(name)
                    .ok_or_else(|| anyhow!("変数 `{name}` の値がありません"))?,
            ),
            TemplatePart::Placeholder(placeholder) => {
                out.push_str("{{");
                out.push_str(&describe(placeholder));
                out.push_str("}}");
            }
        }
    }
    Ok(out)
}

/// テンプレートに秘密の値の差し込み (`{{secret:名前}}`) があるか。
///
/// 展開し終えた値ではなく、定義に書いたテンプレートで見る (取得先の応答から差し込んだ値の中の参照は
/// 秘密の値にしない)。
pub fn has_secret(template: &str) -> bool {
    template_parts(template).is_ok_and(|parts| {
        parts
            .iter()
            .any(|part| matches!(part, TemplatePart::Placeholder(Placeholder::Secret(_))))
    })
}

/// テンプレートが一覧の JSON を参照しているか (`{{/pointer}}`)。
///
/// 一覧にない記事を保存済みの値から取り直すとき (`ListItem::from_known`) は一覧の JSON がないので、
/// この差し込みがあるリクエストは組み立てられない。
pub fn needs_json(template: &str) -> bool {
    template_parts(template).is_ok_and(|parts| {
        parts
            .iter()
            .any(|part| matches!(part, TemplatePart::Placeholder(Placeholder::Pointer(_))))
    })
}

fn lookup(placeholder: &Placeholder, scope: &Scope<'_>) -> Option<String> {
    match placeholder {
        Placeholder::Var(name) => scope.vars?.get(name).cloned(),
        Placeholder::Item(field) => {
            let item = scope.item?;
            match field {
                ItemField::Id => item.id.clone(),
                ItemField::Url => item.url.clone(),
                ItemField::Title => item.title.clone(),
            }
        }
        Placeholder::Pointer(path) => pointer(scope.json?, path).and_then(scalar_to_string),
        Placeholder::Page => scope.page.map(str::to_string),
        Placeholder::Value => scope.value.map(str::to_string),
        Placeholder::Secret(_) => None,
    }
}

fn describe(placeholder: &Placeholder) -> String {
    match placeholder {
        Placeholder::Var(name) => format!("vars.{name}"),
        Placeholder::Item(ItemField::Id) => "item.id".into(),
        Placeholder::Item(ItemField::Url) => "item.url".into(),
        Placeholder::Item(ItemField::Title) => "item.title".into(),
        Placeholder::Pointer(path) => path.clone(),
        Placeholder::Page => "page".into(),
        Placeholder::Value => "value".into(),
        Placeholder::Secret(name) => format!("secret:{name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn renders_values_with_url_escaping() {
        let vars = BTreeMap::from([("catalog".to_string(), "2026 11&x".to_string())]);
        let item = ItemValues {
            id: Some("a/b?c".into()),
            url: Some("https://example.com/n?id=1&x=2".into()),
            title: None,
        };
        let json = json!({"id": 42});
        let scope = Scope {
            vars: Some(&vars),
            item: Some(&item),
            json: Some(&json),
            page: Some("3"),
            value: None,
            secrets: None,
        };
        assert_eq!(
            render(
                "https://x/{{vars.catalog}}/?id={{item.id}}&p={{page}}&j={{/id}}",
                &scope,
                Escape::Url
            )
            .unwrap(),
            "https://x/2026%2011%26x/?id=a/b%3Fc&p=3&j=42"
        );
        // URL 全体の差し込みは符号化しない。
        assert_eq!(
            render("{{item.url}}", &scope, Escape::Url).unwrap(),
            "https://example.com/n?id=1&x=2"
        );
        assert!(render("{{item.title}}", &scope, Escape::Url).is_err());
        assert!(render("{{vars.missing}}", &scope, Escape::None).is_err());
    }

    #[test]
    fn replaces_only_the_secret_placeholders_written_in_the_template() {
        let secrets = Secrets {
            values: BTreeMap::from([("token".to_string(), "s3cr3t".to_string())]),
        };
        // 取得先の応答から読んだ値に、秘密の参照が書かれていても置き換えない。
        let vars = BTreeMap::from([("csrf".to_string(), "{{secret:token}}".to_string())]);
        let with_secrets = Scope {
            vars: Some(&vars),
            secrets: Some(&secrets),
            ..Scope::default()
        };
        assert_eq!(
            render(
                "Bearer {{secret:token}} {{vars.csrf}}",
                &with_secrets,
                Escape::None
            )
            .unwrap(),
            "Bearer s3cr3t {{secret:token}}"
        );
        assert!(render("{{secret:missing}}", &with_secrets, Escape::None).is_err());
        // 秘密の値を渡していない展開 (カタログのソース・URL・本文) では誤り。
        let without = Scope {
            vars: Some(&vars),
            ..Scope::default()
        };
        let err = render("Bearer {{secret:token}}", &without, Escape::None).unwrap_err();
        assert!(err.to_string().contains("秘密の値"), "{err}");
        assert_eq!(
            render("{{vars.csrf}}", &without, Escape::None).unwrap(),
            "{{secret:token}}"
        );
    }

    #[test]
    fn binds_only_variables() {
        let vars = BTreeMap::from([("base".to_string(), "https://x".to_string())]);
        assert_eq!(
            bind_vars("{{vars.base}}/{{ value }}?{{/id}}", &vars).unwrap(),
            "https://x/{{value}}?{{/id}}"
        );
        assert!(bind_vars("{{vars.nope}}", &vars).is_err());
    }
}
