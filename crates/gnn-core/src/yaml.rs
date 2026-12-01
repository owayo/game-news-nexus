//! 取得定義の YAML の読み書き。
//!
//! カタログには第三者が書いたファイルが入るため、YAML 1.2 の決まりで厳格に読み、
//! 資源の上限を設ける。アンカー・エイリアス・マージキー (`<<`)・独自タグ・
//! 1 ファイルに複数の文書は受け付けない。`yes` / `no` / `on` / `off` は真偽値にしない。

use std::fmt;
use std::fmt::Write as _;

use serde::Serialize;
use serde::de::DeserializeOwned;

/// 1 ファイルの大きさの上限。
pub const MAX_YAML_BYTES: usize = 256 * 1024;
/// 入れ子の深さの上限。
const MAX_DEPTH: usize = 32;
/// ノード数の上限。
const MAX_NODES: usize = 20_000;

/// YAML を読めなかった理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YamlError {
    /// 1 始まりの行。分かるときだけ。
    pub line: Option<u64>,
    /// 1 始まりの列。分かるときだけ。
    pub column: Option<u64>,
    pub message: String,
}

impl fmt::Display for YamlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.line, self.column) {
            (Some(line), Some(column)) => write!(f, "{line} 行 {column} 列: {}", self.message),
            (Some(line), None) => write!(f, "{line} 行: {}", self.message),
            _ => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for YamlError {}

impl YamlError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            line: None,
            column: None,
            message: message.into(),
        }
    }
}

/// 厳格に読む。
pub fn from_str<T: DeserializeOwned>(text: &str) -> Result<T, YamlError> {
    if text.len() > MAX_YAML_BYTES {
        return Err(YamlError::new(format!(
            "ファイルが大きすぎます (上限 {} KB)",
            MAX_YAML_BYTES / 1024
        )));
    }
    serde_saphyr::from_str_with_options(text, options()).map_err(|err| {
        let location = err.location();
        let message = err.without_snippet().to_string();
        YamlError {
            line: location.as_ref().map(|location| location.line()),
            column: location.as_ref().map(|location| location.column()),
            message: strip_location(&message),
        }
    })
}

/// YAML にする。
///
/// 人が読んで直す前提の書き方にする。
///
/// - 配列は親の下に字下げし、長い文字列も折り返さない (URL を `>` で折り返すと読みにくい)。
/// - 英字で始まる語だけの文字列 (`json` や ID、名前) は引用符を付けない。
/// - それ以外の文字列は単一引用符で囲む。CSS セレクタの `#` やテンプレートの `{{` を
///   YAML の記号と取り違えず、正規表現の `\` もそのまま書ける。
/// - 改行を含む文字列は `|` のブロックにする。ブロックでは読み直したときに同じ文字列に
///   ならないもの (改行だけ・字下げがずれるものなど) と、そのまま書けない文字を含む文字列は、
///   二重引用符で囲んでエスケープする。
///
/// 文字列は、書いたものを [`from_str`] で読むと元の文字列に戻る。
pub fn to_string<T: Serialize>(value: &T) -> Result<String, YamlError> {
    let value = serde_json::to_value(value).map_err(|err| YamlError::new(err.to_string()))?;
    let mut out = String::new();
    match &value {
        serde_json::Value::Object(map) if !map.is_empty() => write_map(&mut out, map, 0),
        serde_json::Value::Array(items) if !items.is_empty() => write_seq(&mut out, items, 0),
        scalar => {
            write_scalar(&mut out, scalar, 0);
            out.push('\n');
        }
    }
    Ok(out)
}

/// 1 行の YAML (フロー形式) にする。`{ selector: 'a', attr: href }` や `['.ad', '.share']`。
/// フォームの 1 行の入力欄で、表や配列の値を見せるために使う。
pub fn to_flow_string(value: &serde_json::Value) -> String {
    let mut out = String::new();
    write_flow(&mut out, value);
    out
}

fn write_flow(out: &mut String, value: &serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{ ");
            for (index, (key, value)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_key(out, key);
                out.push(' ');
                write_flow(out, value);
            }
            out.push_str(" }");
        }
        serde_json::Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_flow(out, item);
            }
            out.push(']');
        }
        serde_json::Value::String(text) if text.contains('\n') => write_double_quoted(out, text),
        scalar => write_scalar(out, scalar, 0),
    }
}

fn indent(out: &mut String, level: usize) {
    out.extend(std::iter::repeat_n(' ', level));
}

fn write_map(out: &mut String, map: &serde_json::Map<String, serde_json::Value>, level: usize) {
    for (index, (key, value)) in map.iter().enumerate() {
        if index > 0 {
            indent(out, level);
        }
        write_key(out, key);
        write_value(out, value, level);
    }
}

fn write_seq(out: &mut String, items: &[serde_json::Value], level: usize) {
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            indent(out, level);
        }
        out.push_str("- ");
        match item {
            serde_json::Value::Object(map) if !map.is_empty() => write_map(out, map, level + 2),
            serde_json::Value::Array(items) if !items.is_empty() => {
                write_seq(out, items, level + 2)
            }
            scalar => {
                write_scalar(out, scalar, level + 2);
                out.push('\n');
            }
        }
    }
}

/// `key:` の後ろを書く。入れ子は次の行から字下げする。
fn write_value(out: &mut String, value: &serde_json::Value, level: usize) {
    match value {
        serde_json::Value::Object(map) if !map.is_empty() => {
            out.push('\n');
            indent(out, level + 2);
            write_map(out, map, level + 2);
        }
        serde_json::Value::Array(items) if !items.is_empty() => {
            out.push('\n');
            indent(out, level + 2);
            write_seq(out, items, level + 2);
        }
        scalar => {
            out.push(' ');
            write_scalar(out, scalar, level + 2);
            out.push('\n');
        }
    }
}

fn write_key(out: &mut String, key: &str) {
    if is_plain_key(key) {
        out.push_str(key);
    } else {
        write_quoted(out, key);
    }
    out.push(':');
}

fn write_scalar(out: &mut String, value: &serde_json::Value, level: usize) {
    match value {
        serde_json::Value::Null => out.push_str("null"),
        serde_json::Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        serde_json::Value::Number(number) => out.push_str(&number.to_string()),
        serde_json::Value::String(text) => write_string(out, text, level),
        serde_json::Value::Array(_) => out.push_str("[]"),
        serde_json::Value::Object(_) => out.push_str("{}"),
    }
}

/// 文字列を書く。`level` はブロックの中身の字下げ (文書の直下の値なら 0)。
fn write_string(out: &mut String, text: &str, level: usize) {
    if text.contains('\n') {
        if fits_block(text, level) {
            write_block(out, text, level);
        } else {
            write_double_quoted(out, text);
        }
    } else if is_plain_word(text) {
        out.push_str(text);
    } else {
        write_quoted(out, text);
    }
}

/// 改行を含む文字列を `|` のブロックで書いて、読み直すと同じ文字列になるか。
///
/// - 中身の字下げは、空でない最初の行の先頭の空白の数から推定される。その行が空白で始まると
///   空白まで字下げとみなされる (`"\n  x"` が `"\nx"` になる)。空白だけの行が先にあっても同じ。
/// - 改行だけの文字列は、中身が空行だけになり、`|` では空の文字列になる (YAML 仕様の例 8.6)。
/// - 末尾の改行は 1 つまで (`|` と `|-` で表す。2 つ以上は `|+` が要る)。
/// - 文書の直下 (字下げなし) では、`---`・`...` で始まる行が文書の区切りになる。
/// - 改行のほかに、そのまま書けない文字 (タブなどの制御文字) がない。
fn fits_block(text: &str, level: usize) -> bool {
    level > 0
        && text
            .split('\n')
            .find(|line| !line.is_empty())
            .is_some_and(|line| !line.starts_with([' ', '\t']))
        && !text.ends_with("\n\n")
        && !text.chars().any(|ch| ch != '\n' && needs_escape(ch))
}

/// `|` のブロックで書く ([`fits_block`] を満たす文字列)。中身は `level` だけ字下げし、末尾の改行の
/// 有無で chomping を選ぶ。
fn write_block(out: &mut String, text: &str, level: usize) {
    out.push('|');
    if !text.ends_with('\n') {
        out.push('-');
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    for line in body.split('\n') {
        out.push('\n');
        if !line.is_empty() {
            indent(out, level);
            out.push_str(line);
        }
    }
}

/// 単一引用符で囲む。そのまま書けない文字があれば、二重引用符で囲んでエスケープする。
fn write_quoted(out: &mut String, text: &str) {
    if text.chars().any(needs_escape) {
        write_double_quoted(out, text);
        return;
    }
    out.push('\'');
    out.push_str(&text.replace('\'', "''"));
    out.push('\'');
}

/// 二重引用符で囲む。`"`・`\` と、そのまま書けない文字 ([`needs_escape`]) をエスケープする。
/// JSON の書き方は U+001F までしかエスケープせず、DEL などがそのまま残って読めないので使わない。
fn write_double_quoted(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            ch if needs_escape(ch) => {
                let code = u32::from(ch);
                let _ = if code <= 0xFF {
                    write!(out, "\\x{code:02X}")
                } else {
                    write!(out, "\\u{code:04X}")
                };
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// 引用符なし・単一引用符・ブロックにそのまま書けない文字。制御文字 (改行・タブを含む)、BOM と、
/// YAML の印字できる文字 (`c-printable`) でないもの。印字できない文字は、読むときに引用符の中でも
/// 断られる。
fn needs_escape(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{FEFF}' | '\u{FFFE}' | '\u{FFFF}')
}

/// 引用符なしで書いてよい語か。英字で始まり、文字・数字・`_`・`-`・`.`・語の間の空白だけで
/// できていて、真偽値や null と読まれる語でないもの。
fn is_plain_word(text: &str) -> bool {
    let Some(first) = text.chars().next() else {
        return false;
    };
    if !first.is_alphabetic() || text.ends_with(' ') || text.contains("  ") {
        return false;
    }
    if !text
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | ' '))
    {
        return false;
    }
    const RESERVED: [&str; 12] = [
        "y", "n", "yes", "no", "on", "off", "true", "false", "null", "nan", "inf", "infinity",
    ];
    !RESERVED.contains(&text.to_ascii_lowercase().trim_start_matches('.'))
}

fn is_plain_key(key: &str) -> bool {
    is_plain_word(key) && !key.contains(' ')
}

fn options() -> serde_saphyr::Options {
    let mut budget = serde_saphyr::Budget::default();
    budget.max_documents = 1;
    budget.max_anchors = 0;
    budget.max_aliases = 0;
    budget.max_merge_keys = 0;
    budget.max_depth = MAX_DEPTH;
    budget.max_nodes = MAX_NODES;
    budget.max_total_scalar_bytes = MAX_YAML_BYTES;

    let mut options = serde_saphyr::Options::default();
    options.budget = Some(budget);
    options.strict_booleans = true;
    options.legacy_octal_numbers = false;
    options.merge_keys = serde_saphyr::options::MergeKeyPolicy::Error;
    options.reject_unsupported_tags = true;
    options.with_snippet = false;
    options
}

/// 位置を別に持つので、文言の末尾の「at line X column Y」を外す。
fn strip_location(message: &str) -> String {
    let trimmed = message.trim();
    match trimmed.rfind(" at line ") {
        Some(index) => trimmed[..index].trim_end_matches([',', ' ']).to_string(),
        None => trimmed.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(deny_unknown_fields)]
    struct Sample {
        name: String,
        #[serde(default)]
        flag: bool,
    }

    #[test]
    fn reads_strictly() {
        assert_eq!(
            from_str::<Sample>("name: no\n").unwrap(),
            Sample {
                name: "no".into(),
                flag: false
            }
        );
        // YAML 1.1 の真偽値の書き方は受け付けない。
        assert!(from_str::<Sample>("name: a\nflag: yes\n").is_err());
        assert!(from_str::<Sample>("name: a\nflag: true\n").unwrap().flag);
        // アンカー・エイリアス・マージ・複数文書・未知の項目は読まない。
        assert!(from_str::<Sample>("name: &n a\nflag: false\n").is_err());
        assert!(from_str::<Vec<Sample>>("- &x {name: a}\n- *x\n").is_err());
        assert!(from_str::<Sample>("name: a\n---\nname: b\n").is_err());
        assert!(from_str::<Sample>("name: !custom a\n").is_err());
        let error = from_str::<Sample>("name: a\ntypo: 1\n").unwrap_err();
        assert_eq!(error.line, Some(2), "{error}");
    }

    #[test]
    fn writes_multiline_strings_that_read_back() {
        #[derive(Debug, PartialEq, serde::Serialize, Deserialize)]
        struct Note {
            text: String,
            #[serde(default)]
            list: Vec<String>,
        }
        for text in [
            "a\nb",
            "a\nb\n",
            "  a\nb",
            "a\n\n",
            "a\n\n\nb\n\n",
            "\tindented\nline",
            "# 見出し\n- 項目",
            // `|` で書くと、空行だけのブロックになって空の文字列に戻る (YAML 仕様の例 8.6)。
            "\n",
            // `|` で書くと、空でない最初の行の空白まで字下げとみなされて消える。
            "\n  x",
            "\n\n  - 項目\n",
            "\n  \nx",
            // 空でない最初の行のあとの空白は中身。
            "a\n  b\n   ",
            "\nx\n  y",
        ] {
            let note = Note {
                text: text.to_string(),
                list: vec![text.to_string()],
            };
            let yaml = to_string(&note).unwrap();
            assert_eq!(from_str::<Note>(&yaml).unwrap(), note, "{yaml}");
        }
        // 読み直して同じになるものは、これまでどおり `|` のブロックで書く。
        assert_eq!(
            to_string(&Note {
                text: "\nx\n  y".into(),
                list: Vec::new()
            })
            .unwrap(),
            "text: |-\n\n  x\n    y\nlist: []\n"
        );
        assert_eq!(
            to_string(&Note {
                text: "\n  x".into(),
                list: Vec::new()
            })
            .unwrap(),
            "text: \"\\n  x\"\nlist: []\n"
        );
    }

    /// 書いた YAML を読み直すと、どんな文字列も元の文字列に戻る。
    #[test]
    fn written_strings_read_back_unchanged() {
        #[derive(Debug, PartialEq, serde::Serialize, Deserialize)]
        struct Item {
            value: String,
        }
        #[derive(Debug, PartialEq, serde::Serialize, Deserialize)]
        struct Doc {
            text: String,
            list: Vec<String>,
            nested: Vec<Item>,
        }
        let parts: Vec<&str> = [
            // 空白・改行・制御文字。
            &["", " ", "  ", "\t", "\n", "\r", "\r\n", "\0"][..],
            // YAML で意味を持つ記号と語、複数バイトの文字。
            &[
                "a", "b c", "#", "'", "\"", "\\", ":", "- ", "? ", "a: b", "|", ">", "{", "[", "&",
                "*", "!", "%", "@", "`", "~", "---", "...", "null", "true", "no", "1", "0x1",
                ".inf", "日本", "😀",
            ],
            // 読むときに断られる文字 (DEL・C1 制御文字・U+FFFE・U+FFFF)、BOM、行の区切りに見える文字
            // (NEL・U+2028)、改行しない空白。
            &[
                "\u{7f}", "\u{9f}", "\u{fffe}", "\u{ffff}", "\u{feff}", "\u{85}", "\u{2028}",
                "\u{a0}",
            ],
        ]
        .concat();
        let mut texts: Vec<String> = Vec::new();
        for a in &parts {
            for b in &parts {
                texts.push(format!("{a}{b}"));
                for c in ["\n", " ", "a", "\n\n"] {
                    texts.push(format!("{a}{b}{c}"));
                    texts.push(format!("{c}{a}{b}"));
                }
            }
        }
        let mut failures = Vec::new();
        for text in &texts {
            let doc = Doc {
                text: text.clone(),
                list: vec![text.clone()],
                nested: vec![Item {
                    value: text.clone(),
                }],
            };
            let yaml = to_string(&doc).unwrap();
            if from_str::<Doc>(&yaml).ok().as_ref() != Some(&doc) {
                failures.push(format!("{text:?}: {yaml:?}"));
            }
            // 文書の直下の値。
            let top = to_string(text).unwrap();
            if from_str::<String>(&top).ok().as_ref() != Some(text) {
                failures.push(format!("{text:?}: {top:?}"));
            }
            // 1 行の書き方 (フォームの入力欄)。
            let flow = to_flow_string(&serde_json::json!({ "with": [text] }));
            if from_str::<serde_json::Value>(&flow).ok()
                != Some(serde_json::json!({ "with": [text] }))
            {
                failures.push(format!("{text:?}: {flow:?}"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} / {}\n{}",
            failures.len(),
            texts.len(),
            failures[..failures.len().min(20)].join("\n")
        );
    }

    /// フォームから作り直して保存する取得の定義も、読み直すと置換の文字列が変わらない
    /// (前は `with: "\n"` が黙って空になった)。
    #[test]
    fn source_definitions_keep_replacements() {
        let mut source = crate::templates::blank(crate::source::ListKind::Html, "sample".into());
        source.body.replace = ["\n", "\n  ", "\n  - ", "\u{7f}"]
            .iter()
            .map(|with| crate::source::ReplaceRule {
                pattern: r"<br\s*/?>".into(),
                with: with.to_string(),
            })
            .collect();
        let yaml = source.to_yaml().unwrap();
        assert_eq!(
            crate::source::SourceConfig::from_yaml(&yaml).unwrap(),
            source,
            "{yaml}"
        );
    }

    #[test]
    fn writes_flow_values() {
        let value = serde_json::json!({"selector": "div[data-x]", "attr": "href", "remove": ["h2", ".date"], "count": 3, "y": true});
        let text = to_flow_string(&value);
        assert_eq!(
            text,
            "{ selector: 'div[data-x]', attr: href, remove: [h2, '.date'], count: 3, 'y': true }"
        );
        assert_eq!(from_str::<serde_json::Value>(&text).unwrap(), value);
    }

    #[test]
    fn rejects_large_files() {
        let text = format!("name: '{}'\n", "a".repeat(MAX_YAML_BYTES));
        assert!(from_str::<Sample>(&text).is_err());
    }
}
