//! 本文 HTML の整形。
//!
//! 表示に使う gpui-kit の `TextView` が描ける範囲のタグに寄せ、スクリプトや装飾、
//! 空の要素、連続した改行を取り除く。相対 URL は絶対 URL にし、遅延読み込みの画像は
//! 本来の URL に戻す。元の Python 実装は正規表現と BeautifulSoup を収束するまで
//! 繰り返していたが、ここでは 1 度の DOM 走査で同じ結果を作る。

use std::cell::Cell;

use ego_tree::iter::Edge;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use scraper::{ElementRef, Html, Node};
use url::Url;

use gnn_core::text::escape_html;

/// 整形の設定。
#[derive(Debug, Clone, Copy, Default)]
pub struct CleanOptions<'a> {
    /// 相対 URL の基準。
    pub base_url: Option<&'a Url>,
    /// 文字列中の改行を `<br>` にする。
    pub newlines_to_br: bool,
    /// 空の要素と余分な改行を取り除く。`false` でも危険なタグは除き、URL は直す。
    pub tidy: bool,
}

/// 本文 HTML を整形する。
pub fn clean_html(html: &str, options: CleanOptions<'_>) -> String {
    let fragment = Html::parse_fragment(html);
    let root = fragment.root_element();
    let mut nodes = convert_children(root, &options, Context::default());
    if options.tidy {
        tidy_children(&mut nodes, true);
    }
    let mut out = String::with_capacity(html.len());
    for node in &nodes {
        serialize(node, &mut out);
    }
    out.trim().to_string()
}

/// 本文に HTML の要素の開始タグがあるか。本文の形式 `auto` で、記事ごとに HTML かテキストかを決めるのに使う。
///
/// HTML の字句の決まり (html5ever のトークナイザ) で読み、知っている要素 ([`HTML_ELEMENTS`]) の開始タグが
/// 1 つでもあれば HTML とみなす (`<br>`・`<img>` だけでもよい)。正規表現で探すとコメントや属性の値の中の
/// `<p>` も拾い、構文木を作ると `</br>` からも `br` の要素ができるので、字句で見る。
/// `<告知>`・`a < b`・`<3` (タグにならない)、知らない名前のタグ (`Press <Enter>`)、コメントの中のタグ、
/// 終了タグ・文書型宣言・文字参照だけの本文は HTML とみなさない。
pub fn has_html_start_tag(text: &str) -> bool {
    if !text.contains('<') {
        return false;
    }
    let tokenizer = Tokenizer::new(StartTagFinder::default(), TokenizerOpts::default());
    let input = BufferQueue::default();
    input.push_back(StrTendril::from_slice(text));
    // 字句を読み切るだけなので、途中の結果 (スクリプトの実行待ち) は使わない。
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.found.get()
}

/// 知っている要素の開始タグを見つけたかを覚える。
#[derive(Default)]
struct StartTagFinder {
    found: Cell<bool>,
}

impl TokenSink for StartTagFinder {
    type Handle = ();

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<()> {
        if let Token::TagToken(tag) = token
            && tag.kind == TagKind::StartTag
            && is_html_element(&tag.name)
        {
            self.found.set(true);
        }
        TokenSinkResult::Continue
    }
}

/// HTML の要素の名前か (トークナイザが ASCII の小文字にしたもの)。
fn is_html_element(name: &str) -> bool {
    HTML_ELEMENTS.binary_search(&name).is_ok()
}

/// HTML の要素の名前 (HTML Living Standard の要素と、古いページでまだ使われる要素)。昇順に並べる
/// (二分探索で引く)。整形で出すタグと中身ごと捨てる要素 ([`DROP`]) も、すべてここに入れる。
const HTML_ELEMENTS: &[&str] = &[
    "a",
    "abbr",
    "acronym",
    "address",
    "applet",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "basefont",
    "bdi",
    "bdo",
    "bgsound",
    "big",
    "blink",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "font",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "listing",
    "main",
    "map",
    "mark",
    "marquee",
    "math",
    "menu",
    "meta",
    "meter",
    "nav",
    "nobr",
    "noembed",
    "noframes",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "picture",
    "plaintext",
    "pre",
    "progress",
    "q",
    "rb",
    "rp",
    "rt",
    "rtc",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "svg",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "tt",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
    "xmp",
];

#[derive(Debug, Clone, PartialEq)]
enum CNode {
    Text(String),
    Element {
        name: &'static str,
        attrs: Vec<(&'static str, String)>,
        children: Vec<CNode>,
    },
}

impl CNode {
    fn br() -> Self {
        CNode::Element {
            name: "br",
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    fn is_br(&self) -> bool {
        matches!(self, CNode::Element { name: "br", .. })
    }

    fn is_blank_text(&self) -> bool {
        matches!(self, CNode::Text(text) if text.trim().is_empty())
    }

    fn is_block(&self) -> bool {
        matches!(self, CNode::Element { name, .. } if BLOCK_OUTPUT.contains(name))
    }

    /// 文字・画像・罫線・表のいずれかを含むか。
    fn has_content(&self) -> bool {
        match self {
            CNode::Text(text) => !text.trim().is_empty(),
            CNode::Element { name, children, .. } => {
                matches!(*name, "img" | "hr" | "table") || children.iter().any(CNode::has_content)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Context {
    in_pre: bool,
    in_table_cell: bool,
    /// 出力する要素の入れ子の深さ (タグを外した要素は数えない)。
    depth: usize,
}

/// 出力する要素の入れ子の上限。これより深い要素は、構造を作らずに文字だけを取り出す。
/// 変換・整理・書き出しは入れ子の深さだけ再帰するので、取得先のページ (第三者が書く) の入れ子が
/// 深すぎてもスタックを使い切らないようにする (Rust のスタックあふれはプロセスごと止まる)。
/// 記事の本文の入れ子はふつう数十段までなので、表示は変わらない。
const MAX_DEPTH: usize = 128;

/// 出力するブロック要素。
const BLOCK_OUTPUT: &[&str] = &[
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
    "table",
    "thead",
    "tbody",
    "tr",
    "td",
    "th",
    "blockquote",
    "pre",
    "hr",
    "section",
    "article",
    "header",
    "footer",
    "aside",
    "figure",
    "figcaption",
];

/// 中身ごと捨てる要素。
const DROP: &[&str] = &[
    "script", "style", "noscript", "template", "iframe", "object", "embed", "svg", "canvas",
    "form", "input", "button", "select", "textarea", "link", "meta", "head", "title", "audio",
    "video", "source", "track", "map", "base",
];

/// 出力するタグ名に置き換える。`None` は子だけを残す (タグを外す)。
fn output_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "p" => "p",
        "div" | "center" | "main" | "nav" | "address" | "details" | "summary" | "dl" | "dd"
        | "fieldset" => "div",
        "dt" => "p",
        "h1" => "h1",
        "h2" => "h2",
        "h3" => "h3",
        "h4" => "h4",
        "h5" => "h5",
        "h6" => "h6",
        "ul" => "ul",
        "ol" => "ol",
        "li" => "li",
        "table" => "table",
        "thead" => "thead",
        "tbody" | "tfoot" => "tbody",
        "tr" => "tr",
        "td" => "td",
        "th" => "th",
        "blockquote" => "blockquote",
        "pre" => "pre",
        "hr" => "hr",
        "section" => "section",
        "article" => "article",
        "header" => "header",
        "footer" => "footer",
        "aside" => "aside",
        "figure" => "figure",
        "figcaption" => "figcaption",
        "a" => "a",
        "b" | "strong" => "strong",
        "i" | "em" | "cite" | "var" => "em",
        "u" | "ins" => "u",
        "s" | "del" | "strike" => "s",
        "code" | "kbd" | "samp" | "tt" => "code",
        "mark" => "mark",
        "br" => "br",
        "img" => "img",
        _ => return None,
    })
}

fn convert_children(
    element: ElementRef<'_>,
    options: &CleanOptions<'_>,
    context: Context,
) -> Vec<CNode> {
    let mut out = Vec::new();
    for child in element.children() {
        match child.value() {
            Node::Text(text) => push_text(&mut out, text, options, context),
            Node::Element(_) => {
                if let Some(child) = ElementRef::wrap(child) {
                    out.extend(convert_element(child, options, context));
                }
            }
            _ => {}
        }
    }
    out
}

fn push_text(out: &mut Vec<CNode>, text: &str, options: &CleanOptions<'_>, context: Context) {
    if text.is_empty() {
        return;
    }
    if !options.newlines_to_br || context.in_pre || context.in_table_cell || !text.contains('\n') {
        out.push(CNode::Text(text.to_string()));
        return;
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = normalized.split('\n').peekable();
    while let Some(line) = lines.next() {
        if !line.is_empty() {
            out.push(CNode::Text(line.to_string()));
        }
        if lines.peek().is_some() {
            out.push(CNode::br());
        }
    }
}

fn convert_element(
    element: ElementRef<'_>,
    options: &CleanOptions<'_>,
    context: Context,
) -> Vec<CNode> {
    let raw_name = element.value().name().to_ascii_lowercase();
    if DROP.contains(&raw_name.as_str()) {
        return Vec::new();
    }
    if context.depth >= MAX_DEPTH {
        return flatten_text(element, options, context);
    }

    let Some(name) = output_name(&raw_name) else {
        return convert_children(element, options, context);
    };

    match name {
        "br" => return vec![CNode::br()],
        "img" => return convert_image(element, options).into_iter().collect(),
        "hr" => {
            return vec![CNode::Element {
                name: "hr",
                attrs: Vec::new(),
                children: Vec::new(),
            }];
        }
        _ => {}
    }

    let child_context = Context {
        in_pre: context.in_pre || name == "pre",
        in_table_cell: context.in_table_cell || matches!(name, "td" | "th"),
        depth: context.depth + 1,
    };
    let mut children = convert_children(element, options, child_context);

    // 表のセルの中の段落は TextView が描けないため、改行に置き換える。
    if context.in_table_cell
        && matches!(
            name,
            "p" | "div" | "section" | "article" | "header" | "footer" | "li"
        )
    {
        children.push(CNode::br());
        return children;
    }

    let mut attrs = Vec::new();
    match name {
        "a" => {
            let href = element
                .attr("href")
                .and_then(|href| resolve_url(href, options.base_url, LinkKind::Anchor));
            match href {
                Some(href) => attrs.push(("href", href)),
                None => return children,
            }
            if let Some(title) = element
                .attr("title")
                .filter(|title| !title.trim().is_empty())
            {
                attrs.push(("title", title.trim().to_string()));
            }
        }
        "td" | "th" => {
            for attr in ["colspan", "rowspan"] {
                if let Some(value) = element
                    .attr(attr)
                    .filter(|value| value.parse::<u32>().is_ok_and(|n| n > 1))
                {
                    attrs.push((attr, value.to_string()));
                }
            }
        }
        "mark" => {
            if let Some(color) = element.attr("color") {
                attrs.push(("color", color.to_string()));
            }
        }
        _ => {}
    }

    vec![CNode::Element {
        name,
        attrs,
        children,
    }]
}

/// 入れ子の上限より深い要素の中身。文字だけを、書かれた順に 1 つにまとめる (再帰しない。捨てる要素の
/// 中の文字は入れない)。
fn flatten_text(
    element: ElementRef<'_>,
    options: &CleanOptions<'_>,
    context: Context,
) -> Vec<CNode> {
    let mut text = String::new();
    // 捨てる要素の中を読んでいるあいだは、その要素の ID (閉じたところで戻る)。
    let mut skipping = None;
    for edge in element.traverse() {
        match edge {
            Edge::Open(node) if skipping.is_none() => match node.value() {
                Node::Text(chunk) => text.push_str(chunk),
                Node::Element(child)
                    if DROP.contains(&child.name().to_ascii_lowercase().as_str()) =>
                {
                    skipping = Some(node.id());
                }
                _ => {}
            },
            Edge::Close(node) if skipping == Some(node.id()) => skipping = None,
            _ => {}
        }
    }
    let mut out = Vec::new();
    push_text(&mut out, &text, options, context);
    out
}

/// 遅延読み込みで本来の URL を持つ属性。
const LAZY_SRC: &[&str] = &[
    "data-lazy-src",
    "data-src",
    "data-original",
    "data-lazy",
    "data-echo",
];

fn convert_image(element: ElementRef<'_>, options: &CleanOptions<'_>) -> Option<CNode> {
    let lazy = LAZY_SRC
        .iter()
        .find_map(|attr| element.attr(attr))
        .filter(|src| !src.trim().is_empty());
    let srcset = || {
        element
            .attr("data-srcset")
            .or_else(|| element.attr("srcset"))
            .and_then(|srcset| srcset.split(',').next())
            .and_then(|candidate| candidate.split_whitespace().next())
    };
    let src = lazy
        .or_else(|| element.attr("src").filter(|src| !src.trim().is_empty()))
        .or_else(srcset)?;
    // 問い合わせは外さない。署名付きの URL は外すと取れなくなる。取得のたびに変わる問い合わせは
    // 取得の定義の `url_identity.images` で宣言し、保存のときに画像の参照にする。
    let src = resolve_url(src, options.base_url, LinkKind::Image)?;

    let mut attrs = vec![("src", src)];
    if let Some(alt) = element.attr("alt").filter(|alt| !alt.trim().is_empty()) {
        attrs.push(("alt", alt.trim().to_string()));
    }
    for attr in ["width", "height"] {
        if let Some(value) = element
            .attr(attr)
            .map(str::trim)
            .filter(|value| is_length(value))
        {
            attrs.push((attr, value.to_string()));
        }
    }
    Some(CNode::Element {
        name: "img",
        attrs,
        children: Vec::new(),
    })
}

fn is_length(value: &str) -> bool {
    let number = value.trim_end_matches("px").trim_end_matches('%');
    !number.is_empty() && number.parse::<f32>().is_ok_and(|n| n > 0.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkKind {
    Anchor,
    Image,
}

/// URL を絶対 URL にする。使えないスキームは `None`。
fn resolve_url(raw: &str, base: Option<&Url>, kind: LinkKind) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with('#') {
        return None;
    }
    if kind == LinkKind::Image && raw.starts_with("data:image/") {
        return Some(raw.to_string());
    }
    let url = match Url::parse(raw) {
        Ok(url) => url,
        Err(url::ParseError::RelativeUrlWithoutBase) => base?.join(raw).ok()?,
        Err(_) => return None,
    };
    let allowed = match kind {
        LinkKind::Anchor => matches!(url.scheme(), "http" | "https" | "mailto"),
        LinkKind::Image => matches!(url.scheme(), "http" | "https" | "file"),
    };
    allowed.then(|| url.to_string())
}

/// 空の要素と余分な改行を取り除く。`block` は、この並びがブロック要素の中身か。
fn tidy_children(children: &mut Vec<CNode>, block: bool) {
    for child in children.iter_mut() {
        if let CNode::Element {
            name,
            children: grand,
            ..
        } = child
        {
            let is_block = BLOCK_OUTPUT.contains(name);
            tidy_children(grand, is_block);
        }
    }

    // 中身のない要素を消す。表の構造と画像・改行・罫線は残す。
    children.retain(|child| match child {
        CNode::Element { name, .. }
            if matches!(*name, "br" | "img" | "hr" | "td" | "th" | "tr") =>
        {
            true
        }
        CNode::Element { .. } => child.has_content(),
        CNode::Text(_) => true,
    });

    // ブロック要素の前後にある改行と空白を消す。前から 1 つずつ決め、残すものをその場で前に詰める
    // (`kept` より前が残したもの、`read` より後ろがまだ見ていないもの)。消すかどうかは、残した直前の要素と
    // まだ見ていない後ろの要素で決める。1 つずつ Vec から消すと、改行が多い本文で要素の数の 2 乗の
    // 時間がかかる。
    let mut kept: usize = 0;
    // 残した要素のうち、空白でない最後のものがブロックか。
    let mut previous_is_block = false;
    for read in 0..children.len() {
        let child = &children[read];
        let blank = child.is_blank_text();
        let remove = if blank {
            children.get(read + 1).is_some_and(CNode::is_block)
                || kept
                    .checked_sub(1)
                    .is_some_and(|last| children[last].is_block())
        } else if child.is_br() {
            next_meaningful_is_block(children, read + 1) || previous_is_block
        } else {
            false
        };
        if remove {
            continue;
        }
        if !blank {
            previous_is_block = children[read].is_block();
        }
        children.swap(kept, read);
        kept += 1;
    }
    children.truncate(kept);

    // 連続した改行は 2 つまでにする (空行 1 行分)。
    let mut run = 0;
    children.retain(|child| {
        if child.is_br() {
            run += 1;
            return run <= 2;
        }
        if !child.is_blank_text() {
            run = 0;
        }
        true
    });

    // ブロックの先頭と末尾の改行・空白を消す。
    if block {
        let leading = children
            .iter()
            .take_while(|child| child.is_br() || child.is_blank_text())
            .count();
        children.drain(..leading);
        while children
            .last()
            .is_some_and(|child| child.is_br() || child.is_blank_text())
        {
            children.pop();
        }
    }
}

/// `from` から後ろで空白でない最初の要素がブロックか (なければ `false`)。改行ごとに呼ぶが、次の空白でない
/// 要素で止まるので、並び全体でも要素の数に比例する時間で済む。
fn next_meaningful_is_block(children: &[CNode], from: usize) -> bool {
    children[from.min(children.len())..]
        .iter()
        .find(|child| !child.is_blank_text())
        .is_some_and(CNode::is_block)
}

fn serialize(node: &CNode, out: &mut String) {
    match node {
        CNode::Text(text) => out.push_str(&escape_html(text)),
        CNode::Element {
            name,
            attrs,
            children,
        } => {
            out.push('<');
            out.push_str(name);
            for (key, value) in attrs {
                out.push(' ');
                out.push_str(key);
                out.push_str("=\"");
                out.push_str(&escape_html(value));
                out.push('"');
            }
            out.push('>');
            if matches!(*name, "br" | "img" | "hr") {
                return;
            }
            for child in children {
                serialize(child, out);
            }
            out.push_str("</");
            out.push_str(name);
            out.push('>');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn tidy(html: &str) -> String {
        let base = Url::parse("https://example.com/news/1/").unwrap();
        clean_html(
            html,
            CleanOptions {
                base_url: Some(&base),
                newlines_to_br: false,
                tidy: true,
            },
        )
    }

    #[test]
    fn removes_scripts_comments_and_attributes() {
        assert_eq!(
            tidy(
                r#"<div class="x" style="color:red" onclick="evil()"><script>alert(1)</script><!-- c --><p id="a">本文<font color="red">強調</font></p><style>p{}</style></div>"#
            ),
            "<div><p>本文強調</p></div>"
        );
    }

    #[test]
    fn resolves_urls_and_lazy_images() {
        assert_eq!(
            tidy(
                r#"<p><a href="../2/">次</a> <a href="javascript:void(0)">x</a><img src="data:image/gif;base64,R0lGOD" data-lazy-src="/img/a.png" srcset="b.png 2x" width="300" height="auto"></p>"#
            ),
            r#"<p><a href="https://example.com/news/2/">次</a> x<img src="https://example.com/img/a.png" width="300"></p>"#
        );
        assert_eq!(
            tidy(r#"<img srcset="/s.png 1x, /l.png 2x">"#),
            r#"<img src="https://example.com/s.png">"#
        );
        // 署名付きの URL は問い合わせを外すと取れないので、そのまま残す。
        assert_eq!(
            tidy(r#"<img src="https://cdn.example.com/a.png?s=Ab-1_x&amp;t=1793926710">"#),
            r#"<img src="https://cdn.example.com/a.png?s=Ab-1_x&amp;t=1793926710">"#
        );
        assert_eq!(tidy(r#"<img alt="no src">"#), "");
    }

    #[test]
    fn collapses_breaks_and_removes_empty_elements() {
        assert_eq!(
            tidy(
                "<div><br><br>一行目<br><br><br><br>二行目<br><p><br></p><span> </span><p>段落</p><br></div>"
            ),
            "<div>一行目<br><br>二行目<p>段落</p></div>"
        );
        assert_eq!(
            tidy("<p>　</p><div><img src=\"/a.png\"></div>"),
            r#"<div><img src="https://example.com/a.png"></div>"#
        );
    }

    #[test]
    fn flattens_paragraphs_inside_table_cells() {
        assert_eq!(
            tidy("<table><tr><td><p>A</p><p>B</p></td><td colspan=\"2\">C</td></tr></table>"),
            r#"<table><tbody><tr><td>A<br>B</td><td colspan="2">C</td></tr></tbody></table>"#
        );
    }

    #[test]
    fn converts_newlines_when_asked() {
        let html = clean_html(
            "告知\n\n本文&amp;詳細\n<table><tr><td>a\nb</td></tr></table>",
            CleanOptions {
                base_url: None,
                newlines_to_br: true,
                tidy: true,
            },
        );
        assert_eq!(
            html,
            "告知<br><br>本文&amp;詳細<table><tbody><tr><td>a\nb</td></tr></tbody></table>"
        );
    }

    #[test]
    fn deep_nesting_is_flattened_instead_of_exhausting_the_stack() {
        // 1 万段の入れ子。上限で止めずに再帰すると、テストのスレッドのスタック (2 MiB) を使い切って
        // プロセスごと止まる。
        let depth = 10_000;
        let html = format!(
            "{}本文<script>x</script><b>強調</b>{}",
            "<div>".repeat(depth),
            "</div>".repeat(depth)
        );
        let cleaned = tidy(&html);
        assert_eq!(cleaned.matches("<div>").count(), MAX_DEPTH);
        assert_eq!(cleaned.matches("</div>").count(), MAX_DEPTH);
        let inner = format!(
            "{}本文強調{}",
            "<div>".repeat(MAX_DEPTH),
            "</div>".repeat(MAX_DEPTH)
        );
        assert_eq!(
            cleaned, inner,
            "上限より深い要素は文字だけにし、捨てる要素の中身は入れない"
        );
    }

    #[test]
    fn many_breaks_collapse_in_one_pass() {
        let html = format!(
            "<p>a{}b</p>{}<p>c</p>",
            "<br>".repeat(50_000),
            "<br> ".repeat(50_000)
        );
        assert_eq!(tidy(&html), "<p>a<br><br>b</p><p>c</p>");
    }

    #[test]
    fn untidy_mode_keeps_structure() {
        let html = clean_html(
            "<p><br></p><script>x</script><p>a</p>",
            CleanOptions {
                base_url: None,
                newlines_to_br: false,
                tidy: false,
            },
        );
        assert_eq!(html, "<p><br></p><p>a</p>");
    }

    #[test]
    fn finds_start_tags_of_html_elements() {
        for html in [
            "<p>本文</p>",
            "一行目<br>二行目",
            "一行目<BR/>二行目",
            "<div style=\"color:#333\">\n<p>本文</p>\n</div>",
            // 属性の値の中の `>` でタグは閉じない。
            "<img src=\"a.jpg\" alt=\"a > b\">",
            "<font color=\"red\">古い書き方</font>",
            // 中身ごと捨てる要素も HTML (整形で取り除く)。
            "<script>alert(1)</script>",
            // 知らない名前のタグが混じっていてもよい。
            "<custom-banner></custom-banner><p>本文</p>",
        ] {
            assert!(has_html_start_tag(html), "{html}");
        }
    }

    #[test]
    fn text_with_angle_brackets_is_not_html() {
        for text in [
            "",
            "改行だけの\nテキスト",
            "お知らせ<告知>\n本文",
            "a < b かつ c > d",
            "<3 好き",
            "Press <Enter> to start",
            // コメントの中のタグは数えない。
            "<!-- <p>下書き</p> -->本文",
            // 終了タグ・文書型宣言・文字参照だけ。
            "本文</p>",
            "<!DOCTYPE html>本文",
            "AT&amp;T",
            // `>` で閉じないタグは、タグにならない。
            "本文 <p",
        ] {
            assert!(!has_html_start_tag(text), "{text}");
        }
    }

    #[test]
    fn html_elements_cover_the_names_the_cleaner_handles() {
        assert!(
            HTML_ELEMENTS.windows(2).all(|pair| pair[0] < pair[1]),
            "二分探索で引くので、重ねずに昇順に並べる"
        );
        // 整形で出すタグ・外すタグ・捨てる要素を書いた本文は、どれも HTML とみなす。
        let handled = [
            "p", "div", "center", "main", "nav", "address", "details", "summary", "dl", "dd",
            "fieldset", "dt", "tfoot", "a", "b", "strong", "i", "em", "cite", "var", "u", "ins",
            "s", "del", "strike", "code", "kbd", "samp", "tt", "mark", "br", "img", "span", "font",
        ];
        for name in BLOCK_OUTPUT.iter().chain(DROP).chain(&handled) {
            assert!(is_html_element(name), "{name}");
        }
    }
}
