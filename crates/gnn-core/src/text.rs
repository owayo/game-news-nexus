//! 検索用の正規化と、HTML からの文字列抽出。

use std::borrow::Cow;
use std::ops::Range;

use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfkc_quick};
use unicode_segmentation::UnicodeSegmentation;

/// 検索用に正規化する。書記素ごとに NFKC をかけて小文字にする。
///
/// 全角英数と半角カナを揃え、大文字小文字を区別しない。書記素単位にするのは、
/// 半角カナの濁点のような結合文字を、元の文字列の位置へ対応づけられるようにするため。
pub fn normalize(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    // 既に NFKC なら書記素ごとに分けず、各文字の小文字化だけで済む。
    if is_nfkc_quick(text.chars()) == IsNormalized::Yes {
        return text.chars().flat_map(char::to_lowercase).collect();
    }
    let mut out = String::with_capacity(text.len());
    for grapheme in text.graphemes(true) {
        push_normalized(&mut out, grapheme);
    }
    out
}

/// 単独で 1 書記素を構成し、NFKC と小文字化で変わらない日本語の文字。
fn plain_japanese(ch: char) -> bool {
    matches!(
        ch,
        'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ー' | '\u{4e00}'..='\u{9fff}' | '、' | '。' | '「' | '」' | '・'
    )
}

fn push_normalized(out: &mut String, grapheme: &str) {
    // 1 文字で 1 書記素を構成する場合だけ、変換不要な文字と ASCII を直接書く。
    // 濁点や異体字セレクタが付く場合は、書記素全体を正規化する。
    if let [byte] = grapheme.as_bytes() {
        out.push(byte.to_ascii_lowercase() as char);
        return;
    }
    if grapheme.len() == 3 && grapheme.chars().next().is_some_and(plain_japanese) {
        out.push_str(grapheme);
        return;
    }
    for ch in grapheme.nfkc() {
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
}

/// `text` の中で `query` に一致する範囲を、`text` のバイト位置で返す。
///
/// 比較は [`normalize`] で正規化した文字列同士で行う。
pub fn find_matches(text: &str, query: &str) -> Vec<Range<usize>> {
    find_normalized(text, &normalize(query.trim()))
}

fn find_normalized(text: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() {
        return Vec::new();
    }
    // 位置が変わらない文字だけなら書記素の分割と元の位置の記録を省く。
    // 濁点や異体字セレクタ、CR (CRLF で 1 書記素) があれば元の範囲を調べる。
    if (text.is_ascii() || text.chars().all(|ch| ch.is_ascii() || plain_japanese(ch)))
        && !text.contains('\r')
    {
        return text
            .to_ascii_lowercase()
            .match_indices(needle)
            .map(|(start, _)| start..start + needle.len())
            .collect();
    }

    // バイト数が変わるか、一致の境界が書記素の途中に来る場合だけ元の範囲を記録する。
    let mut normalized = String::with_capacity(text.len());
    let mut origins = Vec::new();
    for (offset, grapheme) in text.grapheme_indices(true) {
        let start = normalized.len();
        push_normalized(&mut normalized, grapheme);
        let added = &normalized[start..];
        if added.len() != grapheme.len() || added.chars().nth(1).is_some() {
            origins.push((normalized.len(), offset..offset + grapheme.len()));
        }
    }

    // 直前の記録の末尾から同じ距離だけ進む。次の記録の開始位置を越えた場合は
    // その書記素の途中なので、一致範囲をその全体に広げる。
    let boundary = |position: usize| {
        let index = origins.partition_point(|(end, _)| *end <= position);
        let offset = origins[..index]
            .last()
            .map_or(position, |(end, original)| original.end + (position - end));
        match origins.get(index) {
            Some((_, original)) if offset > original.start => original.clone(),
            _ => offset..offset,
        }
    };

    let mut matches: Vec<Range<usize>> = Vec::new();
    for (start, _) in normalized.match_indices(needle) {
        let range = boundary(start).start..boundary(start + needle.len()).end;
        // 同じ書記素に広がった一致は、後ろの一致だけが含む文字も残す。
        if let Some(previous) = matches.last_mut()
            && range.start < previous.end
        {
            previous.end = previous.end.max(range.end);
        } else {
            matches.push(range);
        }
    }
    matches
}

/// `<` から始まるタグやコメントの末尾の `>` の位置。属性値の中の `>` は飛ばす。
fn markup_end(raw: &str) -> Option<usize> {
    if raw.starts_with("<!--") {
        return raw.find("-->").map(|start| start + 2);
    }
    let mut quote = None;
    for (index, byte) in raw.bytes().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if matches!(byte, b'\'' | b'"') => quote = Some(byte),
            None if byte == b'>' => return Some(index),
            None => {}
        }
    }
    None
}

/// 本文の抽出と強調で同じ範囲を読み飛ばす。script と style の中の「<」はタグの始まりではない。
fn split_markup(raw: &str) -> Option<(&str, &str)> {
    let (tag, rest) = raw.split_at(markup_end(raw)? + 1);
    if !matches!(tag.as_bytes().get(1), Some(b's' | b'S')) {
        return Some((tag, rest));
    }
    let name = tag_name(tag);
    if !name.eq_ignore_ascii_case("script") && !name.eq_ignore_ascii_case("style") {
        return Some((tag, rest));
    }

    // 終了タグは大文字小文字を区別せず、名前と「>」の間に空白があってもよい。
    for (index, _) in rest.match_indices("</") {
        let Some((candidate, tail)) = rest[index + 2..].split_at_checked(name.len()) else {
            continue;
        };
        if candidate.eq_ignore_ascii_case(name)
            && let Some(after) = tail.trim_ascii_start().strip_prefix('>')
        {
            return Some((&raw[..raw.len() - after.len()], after));
        }
    }
    Some((raw, ""))
}

/// 「script-info」のような別の要素を先頭の英数字だけで判定しない。
fn tag_name(tag: &str) -> &str {
    tag[1..]
        .trim_start_matches('/')
        .split(|ch: char| ch.is_ascii_whitespace() || matches!(ch, '/' | '>'))
        .next()
        .unwrap_or_default()
}

/// HTML から表示文字列を取り出す。ブロック要素と `<br>` は改行にする。
///
/// 検索と一覧の抜粋に使う。崩れた HTML でも止まらないことを優先した簡易な実装。
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut rest = html;

    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            push_text(&mut out, rest);
            break;
        };
        push_text(&mut out, &rest[..lt]);
        rest = &rest[lt..];

        let Some((markup, tail)) = split_markup(rest) else {
            if !rest.starts_with("<!--") {
                push_text(&mut out, rest);
            }
            break;
        };
        rest = tail;
        match tag_name(markup).to_ascii_lowercase().as_str() {
            "br" => push_newline(&mut out),
            "td" | "th" if !markup.starts_with("</") => push_separator(&mut out),
            name if BLOCK_TAGS.contains(&name) => push_newline(&mut out),
            _ => {}
        }
    }

    let mut text = String::with_capacity(out.len());
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
    text
}

const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "dl",
    "dt",
    "dd",
    "table",
    "tr",
    "article",
    "section",
    "header",
    "footer",
    "blockquote",
    "pre",
    "figure",
    "figcaption",
    "hr",
];

fn push_text(out: &mut String, raw: &str) {
    let decoded = decoded_text(raw);
    for ch in decoded.chars() {
        // 改行も含め、空白の並びは 1 つの空白にする。改行はブロック要素と <br> だけで作る。
        if ch.is_whitespace() {
            if !out.ends_with([' ', '\n']) && !out.is_empty() {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
}

fn push_newline(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn push_separator(out: &mut String) {
    if !out.is_empty() && !out.ends_with([' ', '\n']) {
        out.push(' ');
    }
}

/// HTML の文字参照を戻す。
pub fn decode_entities(raw: &str) -> String {
    decoded_text(raw).into_owned()
}

// 文字参照がなければ、テキストノードを読み取るだけのために複製しない。
fn decoded_text(raw: &str) -> Cow<'_, str> {
    if !raw.contains('&') {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let semi = rest
            .char_indices()
            .take_while(|(index, _)| *index < 12)
            .find(|(_, ch)| *ch == ';')
            .map(|(index, _)| index);
        let Some(semi) = semi else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => entity[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// HTML の文字の部分で `query` に一致する箇所を `<mark>` で囲む。タグの中は触らない。
///
/// 本文の検索語を目立たせるのに使う。比較は [`find_matches`] と同じ正規化で行う。
pub fn mark_html(html: &str, query: &str) -> String {
    let needle = normalize(query.trim());
    if needle.is_empty() {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + 64);
    let mut rest = html;
    while !rest.is_empty() {
        match rest.find('<') {
            Some(0) => {
                let (markup, tail) = split_markup(rest).unwrap_or((rest, ""));
                out.push_str(markup);
                rest = tail;
            }
            Some(lt) => {
                mark_text(&mut out, &rest[..lt], &needle);
                rest = &rest[lt..];
            }
            None => {
                mark_text(&mut out, rest, &needle);
                break;
            }
        }
    }
    out
}

fn mark_text(out: &mut String, escaped: &str, needle: &str) {
    let text = decoded_text(escaped);
    let matches = find_normalized(&text, needle);
    if matches.is_empty() {
        out.push_str(escaped);
        return;
    }
    let mut last = 0;
    for range in matches {
        push_escaped(out, &text[last..range.start]);
        out.push_str("<mark>");
        push_escaped(out, &text[range.clone()]);
        out.push_str("</mark>");
        last = range.end;
    }
    push_escaped(out, &text[last..]);
}

/// HTML の特殊文字を逃がす。
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_escaped(&mut out, text);
    out
}

fn push_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn normalizes_width_and_case() {
        assert_eq!(normalize("ＡＢＣ１２３"), "abc123");
        assert_eq!(normalize("ｶﾞﾁｬ"), "ガチャ");
        assert_eq!(normalize("Maintenance"), "maintenance");
        assert_eq!(normalize("ΟΣ"), "οσ");
        assert_eq!(find_matches("ABCabc", "ＡｂＣ"), vec![0..3, 3..6]);
    }

    #[test]
    fn normalizes_mixed_japanese_like_the_unicode_tables() {
        // 全角文字を含め、書記素ごとに処理する経路を通す。
        let mut text = String::from("ＡＢＣabcXYZ １２３ ｶﾞ か\u{3099} 葛\u{E0100} ㍿");
        text.extend('ぁ'..='ヿ');
        text.extend('\u{4e00}'..='\u{9fff}');
        let expected: String = text
            .graphemes(true)
            .flat_map(|g| g.nfkc())
            .flat_map(char::to_lowercase)
            .collect();
        assert_eq!(normalize(&text), expected);
    }

    #[test]
    fn matches_keep_byte_positions_in_mixed_titles() {
        let title = "「予告」ABC・第二弾、abc。";
        let matches = find_matches(title, "ＡＢＣ");
        assert_eq!(matches, vec![12..15, 30..33]);
        // 異体字セレクタの途中や結合された濁点の手前で強調を切らない。
        let text = "葛\u{E0100}とか\u{3099}く";
        assert_eq!(&text[find_matches(text, "葛")[0].clone()], "葛\u{E0100}");
        assert_eq!(&text[find_matches(text, "が")[0].clone()], "か\u{3099}");
        assert!(find_matches("告知\r\n本文", "告知\n本文").is_empty());
    }

    #[test]
    fn escapes_matches_and_surrounding_text_once() {
        assert_eq!(
            mark_html("<p>&lt;A&amp;B&gt; &amp;</p>", "&"),
            "<p>&lt;A<mark>&amp;</mark>B&gt; <mark>&amp;</mark></p>"
        );
    }

    #[test]
    fn combines_matches_that_share_an_expanded_grapheme() {
        // 「‼」は「!!」に展開される。前後の一致を元に戻すと真ん中の文字が重なる。
        assert_eq!(
            mark_html("<p>!‼! 続き</p>", "!!"),
            "<p><mark>!‼!</mark> 続き</p>"
        );
        assert_eq!(mark_html("<p>ﬃ</p>", "f"), "<p><mark>ﬃ</mark></p>");
    }

    #[test]
    fn finds_matches_in_original_positions() {
        let text = "定期メンテナンスのお知らせ（ＭＡＩＮＴＥＮＡＮＣＥ）";
        let matches = find_matches(text, "maintenance");
        assert_eq!(matches.len(), 1);
        assert_eq!(&text[matches[0].clone()], "ＭＡＩＮＴＥＮＡＮＣＥ");

        let text = "ｶﾞﾁｬ更新とガチャ追加";
        let matches = find_matches(text, "ガチャ");
        let found: Vec<&str> = matches.iter().map(|range| &text[range.clone()]).collect();
        assert_eq!(found, vec!["ｶﾞﾁｬ", "ガチャ"]);

        assert!(find_matches(text, "  ").is_empty());
    }

    #[test]
    fn matches_cover_whole_graphemes_after_expansion_and_contraction() {
        // 同じバイト数に展開する合字、半角の濁点、結合文字、複数の絵文字を含む書記素。
        let text = "ﬃＡｶﾞか\u{3099}👩‍💻İa";
        for (query, expected) in [
            ("f", vec!["ﬃ"]),
            ("iＡガ", vec!["ﬃＡｶﾞ"]),
            ("ガが", vec!["ｶﾞか\u{3099}"]),
            ("💻", vec!["👩‍💻"]),
            ("i", vec!["ﬃ", "İ"]),
            ("a", vec!["Ａ", "a"]),
        ] {
            let found: Vec<_> = find_matches(text, query)
                .into_iter()
                .map(|range| &text[range])
                .collect();
            assert_eq!(found, expected, "{query}");
        }
    }

    #[test]
    fn marks_normalized_query_in_each_text_node() {
        assert_eq!(
            mark_html(
                "<p>ｶﾞﾁｬ&amp;ガチャ</p><b>ガチャ</b><p>ガ<b>チャ</b></p>",
                "　ｶﾞﾁｬ "
            ),
            "<p><mark>ｶﾞﾁｬ</mark>&amp;<mark>ガチャ</mark></p><b><mark>ガチャ</mark></b><p>ガ<b>チャ</b></p>"
        );
    }

    #[test]
    fn extracts_text_from_html() {
        let html = "<div>告知<br>本文&amp;詳細</div><p>二段落目</p><script>var x = '<p>';</script><!-- c --><table><tr><td>A</td><td>B</td></tr></table>";
        assert_eq!(html_to_text(html), "告知\n本文&詳細\n二段落目\nA B");
    }

    #[test]
    fn marks_matches_outside_tags() {
        assert_eq!(
            mark_html(
                r#"<p class="ガチャ">ガチャ&amp;ｶﾞﾁｬ</p><img alt="ガチャ">"#,
                "ガチャ"
            ),
            r#"<p class="ガチャ"><mark>ガチャ</mark>&amp;<mark>ｶﾞﾁｬ</mark></p><img alt="ガチャ">"#
        );
        assert_eq!(
            mark_html("<p>a&lt;b</p>", "<"),
            "<p>a<mark>&lt;</mark>b</p>"
        );
        assert_eq!(mark_html("<p>x</p>", " "), "<p>x</p>");
    }

    #[test]
    fn text_resumes_after_script_and_style_end_tags_with_spaces() {
        for tag in ["script", "style"] {
            let html = format!("<{tag}>告知</{} \t><p>本文</p>", tag.to_ascii_uppercase());
            assert_eq!(html_to_text(&html), "本文");
        }
        assert_eq!(html_to_text("<script-info>本文</script-info>"), "本文");
    }

    #[test]
    fn marks_only_visible_text_around_script_and_style() {
        let hidden = "<STYLE>/* 告知 */</style><script>if (a < b) '告知';</script>";
        let html = format!("告知{hidden}告知");
        assert_eq!(
            mark_html(&html, "告知"),
            format!("<mark>告知</mark>{hidden}<mark>告知</mark>")
        );
        assert_eq!(mark_html("<script>告知", "告知"), "<script>告知");
        assert_eq!(html_to_text("<script>告知"), "");
    }

    #[test]
    fn quoted_angles_and_comments_are_not_searchable_text() {
        let html = r#"<p title="1 > 告知" data-note='2 > 告知'><!-- > 告知 -->告知</p>"#;
        assert_eq!(html_to_text(html), "告知");
        assert_eq!(
            mark_html(html, "告知"),
            r#"<p title="1 > 告知" data-note='2 > 告知'><!-- > 告知 --><mark>告知</mark></p>"#
        );
        assert_eq!(html_to_text("本文<!-- > 未完"), "本文");
        assert_eq!(mark_html("本文<!-- > 未完", "未完"), "本文<!-- > 未完");
    }

    #[test]
    fn decodes_and_escapes_entities() {
        assert_eq!(
            decode_entities("a&amp;b&#12354;&#x3042;&unknown;&"),
            "a&bああ&unknown;&"
        );
        assert_eq!(
            decode_entities("新作 & 予約開始のお知らせ"),
            "新作 & 予約開始のお知らせ"
        );
        assert_eq!(
            escape_html("<a href=\"x\">'&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }
}
