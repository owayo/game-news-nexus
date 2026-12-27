//! 取得定義に従って記事を取得する。
//!
//! `prepare (変数) → lists (一覧・ページ送り) → 候補の統合と選別 → detail (詳細) → body (整形)`
//! の順に進む。保存はしない。結果と診断を返し、保存は呼び出し側 (ストア) が行う。

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context as _, Result, anyhow, bail};
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use futures::StreamExt as _;
use gnn_core::entry::list_signature;
use gnn_core::source::{
    BindSpec, BodyFormat, BodySpec, DEFAULT_DETAIL_URL, DetailSpec, DocumentKind, FeedContent,
    HttpMethod, ItemField, JsonBody, JsonFields, ListSpec, MAX_PAGES, PagesSpec, Placeholder,
    PrepareStep, RequestSpec, SourceConfig, TemplatePart, UrlIdentity, template_parts,
};
use gnn_core::store::KnownItem;
use gnn_core::text::{decode_entities, escape_html, html_to_text};
use gnn_core::{EntryDraft, ImageIdentity, Published, RunStatus, Secrets};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::Value;
use url::Url;

use crate::clean::{CleanOptions, clean_html, has_html_start_tag};
use crate::dates::{self, DateContext};
use crate::html::{
    CompiledFields, CompiledValue, body_inner_html, collapse_whitespace, remove_elements, selector,
};
use crate::http::{Fetched, HttpFetcher, NetworkPolicy};
use crate::json::{eval, matches, pointer, scalar_to_string};
use crate::template::{Escape, ItemValues, Scope, has_secret, needs_json, render};

/// 1 回に読む記事の上限の既定値。
pub const DEFAULT_MAX_ITEMS: usize = 100;
/// 同じソースで同時に取得する詳細ページの数。
const DETAIL_CONCURRENCY: usize = 3;

/// 取得の入力。
pub struct RunInput<'a> {
    pub source: &'a SourceConfig,
    /// 保存済みの記事。外部 ID ごと。
    pub known: &'a HashMap<String, KnownItem>,
    /// これより古い記事は読まない (日)。0 は無制限。
    pub max_age_days: u32,
    pub now: DateTime<Utc>,
    /// 投稿からこの時間内の記事は、毎回詳細を取り直す (追記に追いつくため)。
    /// 投稿日時が分からない記事は、初めて見た時刻から数える。
    pub recheck: Duration,
    /// 投稿からの時間によらず、詳細を取り直す記事の外部 ID。どの記事を取り直すかは呼び出し側が
    /// 決める (アプリは予定の時間が近いメンテナンスの記事と、取得 URL で取れなかった本文の画像を持つ
    /// 記事を渡す)。取得する期間 (`max_age_days`) より古くても読む。一覧のページ送りも、これらの記事が
    /// 見つかるまでは取得済みの記事だけのページで止めない。一覧に見つからなければ、保存済みの値
    /// (`known` の URL・題名など) から詳細を取る (一覧そのものを置き換えるソースを除く)。
    pub recheck_ids: HashSet<String>,
    /// 記事数の上限を上書きする。テスト取得で使う。
    pub limit: Option<usize>,
    /// 取得先の制限。カタログのソースは [`NetworkPolicy::PublicOnly`] にする。
    pub network: NetworkPolicy,
    /// ヘッダの `{{secret:名前}}` を使えるか。カタログのソースでは使えない。
    pub allow_secrets: bool,
    /// 段ごとの記録を残す。テスト取得で使う。
    pub trace: bool,
}

/// 取得の結果。
#[derive(Debug, Clone)]
pub struct RunOutput {
    pub drafts: Vec<EntryDraft>,
    /// 一覧で見つけた記事の数 (重複を除く)。
    pub listed: usize,
    /// 一覧で見つけたすべての記事の ID。上限や期間で読まなかった分も含む。
    /// 一覧そのものを置き換えるソースで、一覧に残っている記事を消さないために使う。
    pub listed_ids: Vec<String>,
    pub status: RunStatus,
    pub message: Option<String>,
    /// 一部の一覧・ページ・記事の失敗など。
    pub warnings: Vec<String>,
    /// 段ごとの記録。[`RunInput::trace`] のときだけ。
    pub trace: Vec<TraceStep>,
    /// 詳細を取り直す記事 ([`RunInput::recheck_ids`]) のうち、詳細を取れなかったもの (外部 ID ごと)。
    pub recheck_misses: HashMap<String, RecheckMiss>,
}

/// 詳細を取り直す記事の詳細を取れなかった理由。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecheckMiss {
    /// 一覧になく、保存済みの値からも詳細を取れない (一覧を置き換えるソースでは、一覧にない記事は取らない)。
    NotFound,
    /// 詳細が 404・410 だった (記事が消えた)。
    Gone,
    /// 詳細、または詳細の取得に必要な一覧を取れなかった (通信の失敗・5xx・429 など)。
    Failed,
}

impl RecheckMiss {
    fn of(err: &anyhow::Error) -> Self {
        match crate::http::http_status(err) {
            Some(404 | 410) => RecheckMiss::Gone,
            _ => RecheckMiss::Failed,
        }
    }
}

impl RunOutput {
    /// 一覧から取れなかった (取得そのものの失敗)。
    pub fn failed(err: anyhow::Error, trace: Vec<TraceStep>) -> Self {
        Self {
            drafts: Vec::new(),
            listed: 0,
            listed_ids: Vec::new(),
            status: RunStatus::Failed,
            message: Some(format!("{err:#}")),
            warnings: Vec::new(),
            trace,
            recheck_misses: HashMap::new(),
        }
    }
}

/// 処理の段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Prepare,
    List,
    Merge,
    Detail,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Prepare => "事前の取得",
            Stage::List => "一覧",
            Stage::Merge => "まとめ",
            Stage::Detail => "詳細",
        }
    }
}

/// 段ごとの記録。テスト取得で、どこで何が起きたかを見せる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceStep {
    pub stage: Stage,
    pub title: String,
    pub detail: String,
    pub ok: bool,
}

#[derive(Default)]
struct Trace {
    enabled: bool,
    steps: Vec<TraceStep>,
}

impl Trace {
    fn push(
        &mut self,
        stage: Stage,
        title: impl Into<String>,
        detail: impl Into<String>,
        ok: bool,
    ) {
        if self.enabled {
            self.steps.push(TraceStep {
                stage,
                title: title.into(),
                detail: detail.into(),
                ok,
            });
        }
    }
}

/// 一覧から読んだ 1 件。
#[derive(Debug, Default)]
struct ListItem {
    id: Option<String>,
    title: Option<String>,
    url: Option<String>,
    published_raw: Option<String>,
    published: Option<Published>,
    body: Option<String>,
    image: Option<String>,
    note: Option<String>,
    json: Option<Value>,
}

impl ListItem {
    /// ページ送りと候補の統合で同じ記事 URL を使うため、一覧を読み出したときに一度だけ解決する。
    fn resolve_links(&mut self, base: &Url) {
        self.url = self.url.as_deref().and_then(|url| resolve(url, base));
        self.image = self
            .image
            .as_deref()
            .and_then(|image| resolve(&decode_entities(image), base));
    }

    /// 保存済みの記事の値から作る。一覧に見つからなかった、詳細を取り直す記事に使う。
    fn from_known(external_id: &str, known: &KnownItem) -> Self {
        Self {
            id: Some(external_id.to_string()),
            title: Some(known.title.clone()),
            url: known.url.clone(),
            published: known.published,
            image: known.image_url.clone(),
            note: known.note.clone(),
            ..Self::default()
        }
    }
}

/// 1 ページ分の一覧。
struct Page {
    items: Vec<ListItem>,
    /// 絞り込む前の件数。ページの終わりの判断に使う
    /// (条件で全件を除いたページでも、次のページに記事があることがある)。
    raw: usize,
    /// 次のページの URL (`next_link`) かカーソル (`cursor`)。
    next: Option<String>,
}

/// 詳細ページから読んだ値。
#[derive(Debug, Default)]
struct DetailValues {
    title: Option<String>,
    url: Option<String>,
    published: Option<Published>,
    body: Option<String>,
    image: Option<String>,
    note: Option<String>,
    base: Option<Url>,
}

/// 組み立てたリクエスト。
struct Request {
    method: HttpMethod,
    url: Url,
    headers: BTreeMap<String, String>,
    body: Option<String>,
    /// 秘密の値 (`{{secret:名前}}`) を入れたヘッダの名前。取得の定義に書かれていないホストへは送らない。
    secret_headers: Vec<String>,
}

/// 解釈済みの本文の整え方。
struct CompiledBody<'a> {
    spec: &'a BodySpec,
    replace: Vec<(Regex, String)>,
    remove: Vec<Selector>,
    base_url: Option<Url>,
}

impl<'a> CompiledBody<'a> {
    fn compile(spec: &'a BodySpec) -> Result<Self> {
        Ok(Self {
            spec,
            replace: spec
                .replace
                .iter()
                .map(|rule| {
                    Regex::new(&rule.pattern)
                        .map(|regex| (regex, rule.with.clone()))
                        .with_context(|| {
                            format!("置換の正規表現 `{}` が誤っています", rule.pattern)
                        })
                })
                .collect::<Result<_>>()?,
            remove: spec
                .remove
                .iter()
                .map(|text| selector(text))
                .collect::<Result<_>>()?,
            base_url: spec
                .base_url
                .as_deref()
                .and_then(|url| Url::parse(url).ok()),
        })
    }

    /// 形式を決める → テキストなら逃がす → 置換 → 画像を先頭に → 要素を除く → 安全な HTML にして整える。
    ///
    /// `auto` は記事ごとに、置換の前の本文に HTML の要素の開始タグがあるかで決める (置換で入れたタグで
    /// 形式を変えないため)。テキストと決めたら `text` と同じに、HTML と決めたら `html` と同じに扱う。
    fn finish(&self, raw: Option<String>, image: Option<&str>, base: &Url) -> String {
        let mut body = raw.unwrap_or_default();
        let text = match self.spec.format {
            BodyFormat::Html => false,
            BodyFormat::Text => true,
            BodyFormat::Auto => !has_html_start_tag(&body),
        };
        if text {
            body = escape_html(&body);
        }
        for (regex, with) in &self.replace {
            body = regex.replace_all(&body, with.as_str()).into_owned();
        }
        if self.spec.image_in_body
            && let Some(image) = image
        {
            body = format!("<p><img src=\"{}\"></p>{body}", escape_html(image));
        }
        body = remove_elements(&body, &self.remove);
        clean_html(
            &body,
            CleanOptions {
                base_url: Some(self.base_url.as_ref().unwrap_or(base)),
                newlines_to_br: self.spec.newlines_to_br || text,
                tidy: self.spec.tidy,
            },
        )
    }
}

/// 取得エンジン。
#[derive(Clone)]
pub struct Engine {
    http: HttpFetcher,
}

impl Engine {
    pub fn new(http: HttpFetcher) -> Self {
        Self { http }
    }

    pub fn http(&self) -> &HttpFetcher {
        &self.http
    }

    /// Cookie を共有しない新しいエンジン。1 つのソースの取得ごとに使う
    /// ([`HttpFetcher::isolated`])。
    pub fn isolated(&self) -> Result<Self> {
        Ok(Self {
            http: self.http.isolated()?,
        })
    }

    /// 1 つのソースを取得する。失敗も結果として返す。
    pub async fn run(&self, input: RunInput<'_>) -> RunOutput {
        let mut trace = Trace {
            enabled: input.trace,
            steps: Vec::new(),
        };
        match self.run_inner(&input, &mut trace).await {
            Ok(mut output) => {
                output.trace = trace.steps;
                output
            }
            Err(err) => RunOutput::failed(err, trace.steps),
        }
    }

    async fn run_inner(&self, input: &RunInput<'_>, trace: &mut Trace) -> Result<RunOutput> {
        let source = input.source;
        let tz: Tz = source
            .timezone
            .as_deref()
            .map(|tz| {
                tz.parse()
                    .map_err(|_| anyhow!("タイムゾーン `{tz}` を解釈できません"))
            })
            .transpose()?
            .unwrap_or(chrono_tz::Asia::Tokyo);
        let ctx = DateContext { tz, now: input.now };
        let body = CompiledBody::compile(&source.body)?;
        let signing = Signing::of(source);
        // 日時の範囲を超えるほど長い期間 (検査で断るが、手元の購読の上書きでも書ける) は、期間で絞らない。
        let cutoff = (input.max_age_days > 0)
            .then(|| {
                input
                    .now
                    .checked_sub_signed(Duration::days(input.max_age_days.into()))
            })
            .flatten();

        // 1. 事前の取得で変数を作る。どれかが失敗すれば続けられない。
        let mut vars: BTreeMap<String, String> = BTreeMap::new();
        for (index, step) in source.prepare.iter().enumerate() {
            let title = format!("{} 番目", index + 1);
            match self.prepare(step, &vars, input).await {
                Ok((url, bound)) => {
                    let values: Vec<String> = bound
                        .iter()
                        .map(|(name, value)| format!("{name} = {value}"))
                        .collect();
                    trace.push(
                        Stage::Prepare,
                        title,
                        format!("{url} → {}", values.join(", ")),
                        true,
                    );
                    vars.extend(bound);
                }
                Err(err) => {
                    trace.push(Stage::Prepare, title, format!("{err:#}"), false);
                    return Err(err.context(format!("事前の取得 ({} 番目)", index + 1)));
                }
            }
        }

        // 2. 一覧を宣言順に読む。一部の一覧が失敗しても、ほかの一覧の記事は取り込む。
        let mut warnings = Vec::new();
        let mut list_errors = Vec::new();
        let mut items: Vec<(ListItem, Url)> = Vec::new();
        for (index, list) in source.lists.iter().enumerate() {
            match self
                .read_list(list, index, &vars, ctx, input, cutoff, trace)
                .await
            {
                Ok((list_items, list_warnings)) => {
                    items.extend(list_items);
                    warnings.extend(list_warnings);
                }
                Err(err) => {
                    trace.push(Stage::List, list.label(index), format!("{err:#}"), false);
                    list_errors.push(format!("{}: {err:#}", list.label(index)));
                }
            }
        }
        if !list_errors.is_empty() && list_errors.len() == source.lists.len() {
            bail!("{}", list_errors.join(" / "));
        }
        warnings.extend(list_errors);

        // 3. 記事を見分けて重複を除き、一覧にない取り直す記事を補ってから、今回読む記事を選ぶ。
        let Merged {
            candidates,
            listed_ids,
            total,
            unidentified,
            mut recheck_misses,
        } = merge_candidates(items, input, warnings.is_empty())?;
        if unidentified > 0 {
            warnings.push(format!(
                "一覧の {unidentified} 件から ID・URL・タイトルを読めませんでした"
            ));
        }
        let listed = listed_ids.len();
        let revisits = candidates
            .iter()
            .filter(|candidate| candidate.revisit)
            .count();
        if revisits > 0 {
            trace.push(
                Stage::Merge,
                "一覧にない取り直す記事",
                format!("{revisits} 件は保存済みの値から詳細を取る"),
                true,
            );
        }
        let candidates = select_candidates(candidates, input, cutoff, &signing);
        trace.push(
            Stage::Merge,
            "記事の候補",
            format!(
                "{total} 件から重複を除いて {listed} 件、期間と上限で {} 件を読む",
                candidates.len()
            ),
            true,
        );

        // 4. 必要なら詳細を取り、本文を整える。
        let detail_fields = match &source.detail {
            Some(DetailSpec::Html(detail)) => Some(CompiledFields::compile(&detail.fields, &vars)?),
            _ => None,
        };
        // 先頭の応答を待つあいだも、空いた枠で次の詳細を取る。記事と警告は一覧の順に戻し、
        // 失敗したときも取り直しの理由を元の記事の ID に対応させる。
        let mut results: Vec<_> = futures::stream::iter(candidates.into_iter().enumerate())
            .map(|(index, candidate)| {
                let Candidate {
                    external_id,
                    item,
                    base,
                    revisit,
                } = candidate;
                let vars = &vars;
                let body = &body;
                let signing = &signing;
                let detail_fields = detail_fields.as_ref();
                async move {
                    let result = self
                        .build_draft(
                            input,
                            ctx,
                            external_id.clone(),
                            item,
                            base.as_ref(),
                            vars,
                            body,
                            detail_fields,
                            cutoff,
                            signing,
                            revisit,
                        )
                        .await;
                    (index, external_id, revisit, result)
                }
            })
            .buffer_unordered(DETAIL_CONCURRENCY)
            .collect()
            .await;
        results.sort_unstable_by_key(|(index, ..)| *index);

        let mut drafts = Vec::new();
        let mut fetched_details = 0;
        let mut detail_failures = 0;
        for (_, external_id, revisit, result) in results {
            match result {
                Ok((draft, fetched)) => {
                    fetched_details += usize::from(fetched);
                    drafts.extend(draft);
                }
                Err(err) => {
                    if input.recheck_ids.contains(&external_id) {
                        recheck_misses.insert(external_id, RecheckMiss::of(&err));
                    }
                    if revisit {
                        // 一覧にない記事の詳細は、消えていることがある。ソースの失敗にはしない。
                        trace.push(Stage::Detail, "一覧にない記事", format!("{err:#}"), false);
                        tracing::debug!(source = %source.id, "一覧にない記事の詳細を取れません: {err:#}");
                    } else {
                        detail_failures += 1;
                        warnings.push(format!("{err:#}"));
                    }
                }
            }
        }
        if source.detail.is_some() {
            trace.push(
                Stage::Detail,
                "詳細ページ",
                format!(
                    "{fetched_details} 件を取得、{} 件は保存済みの値を使用{}",
                    drafts.len().saturating_sub(fetched_details),
                    if detail_failures > 0 {
                        format!("、{detail_failures} 件は失敗")
                    } else {
                        String::new()
                    }
                ),
                detail_failures == 0,
            );
        }

        let status = if warnings.is_empty() {
            RunStatus::Ok
        } else {
            RunStatus::Partial
        };
        let message = (!warnings.is_empty()).then(|| match warnings.len() {
            1 => warnings[0].clone(),
            count => format!("{count} 件の問題があります: {}", warnings[0]),
        });
        Ok(RunOutput {
            drafts,
            listed,
            listed_ids,
            status,
            message,
            warnings,
            trace: Vec::new(),
            recheck_misses,
        })
    }

    /// 事前の取得。取り出した値を返す。
    async fn prepare(
        &self,
        step: &PrepareStep,
        vars: &BTreeMap<String, String>,
        input: &RunInput<'_>,
    ) -> Result<(String, Vec<(String, String)>)> {
        let scope = Scope {
            vars: Some(vars),
            secrets: self.secrets(input),
            ..Scope::default()
        };
        let request = build_request(&step.request, &scope, None)?;
        let url = request.url.to_string();
        let fetched = self.send(input, request).await?;
        let text = fetched.text(step.request.encoding.as_deref());
        let mut bound = Vec::new();
        for (name, value) in &step.bind {
            let spec = value.spec(step.kind);
            let extracted = extract_bind(step.kind, &text, &spec)
                .with_context(|| format!("変数 `{name}` を取り出せません"))?;
            bound.push((name.clone(), extracted));
        }
        Ok((url, bound))
    }

    /// 1 つの一覧を、ページ送りを含めて読む。記事と、その記事を読んだページの URL を返す。
    /// 最初のページの失敗は一覧の失敗、2 ページ目以降の失敗は警告にしてそこで止める。
    #[allow(clippy::too_many_arguments)]
    async fn read_list(
        &self,
        list: &ListSpec,
        index: usize,
        vars: &BTreeMap<String, String>,
        ctx: DateContext,
        input: &RunInput<'_>,
        cutoff: Option<DateTime<Utc>>,
        trace: &mut Trace,
    ) -> Result<(Vec<(ListItem, Url)>, Vec<String>)> {
        let label = list.label(index);
        let pages = list.pages();
        let keep_json = input
            .source
            .detail
            .as_ref()
            .is_some_and(detail_needs_list_json);
        let max_pages = pages.map_or(1, |pages| pages.max_pages().clamp(1, MAX_PAGES));
        let html_fields = match list {
            ListSpec::Html(list) => Some(CompiledFields::compile(&list.fields, vars)?),
            _ => None,
        };
        let mut items = Vec::new();
        let mut warnings = Vec::new();
        let mut seen_requests = HashSet::new();
        // 取り直す記事のうち、まだこの一覧で見つけていないもの。
        let mut unseen_rechecks: HashSet<&str> =
            input.recheck_ids.iter().map(String::as_str).collect();
        let mut next: Option<String> = None;
        for page_index in 0..max_pages {
            let first = page_index == 0;
            let secrets = self.secrets(input);
            let request = match self.page_request(list, page_index, next.as_deref(), vars, secrets)
            {
                Ok(request) => request,
                Err(err) if first => return Err(err),
                Err(err) => {
                    warnings.push(format!("{label} の {} ページ目: {err:#}", page_index + 1));
                    break;
                }
            };
            if !seen_requests.insert(request.url.to_string()) {
                break;
            }
            let page_title = if max_pages > 1 {
                format!("{label} {} ページ目", page_index + 1)
            } else {
                label.clone()
            };
            let url = request.url.to_string();
            let fetched = match self.send(input, request).await {
                Ok(fetched) => fetched,
                Err(err) if first => return Err(err),
                Err(err) => {
                    trace.push(Stage::List, page_title, format!("{url}: {err:#}"), false);
                    warnings.push(format!("{label} の {} ページ目: {err:#}", page_index + 1));
                    break;
                }
            };
            let base = fetched.url.clone();
            let mut page = match read_page(
                list,
                fetched,
                first,
                vars,
                html_fields.as_ref(),
                ctx,
                keep_json,
            ) {
                Ok(page) => page,
                Err(err) if first => return Err(err),
                // 2 ページ目以降を読めなければ、一部の失敗として止める。正常な終わりとみなすと、
                // 新作・近日リリースでは残りのページの記事を一覧から消してしまう。
                Err(err) => {
                    trace.push(Stage::List, page_title, format!("{url}: {err:#}"), false);
                    warnings.push(format!(
                        "{label} の {} ページ目を読めません: {err:#}",
                        page_index + 1
                    ));
                    break;
                }
            };
            let count = page.items.len();
            let raw = page.raw;
            // お知らせでは、このページの記事がすべて取得済みか古ければ、先は読まない。
            // 条件で全件を除いたページは、次のページに記事があるかもしれないので続ける。
            // 取り直す記事がまだ見つかっていなければ、取得済みの記事だけのページでも続ける
            // (古い記事だけのページなら、その先にもないので止める)。
            let mut all_old = true;
            let mut all_known_or_old = true;
            for item in &mut page.items {
                item.resolve_links(&base);
                let id = external_id(item);
                if let Some(id) = id {
                    unseen_rechecks.remove(id);
                }
                if !is_too_old(item.published, cutoff) {
                    all_old = false;
                    all_known_or_old &= id.is_some_and(|id| input.known.contains_key(id));
                }
            }
            let nothing_new =
                count > 0 && all_known_or_old && (all_old || unseen_rechecks.is_empty());
            trace.push(Stage::List, page_title, format!("{url} → {count} 件"), true);
            items.extend(page.items.into_iter().map(|item| (item, base.clone())));
            next = page.next.and_then(|next| match pages {
                // http(s) に解決できない次のページ (`javascript:void(0)` など) は、次のページなしとして
                // 止める (生の値で取りに行くと、2 ページ目が必ず失敗して毎回「一部失敗」になる)。
                Some(PagesSpec::NextLink(_)) => resolve(&next, &base),
                _ => Some(next),
            });
            let has_next = match pages {
                None => false,
                Some(PagesSpec::Page(_)) => true,
                Some(PagesSpec::NextLink(_) | PagesSpec::Cursor(_)) => next.is_some(),
            };
            if raw == 0 || nothing_new || !has_next {
                break;
            }
        }
        Ok((items, warnings))
    }

    /// 一覧の `page_index` ページ目のリクエスト。`next` は前のページで見つけた
    /// 次のページの URL かカーソル。
    fn page_request(
        &self,
        list: &ListSpec,
        page_index: u32,
        next: Option<&str>,
        vars: &BTreeMap<String, String>,
        secrets: Option<&Secrets>,
    ) -> Result<Request> {
        let spec = list.request();
        match list.pages() {
            None => build_request(
                spec,
                &Scope {
                    vars: Some(vars),
                    secrets,
                    ..Scope::default()
                },
                None,
            ),
            Some(PagesSpec::Page(numbers)) => {
                let number = page_index
                    .checked_mul(numbers.step)
                    .and_then(|offset| offset.checked_add(numbers.start))
                    .context(
                        "ページ番号が大きすぎます (pages の start と step を小さくしてください)",
                    )?
                    .to_string();
                let scope = Scope {
                    vars: Some(vars),
                    page: Some(&number),
                    secrets,
                    ..Scope::default()
                };
                let param = numbers
                    .param
                    .as_deref()
                    .map(|param| (param, number.as_str()));
                build_request(spec, &scope, param)
            }
            Some(PagesSpec::NextLink(_)) => {
                let scope = Scope {
                    vars: Some(vars),
                    secrets,
                    ..Scope::default()
                };
                let mut request = build_request(spec, &scope, None)?;
                if page_index > 0 {
                    let next = next.context("次のページの URL がありません")?;
                    request.url = Url::parse(next)
                        .with_context(|| format!("次のページの URL `{next}` を解釈できません"))?;
                    // 次のページは GET で取る。
                    request.method = HttpMethod::Get;
                    request.body = None;
                }
                Ok(request)
            }
            Some(PagesSpec::Cursor(cursor)) => {
                let scope = Scope {
                    vars: Some(vars),
                    secrets,
                    ..Scope::default()
                };
                let param = match (page_index, next) {
                    (0, _) => None,
                    (_, Some(next)) => Some((cursor.param.as_str(), next)),
                    (_, None) => bail!("次のページのカーソルがありません"),
                };
                build_request(spec, &scope, param)
            }
        }
    }

    /// ヘッダの `{{secret:名前}}` に入れる値。秘密の値を使ってよい取得 (手元の定義) だけ。
    fn secrets(&self, input: &RunInput<'_>) -> Option<&Secrets> {
        input.allow_secrets.then(|| self.http.secrets())
    }

    async fn send(&self, input: &RunInput<'_>, request: Request) -> Result<Fetched> {
        // 秘密の値を入れたヘッダは、取得の定義に書かれたホストにだけ送る。詳細の `{{item.url}}`・
        // 次のページの URL は取得先の応答が決めるので、別のホストを指していることがある。
        if !request.secret_headers.is_empty() {
            let host = request.url.host_str().unwrap_or_default().to_lowercase();
            if !input.source.request_hosts().contains(&host) {
                bail!(
                    "秘密の値を入れたヘッダ ({}) は、取得の定義に書かれていないホスト ({host}) へは送りません",
                    request.secret_headers.join("・")
                );
            }
        }
        self.http
            .send(
                input.network,
                request.method,
                request.url.as_str(),
                &request.headers,
                request.body.as_deref(),
                !request.secret_headers.is_empty(),
            )
            .await
    }

    /// 記事を作る。詳細を取りに行ったかも返す。`revisit` は一覧に見つからなかった取り直す記事
    /// ([`ListItem::from_known`]) で、一覧の署名は保存済みのものを残す。
    #[allow(clippy::too_many_arguments)]
    async fn build_draft(
        &self,
        input: &RunInput<'_>,
        ctx: DateContext,
        external_id: String,
        item: ListItem,
        base: Option<&Url>,
        vars: &BTreeMap<String, String>,
        body: &CompiledBody<'_>,
        detail_fields: Option<&CompiledFields>,
        cutoff: Option<DateTime<Utc>>,
        signing: &Signing,
        revisit: bool,
    ) -> Result<(Option<EntryDraft>, bool)> {
        let source = input.source;
        let known = input.known.get(&external_id);
        let signature = match known {
            Some(known) if revisit => known.list_signature.clone(),
            _ => signing.item_signature(&item),
        };

        let detail = match &source.detail {
            Some(detail) => {
                let fresh = known.is_none_or(|known| {
                    needs_work(source, input, &external_id, &item, known, signing)
                });
                if !fresh {
                    // 一覧の値も設定も前回と同じなので、詳細は取り直さず保存済みの値を使う。
                    // 保存済みの値は詳細の値を一覧の値より優先して決めたものなので、
                    // ここで一覧の値に戻してはいけない。ただし画像が一覧の画像と同じ参照
                    // (`url_identity.images`) なら、一覧の今の URL を渡す (保存のときに参照に直り、
                    // 署名の新しい取得 URL が記録される)。
                    let known = known.expect("known");
                    let image_url = match (&known.image_url, &item.image) {
                        (Some(stored), Some(listed))
                            if signing.images.reference(listed).as_ref() == Some(stored) =>
                        {
                            Some(listed.clone())
                        }
                        _ => known.image_url.clone(),
                    };
                    return Ok((
                        Some(EntryDraft {
                            external_id,
                            title: known.title.clone(),
                            url: known.url.clone().or(item.url),
                            published: known.published,
                            body_html: None,
                            image_url,
                            note: known.note.clone(),
                            list_signature: signature,
                        }),
                        false,
                    ));
                }
                let label = item
                    .title
                    .clone()
                    .or_else(|| item.url.clone())
                    .unwrap_or_else(|| external_id.clone());
                Some(
                    self.fetch_detail(detail, detail_fields, &item, &external_id, vars, ctx, input)
                        .await
                        .with_context(|| format!("{label} の詳細"))?,
                )
            }
            None => None,
        };
        let fetched = detail.is_some();
        let detail = detail.unwrap_or_default();

        let published = detail.published.or(item.published);
        if is_too_old(published, cutoff) && !input.recheck_ids.contains(&external_id) {
            return Ok((None, fetched));
        }
        let Some(title) = detail
            .title
            .or(item.title)
            .map(|title| clean_title(&title))
            .filter(|title| !title.is_empty())
        else {
            bail!(
                "{} のタイトルが見つかりません",
                item.url.as_deref().unwrap_or(&external_id)
            );
        };
        let detail_base = detail
            .base
            .as_ref()
            .or(base)
            .context("相対 URL の基準がありません")?;
        let url = detail
            .url
            .as_deref()
            .and_then(|url| resolve(url, detail_base))
            .or(item.url);
        let image = detail
            .image
            .as_deref()
            .and_then(|image| resolve(&decode_entities(image), detail_base))
            .or(item.image);
        let note = detail
            .note
            .or(item.note)
            .map(|note| collapse_whitespace(&note));
        // 詳細で題名や画像だけを補ったときは、本文の相対 URL は一覧を基準にする。
        let (raw, body_base) = match detail.body {
            Some(raw) => (Some(raw), detail_base),
            None => (item.body, base.unwrap_or(detail_base)),
        };
        // 一覧にしか本文がない記事を一覧外から取り直したときなど、詳細の取得に
        // 成功しても本文を確認できたとは限らない。明示された空文字は更新する。
        let body_html = if raw.is_none() && fetched && known.is_some() {
            None
        } else {
            Some(body.finish(raw, image.as_deref(), body_base))
        };

        Ok((
            Some(EntryDraft {
                external_id,
                title,
                url,
                published,
                body_html,
                image_url: image,
                note,
                list_signature: signature,
            }),
            fetched,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_detail(
        &self,
        detail: &DetailSpec,
        html_fields: Option<&CompiledFields>,
        item: &ListItem,
        external_id: &str,
        vars: &BTreeMap<String, String>,
        ctx: DateContext,
        input: &RunInput<'_>,
    ) -> Result<DetailValues> {
        let values = ItemValues {
            id: item.id.clone().or_else(|| Some(external_id.to_string())),
            url: item.url.clone(),
            title: item.title.clone(),
        };
        let scope = Scope {
            vars: Some(vars),
            item: Some(&values),
            json: item.json.as_ref(),
            secrets: self.secrets(input),
            ..Scope::default()
        };
        let default_request = RequestSpec::get(DEFAULT_DETAIL_URL);
        let spec = detail.request().unwrap_or(&default_request);
        let request = build_request(spec, &scope, None)?;
        let fetched = self.send(input, request).await?;
        let text = fetched.text(spec.encoding.as_deref());

        let mut values = match detail {
            DetailSpec::Html(_) => {
                let fields = html_fields.context("詳細の項目を解釈できません")?;
                let document = Html::parse_document(&text);
                let root = document.root_element();
                let pick = |value: &Option<CompiledValue>| {
                    value.as_ref().and_then(|value| value.extract(root))
                };
                DetailValues {
                    title: pick(&fields.title),
                    url: pick(&fields.url),
                    published: pick(&fields.published).and_then(|raw| dates::parse(&raw, ctx)),
                    body: Some(match &fields.body {
                        // 本文のセレクタを書いたのに合わないときは、この記事の誤りにする。空文字にすると
                        // 保存済みの本文を消し、記事の版が上がって予定の読み取りもやり直しになる。
                        Some(body) => body
                            .extract(root)
                            .context("詳細の本文の要素が見つかりません")?,
                        None => body_inner_html(&document),
                    }),
                    image: pick(&fields.image),
                    note: pick(&fields.note),
                    base: None,
                }
            }
            DetailSpec::Json(detail) => {
                let json = parse_json(&text).context("詳細の応答が JSON ではありません")?;
                detail_from_json(&json, &detail.fields, ctx, vars)?
            }
            DetailSpec::HtmlJson(detail) => {
                let json = embedded_json(&text, &detail.selector, detail.attr.as_deref())?;
                let target = pointer(&json, &detail.item)
                    .with_context(|| format!("詳細の JSON に `{}` がありません", detail.item))?;
                detail_from_json(target, &detail.fields, ctx, vars)?
            }
        };
        values.base = Some(fetched.url);
        Ok(values)
    }
}

fn detail_templates(request: &RequestSpec) -> impl Iterator<Item = &str> {
    std::iter::once(request.url.as_str())
        .chain(request.query.values().map(String::as_str))
        .chain(request.headers.values().map(String::as_str))
        .chain(request.body.as_deref())
}

/// 詳細のリクエストに、一覧の JSON の差し込み (`{{/pointer}}`) があるか。
fn detail_needs_list_json(detail: &DetailSpec) -> bool {
    detail
        .request()
        .is_some_and(|request| detail_templates(request).any(needs_json))
}

/// 保存済みの記事 URL がなくても、ID で詳細を指定できるか。一覧の JSON の要否は別に確かめる。
fn detail_uses_id_without_url(request: &RequestSpec) -> bool {
    let mut uses_id = false;
    for template in detail_templates(request) {
        let Ok(parts) = template_parts(template) else {
            return false;
        };
        for part in parts {
            match part {
                TemplatePart::Placeholder(Placeholder::Item(ItemField::Url)) => return false,
                TemplatePart::Placeholder(Placeholder::Item(ItemField::Id)) => uses_id = true,
                _ => {}
            }
        }
    }
    uses_id
}

/// 一覧の値から署名を作る材料。
struct Signing {
    /// 読み方と整形の設定の指紋。
    fingerprint: String,
    /// 画像の同一性 (`url_identity.images`)。
    images: ImageIdentity,
}

impl Signing {
    fn of(source: &SourceConfig) -> Self {
        Self {
            fingerprint: config_fingerprint(source),
            images: ImageIdentity::of(source),
        }
    }

    /// 一覧の値から決まる署名。設定の指紋も含め、読み方や整形を変えたら取り直す。画像は
    /// 宣言に合えば参照で入れる (署名や期限の問い合わせが変わっても、同じ画像なら同じ署名)。
    fn item_signature(&self, item: &ListItem) -> String {
        let image = item
            .image
            .as_deref()
            .map(|image| self.images.identify(image));
        list_signature(&[
            item.title.as_deref(),
            item.url.as_deref(),
            item.published_raw.as_deref(),
            image.as_deref(),
            item.note.as_deref(),
            Some(&self.fingerprint),
        ])
    }
}

/// 保存済みの記事を、取り直す (または更新する) 必要があるか。
fn needs_work(
    source: &SourceConfig,
    input: &RunInput<'_>,
    external_id: &str,
    item: &ListItem,
    known: &KnownItem,
    signing: &Signing,
) -> bool {
    if known.list_signature != signing.item_signature(item) {
        return true;
    }
    if source.detail.is_none() {
        return false;
    }
    if !known.has_body || input.recheck_ids.contains(external_id) {
        return true;
    }
    let reference = item
        .published
        .or(known.published)
        .map_or(known.first_seen_at, |published| published.at);
    input.now - reference < input.recheck
}

/// 一覧を統合したあとの記事の候補。
struct Candidate {
    external_id: String,
    item: ListItem,
    /// 記事を読んだページの URL (相対 URL の基準)。一覧外で記事 URL もなければ詳細の取得先を使う。
    base: Option<Url>,
    /// 一覧に見つからず、保存済みの値から補った取り直す記事 ([`ListItem::from_known`])。
    revisit: bool,
}

/// 一覧を統合した結果 ([`merge_candidates`])。
struct Merged {
    /// 一覧の記事 (重複を除いて一覧の宣言順) のあとに、一覧にない取り直す記事 (外部 ID の順)。
    candidates: Vec<Candidate>,
    /// 一覧で見つけた記事の ID (重複を除く)。一覧にない取り直す記事は含まない。
    listed_ids: Vec<String>,
    /// 一覧の記事の数 (重複を含む)。
    total: usize,
    /// ID・URL・タイトルのどれも読めなかった一覧の記事の数。
    unidentified: usize,
    /// 一覧になく、保存済みの値からも詳細を取れない取り直す記事。
    recheck_misses: HashMap<String, RecheckMiss>,
}

/// 一覧を読んだときに URL を解決した記事を見分け、重複を除く (同じ記事は先の一覧の値を使う)。
/// 一覧に記事があるのにどれも見分けられなければ、ページの構造が変わったとみなして誤りにする。
///
/// 取り直す記事 (`recheck_ids`) のうち一覧に見つからなかったもの (ページ送りの外・一覧から外れた記事) は、
/// 保存済みの値 (URL・題名など) から詳細を取る候補にする。一覧そのものを置き換えるソース (詳細のない
/// ソース) では補わない (一覧にない記事を残してしまうため)。詳細を取れなくても (消えた記事など)、ソースの
/// 失敗には数えない。
fn merge_candidates(
    items: Vec<(ListItem, Url)>,
    input: &RunInput<'_>,
    lists_complete: bool,
) -> Result<Merged> {
    let total = items.len();
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut unidentified = 0;
    for (item, base) in items {
        let Some(external_id) = external_id(&item) else {
            unidentified += 1;
            continue;
        };
        if !seen.insert(external_id.to_owned()) {
            continue;
        }
        candidates.push(Candidate {
            external_id: external_id.to_owned(),
            item,
            base: Some(base),
            revisit: false,
        });
    }
    if total > 0 && candidates.is_empty() {
        bail!(
            "一覧の {total} 件のどれからも ID・URL・タイトルを読めません (ページの構造が変わった可能性があります)"
        );
    }
    let listed_ids: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.external_id.clone())
        .collect();

    // 詳細のリクエストが一覧の JSON を参照していると、一覧にない記事 (`ListItem::from_known`) では
    // 必ず組み立てに失敗するので、保存済みの値からは取り直さない。
    let revisit = input
        .source
        .detail
        .as_ref()
        .filter(|detail| !detail_needs_list_json(detail));
    let by_id = revisit
        .and_then(DetailSpec::request)
        .is_some_and(detail_uses_id_without_url);
    let mut recheck_misses = HashMap::new();
    let mut unseen: Vec<&String> = input
        .recheck_ids
        .iter()
        .filter(|id| !seen.contains(id.as_str()))
        .collect();
    unseen.sort();
    for external_id in unseen {
        let stored = input
            .known
            .get(external_id)
            .filter(|_| revisit.is_some())
            .and_then(|known| {
                let base = match known.url.as_deref() {
                    Some(url) => Some(Url::parse(url).ok()?),
                    None if by_id => None,
                    None => return None,
                };
                Some((known, base))
            });
        let Some((known, base)) = stored else {
            // 読めなかった一覧やページに、詳細の取得に必要な値があるかもしれない。
            // 保存済みの値で詳細を取り直せる記事は、その取得結果で判定する。
            let reason = if lists_complete {
                RecheckMiss::NotFound
            } else {
                RecheckMiss::Failed
            };
            recheck_misses.insert(external_id.clone(), reason);
            continue;
        };
        candidates.push(Candidate {
            external_id: external_id.clone(),
            item: ListItem::from_known(external_id, known),
            base,
            revisit: true,
        });
    }
    Ok(Merged {
        candidates,
        listed_ids,
        total,
        unidentified,
        recheck_misses,
    })
}

/// 今回読む候補を、取得する期間 (`cutoff`) と記事数の上限で選ぶ。候補の順は変えない。
///
/// 上限は新しい・変わった記事だけで数える。保存済みの値を使うだけの記事で枠を使うと、後の一覧の新着が
/// いつまでも取り込めなくなるため。呼び出し側が指示した取り直す記事 (`recheck_ids`) は、期間によらず読み、
/// 上限にも数えない (新着が上限を使い切ると、取り直せなくなるため)。テスト取得の上限 ([`RunInput::limit`])
/// では、取り直す記事 (期間によらず読む) も保存済みの値を使う記事も枠を使い、読む記事の数をそのまま絞る。
fn select_candidates(
    candidates: Vec<Candidate>,
    input: &RunInput<'_>,
    cutoff: Option<DateTime<Utc>>,
    signing: &Signing,
) -> Vec<Candidate> {
    let limit = input
        .limit
        .or(input.source.max_items)
        .unwrap_or(DEFAULT_MAX_ITEMS);
    let mut needing_work = 0;
    candidates
        .into_iter()
        .filter(|candidate| {
            input.recheck_ids.contains(&candidate.external_id)
                || !is_too_old(candidate.item.published, cutoff)
        })
        .filter(|candidate| {
            let external_id = &candidate.external_id;
            if input.limit.is_none() && input.recheck_ids.contains(external_id) {
                return true;
            }
            let reuse = input.limit.is_none()
                && input.known.get(external_id).is_some_and(|known| {
                    !needs_work(
                        input.source,
                        input,
                        external_id,
                        &candidate.item,
                        known,
                        signing,
                    )
                });
            if reuse {
                return true;
            }
            needing_work += 1;
            needing_work <= limit
        })
        .collect()
}

fn detail_from_json(
    json: &Value,
    fields: &JsonFields,
    ctx: DateContext,
    vars: &BTreeMap<String, String>,
) -> Result<DetailValues> {
    let mut item = read_json_item(json, fields, ctx, vars);
    if let Some(body) = &fields.body
        && item.body.is_none()
    {
        // 通常の項目では空文字を欠落とみなすが、本文のポインタが明示的に
        // 空文字を指すときは、保存済みの本文を空にする更新として扱う。
        match body {
            JsonBody::Value(expr)
                if !gnn_core::source::is_template(expr)
                    && pointer(json, expr).and_then(Value::as_str) == Some("") =>
            {
                item.body = Some(String::new());
            }
            _ => bail!("詳細の JSON から指定した本文を読み取れません"),
        }
    }
    Ok(DetailValues {
        title: item.title,
        url: item.url,
        published: item.published,
        body: item.body,
        image: item.image,
        note: item.note,
        base: None,
    })
}

/// 記事を見分ける値。ID → URL → タイトルの順。
fn external_id(item: &ListItem) -> Option<&str> {
    item.id
        .as_deref()
        .or(item.url.as_deref())
        .or(item.title.as_deref())
}

/// リクエストを組み立てる。`param` があれば問い合わせに足す (同じ名前があれば置き換える)。
///
/// 秘密の値 (`scope.secrets`) はヘッダの展開にだけ渡す。URL・問い合わせ・本文に書いた `{{secret:...}}` は
/// 誤りにする (取得先のサーバーのログなどに残さないため。検査でも断っている)。
fn build_request(
    spec: &RequestSpec,
    scope: &Scope<'_>,
    param: Option<(&str, &str)>,
) -> Result<Request> {
    let plain = Scope {
        secrets: None,
        ..*scope
    };
    let rendered = render(&spec.url, &plain, Escape::Url)?;
    let mut url =
        Url::parse(&rendered).with_context(|| format!("URL `{rendered}` を解釈できません"))?;
    let mut query: Vec<(String, String)> = Vec::new();
    for (name, value) in &spec.query {
        query.push((name.clone(), render(value, &plain, Escape::None)?));
    }
    if let Some((name, value)) = param {
        query.retain(|(existing, _)| existing != name);
        query.push((name.to_string(), value.to_string()));
    }
    if !query.is_empty() {
        let names: Vec<&str> = query.iter().map(|(name, _)| name.as_str()).collect();
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(name, _)| !names.contains(&name.as_ref()))
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        let mut pairs = url.query_pairs_mut();
        pairs.clear();
        for (name, value) in kept.iter().chain(query.iter()) {
            pairs.append_pair(name, value);
        }
        drop(pairs);
    }
    let mut headers = BTreeMap::new();
    let mut secret_headers = Vec::new();
    for (name, value) in &spec.headers {
        if has_secret(value) {
            secret_headers.push(name.clone());
        }
        let value =
            render(value, scope, Escape::None).with_context(|| format!("ヘッダ `{name}`"))?;
        headers.insert(name.clone(), value);
    }
    let body = spec
        .body
        .as_deref()
        .map(|body| render(body, &plain, Escape::None))
        .transpose()?;
    Ok(Request {
        method: spec.method,
        url,
        headers,
        body,
        secret_headers,
    })
}

/// 事前の取得の値を取り出す。
fn extract_bind(kind: DocumentKind, text: &str, spec: &BindSpec) -> Result<String> {
    let raw = match kind {
        DocumentKind::Json => {
            let json = parse_json(text).context("応答が JSON ではありません")?;
            let path = spec.pointer.as_deref().unwrap_or("");
            pointer(&json, path)
                .and_then(scalar_to_string)
                .with_context(|| format!("値が `{path}` にありません"))?
        }
        DocumentKind::Html => {
            let document = Html::parse_document(text);
            let css = spec.selector.as_deref().unwrap_or("");
            let element = document
                .select(&selector(css)?)
                .next()
                .with_context(|| format!("要素 `{css}` が見つかりません"))?;
            match &spec.attr {
                Some(attr) => element
                    .attr(attr)
                    .map(|value| value.trim().to_string())
                    .with_context(|| format!("要素 `{css}` に属性 `{attr}` がありません"))?,
                None => collapse_whitespace(&element.text().collect::<String>()),
            }
        }
        DocumentKind::Text => text.to_string(),
    };
    let value = match &spec.regex {
        Some(pattern) => Regex::new(pattern)
            .with_context(|| format!("正規表現 `{pattern}` が誤っています"))?
            .captures(&raw)
            .and_then(|captures| captures.get(1))
            .map(|found| found.as_str().trim().to_string())
            .with_context(|| format!("正規表現 `{pattern}` に合う部分がありません"))?,
        None => raw,
    };
    if value.is_empty() {
        bail!("値が空です");
    }
    Ok(value)
}

fn parse_json(text: &str) -> Result<Value> {
    Ok(serde_json::from_str(text.trim_start_matches('\u{feff}'))?)
}

/// HTML の要素に入った JSON を読む。
fn embedded_json(text: &str, css: &str, attr: Option<&str>) -> Result<Value> {
    let element_selector = selector(css)?;
    let document = Html::parse_document(text);
    let element = document
        .select(&element_selector)
        .next()
        .with_context(|| format!("JSON を持つ要素 `{css}` が見つかりません"))?;
    let raw = match attr {
        Some(attr) => element
            .attr(attr)
            .with_context(|| format!("要素 `{css}` に属性 `{attr}` がありません"))?
            .to_string(),
        None => element.text().collect(),
    };
    serde_json::from_str(raw.trim()).context("埋め込まれた値が JSON ではありません")
}

fn is_too_old(published: Option<Published>, cutoff: Option<DateTime<Utc>>) -> bool {
    matches!((published, cutoff), (Some(published), Some(cutoff)) if published.at < cutoff)
}

/// 記事や画像の URL を絶対 URL にする。http と https 以外は捨てる
/// (`ms-settings:` などで手元のアプリを起動されないように)。
fn resolve(raw: &str, base: &Url) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let url = base.join(raw).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

/// 読み方と整形の設定の指紋。設定を変えたら署名が変わるようにする。
///
/// 画像の同一性 (`url_identity`) は、書いたソースだけ含める (書いていないソースの指紋を、この項目を
/// 足す前と同じにして、詳細を取り直させないため)。決まりを変えたら詳細を取り直し、保存のときに
/// 本文の画像を今の決まりの参照に直す。
fn config_fingerprint(source: &SourceConfig) -> String {
    let base = (
        &source.prepare,
        &source.lists,
        &source.detail,
        &source.body,
        &source.timezone,
    );
    let parts = if source.url_identity == UrlIdentity::default() {
        serde_json::to_string(&base)
    } else {
        serde_json::to_string(&(base, &source.url_identity))
    }
    .unwrap_or_default();
    list_signature(&[Some(&parts)])
}

fn clean_title(title: &str) -> String {
    let text = if title.contains('<') {
        html_to_text(title)
    } else {
        decode_entities(title)
    };
    collapse_whitespace(&text)
}

/// 1 ページを読む。`first` なら一覧の要素が見つからないことを誤りにする。
fn read_page(
    list: &ListSpec,
    fetched: Fetched,
    first: bool,
    vars: &BTreeMap<String, String>,
    html_fields: Option<&CompiledFields>,
    ctx: DateContext,
    keep_json: bool,
) -> Result<Page> {
    // JSON や HTML を組み立てる前に、文字列化した応答の元のバイト列を解放する。
    let text = fetched.text(list.request().encoding.as_deref());
    drop(fetched);
    let json_next = |json: &Value| match list.pages() {
        Some(PagesSpec::NextLink(next)) => next
            .pointer
            .as_deref()
            .and_then(|path| pointer(json, path))
            .and_then(scalar_to_string),
        Some(PagesSpec::Cursor(cursor)) => {
            pointer(json, &cursor.pointer).and_then(scalar_to_string)
        }
        _ => None,
    };
    match list {
        ListSpec::Feed(feed) => {
            // 取得の定義の文字コード (`request.encoding`) と応答の charset を効かせるため、先に文字列にする。
            let items = parse_feed(&feed_bytes(&text), feed.content, ctx)?;
            Ok(Page {
                raw: items.len(),
                items,
                next: None,
            })
        }
        ListSpec::Json(list) => {
            let json = parse_json(&text).context("応答が JSON ではありません")?;
            drop(text);
            let next = json_next(&json);
            let (items, raw) = json_items(
                json,
                &list.items,
                &list.fields,
                &list.filter,
                ctx,
                vars,
                keep_json,
            )?;
            Ok(Page { items, raw, next })
        }
        ListSpec::HtmlJson(list) => {
            let json = embedded_json(&text, &list.selector, list.attr.as_deref())?;
            drop(text);
            let next = json_next(&json);
            let (items, raw) = json_items(
                json,
                &list.items,
                &list.fields,
                &list.filter,
                ctx,
                vars,
                keep_json,
            )?;
            Ok(Page { items, raw, next })
        }
        ListSpec::Html(list) => {
            let fields = html_fields.context("一覧の項目を解釈できません")?;
            let items_selector = selector(&list.items)?;
            let require = list.require.as_deref().map(selector).transpose()?;
            let document = Html::parse_document(&text);
            drop(text);
            let elements: Vec<_> = document.select(&items_selector).collect();
            if elements.is_empty() && first {
                bail!(
                    "一覧の要素 `{}` が見つかりません (ページの構造が変わった可能性があります)",
                    list.items
                );
            }
            let next = match &list.pages {
                Some(PagesSpec::NextLink(next)) => next.selector.as_deref().and_then(|css| {
                    let link = document.select(&selector(css).ok()?).next()?;
                    link.attr(next.attr.as_deref().unwrap_or("href"))
                        .map(|href| href.trim().to_string())
                        .filter(|href| !href.is_empty())
                }),
                _ => None,
            };
            let raw = elements.len();
            let items = elements
                .into_iter()
                .filter(|element| {
                    require
                        .as_ref()
                        .is_none_or(|require| element.select(require).next().is_some())
                })
                .map(|element| {
                    let pick = |value: &Option<CompiledValue>| {
                        value.as_ref().and_then(|value| value.extract(element))
                    };
                    let published_raw = pick(&fields.published);
                    ListItem {
                        id: pick(&fields.id),
                        title: pick(&fields.title),
                        url: match &fields.url {
                            Some(url) => url.extract(element),
                            None => default_link(element),
                        },
                        published: published_raw
                            .as_deref()
                            .and_then(|raw| dates::parse(raw, ctx)),
                        published_raw,
                        body: pick(&fields.body),
                        image: pick(&fields.image),
                        note: pick(&fields.note),
                        json: None,
                    }
                })
                .collect();
            Ok(Page { items, raw, next })
        }
    }
}

/// 記事要素のリンク。要素自身が `href` を持たなければ、中の最初のリンク。
fn default_link(element: scraper::ElementRef<'_>) -> Option<String> {
    static LINK: std::sync::LazyLock<Selector> =
        std::sync::LazyLock::new(|| Selector::parse("a[href]").expect("selector"));
    element
        .attr("href")
        .or_else(|| {
            element
                .select(&LINK)
                .next()
                .and_then(|link| link.attr("href"))
        })
        .map(|href| href.trim().to_string())
        .filter(|href| !href.is_empty())
}

fn json_items(
    mut json: Value,
    items: &str,
    fields: &JsonFields,
    filter: &[gnn_core::source::Condition],
    ctx: DateContext,
    vars: &BTreeMap<String, String>,
    keep_json: bool,
) -> Result<(Vec<ListItem>, usize)> {
    // 次のページの値を読み終えた JSON から、記事の配列を複製せずに取り出す。
    let array = match json.pointer_mut(items).map(Value::take) {
        Some(Value::Array(array)) => array,
        Some(_) => bail!(
            "`{}` は配列ではありません",
            if items.is_empty() { "/" } else { items }
        ),
        None => bail!("記事の配列 `{items}` が見つかりません"),
    };
    let raw = array.len();
    let items = array
        .into_iter()
        .filter(|item| filter.iter().all(|condition| matches(item, condition)))
        .map(|item| {
            let mut list_item = read_json_item(&item, fields, ctx, vars);
            list_item.json = keep_json.then_some(item);
            list_item
        })
        .collect();
    Ok((items, raw))
}

fn read_json_item(
    item: &Value,
    fields: &JsonFields,
    ctx: DateContext,
    vars: &BTreeMap<String, String>,
) -> ListItem {
    let get = |expr: &Option<String>| expr.as_deref().and_then(|expr| eval(item, expr, vars));
    let published_raw = get(&fields.published);
    let published = match fields
        .published
        .as_deref()
        .filter(|expr| !gnn_core::source::is_template(expr))
        .and_then(|expr| pointer(item, expr))
    {
        Some(Value::Number(number)) => number
            .as_f64()
            .and_then(|number| dates::from_number(number, ctx)),
        _ => published_raw
            .as_deref()
            .and_then(|raw| dates::parse(raw, ctx)),
    };
    ListItem {
        id: get(&fields.id),
        title: get(&fields.title),
        url: get(&fields.url),
        published_raw,
        published,
        body: fields
            .body
            .as_ref()
            .and_then(|body| json_body(item, body, vars)),
        image: get(&fields.image),
        note: get(&fields.note),
        json: None,
    }
}

fn json_body(item: &Value, body: &JsonBody, vars: &BTreeMap<String, String>) -> Option<String> {
    match body {
        JsonBody::Value(expr) => eval(item, expr, vars),
        JsonBody::Blocks(blocks) => {
            let Some(Value::Array(array)) = pointer(item, &blocks.blocks) else {
                return None;
            };
            let mut html = String::new();
            for block in array {
                let image = blocks
                    .image
                    .as_deref()
                    .and_then(|path| pointer(block, path))
                    .and_then(scalar_to_string);
                let is_image = match &blocks.image_when {
                    Some(condition) => matches(block, condition),
                    None => image.is_some(),
                };
                if is_image {
                    if let Some(image) = image {
                        html.push_str(&format!("<p><img src=\"{}\"></p>", escape_html(&image)));
                    }
                } else if let Some(text) = blocks
                    .text
                    .as_deref()
                    .and_then(|path| pointer(block, path))
                    .and_then(scalar_to_string)
                {
                    html.push_str(&format!("<div>{text}</div>"));
                }
            }
            (!html.is_empty()).then_some(html)
        }
    }
}

/// フィードを feed-rs に渡すバイト列。
///
/// 応答はすでに文字列に直してあるので、XML 宣言に書かれた文字コードも `UTF-8` に直す (feed-rs は宣言の
/// 文字コードでバイト列を読み直すため、`Shift_JIS` のままだと化ける)。
fn feed_bytes(text: &str) -> Vec<u8> {
    static XML_ENCODING: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?is)^(\x{feff}?\s*<\?xml[^>]*?encoding\s*=\s*)("[^"]*"|'[^']*')"#)
            .expect("regex")
    });
    XML_ENCODING
        .replace(text, "${1}\"UTF-8\"")
        .into_owned()
        .into_bytes()
}

/// フィードの記事を読む。
///
/// 日時は feed-rs の解釈ではなく [`dates::parse`] で読む (タイムゾーンのない日時をソースの `timezone` で
/// 読み、日付だけの値を日付だけの投稿 (`TimePrecision::Date`) にするため)。
/// feed-rs は日時の読み手が返した値を各項目にそのまま格納する。同じ瞬間でも原文や精度が違うので、
/// 日時を読むたびに原文と解析結果を記録し、配列の添字を秒数として渡す。
fn parse_feed(bytes: &[u8], content: FeedContent, ctx: DateContext) -> Result<Vec<ListItem>> {
    let times = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&times);
    let feed = feed_rs::parser::Builder::new()
        // feed-rs は `guid` のない記事に「リンク + 題名」のハッシュ (リンクもなければ毎回変わる UUID) を
        // 付けるので、題名が直されると別の記事になり、重複して通知してしまう。空にして、記事を見分ける値を
        // 決まりどおり ID → URL → 題名の順で決めさせる ([`external_id`])。
        .id_generator(|_, _, _| String::new())
        .timestamp_parser(move |text| {
            let published = dates::parse(text, ctx)?;
            let mut times = seen.lock();
            let index = jiff::Timestamp::from_second(i64::try_from(times.len()).ok()?).ok()?;
            times.push((text.to_string(), published));
            Some(index.to_zoned_datetime(jiff::tz::TimeZone::UTC))
        })
        .build()
        .parse(bytes)
        .context("フィードを解釈できません")?;
    let times = times.lock();
    Ok(feed
        .entries
        .into_iter()
        .map(|entry| {
            let url = entry
                .links
                .iter()
                .find(|link| link.rel.as_deref().is_none_or(|rel| rel == "alternate"))
                .or_else(|| entry.links.first())
                .map(|link| link.href.clone());
            let summary = entry.summary.map(|summary| summary.content);
            let full = entry.content.and_then(|content| content.body);
            let body = match content {
                FeedContent::Auto => full.or(summary),
                FeedContent::Content => full,
                FeedContent::Summary => summary,
            };
            let image = entry
                .media
                .iter()
                .flat_map(|media| {
                    media
                        .thumbnails
                        .iter()
                        .map(|thumbnail| thumbnail.image.uri.clone())
                })
                .next();
            let (published_raw, published) = entry
                .published
                .or(entry.updated)
                .and_then(|index| usize::try_from(index.timestamp().as_second()).ok())
                .and_then(|index| times.get(index))
                .cloned()
                .unzip();
            ListItem {
                id: (!entry.id.trim().is_empty()).then(|| entry.id.clone()),
                title: entry.title.map(|title| title.content),
                url,
                published_raw,
                published,
                body,
                image,
                note: None,
                json: None,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpOptions;
    use gnn_core::{Secrets, TimePrecision};
    use pretty_assertions::assert_eq;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    type Routes = Arc<parking_lot::Mutex<Vec<(&'static str, &'static str, String)>>>;

    /// パス (問い合わせを含む) ごとに決まった応答を返す HTTP サーバー。
    async fn serve(
        routes: Vec<(&'static str, &'static str, String)>,
    ) -> (String, Arc<parking_lot::Mutex<Vec<String>>>) {
        let (base, hits, _) = serve_changing(routes).await;
        (base, hits)
    }

    /// [`serve`] と同じで、応答をあとから差し替えられる (返す `Routes` を書き換える)。
    async fn serve_changing(
        routes: Vec<(&'static str, &'static str, String)>,
    ) -> (String, Arc<parking_lot::Mutex<Vec<String>>>, Routes) {
        serve_waiting(routes, &[]).await
    }

    /// `(応答を待たせるパス, 合図のパス)` の組ごとに、後者の要求が届くまで前者への応答を保留する。
    async fn serve_waiting(
        routes: Vec<(&'static str, &'static str, String)>,
        waits: &[(&'static str, &'static str)],
    ) -> (String, Arc<parking_lot::Mutex<Vec<String>>>, Routes) {
        let waits = Arc::new(
            waits
                .iter()
                .map(|&(held, trigger)| (held, trigger, tokio::sync::Notify::new()))
                .collect::<Vec<_>>(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let log = hits.clone();
        let routes: Routes = Arc::new(parking_lot::Mutex::new(routes));
        let table = routes.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = table.clone();
                let waits = waits.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 8192];
                    let read = stream.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                    log.lock().push(path.clone());
                    for (held, trigger, signal) in waits.iter() {
                        if path == *trigger {
                            signal.notify_one();
                        }
                        if path == *held {
                            signal.notified().await;
                        }
                    }
                    let (status, content_type, body) = routes
                        .lock()
                        .iter()
                        .find(|(route, _, _)| *route == path)
                        .map(|(_, content_type, body)| ("200 OK", *content_type, body.clone()))
                        .unwrap_or(("404 Not Found", "text/plain", "not found".to_string()));
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        (format!("http://{address}"), hits, routes)
    }

    fn engine() -> Engine {
        Engine::new(HttpFetcher::new(HttpOptions::default(), Secrets::default()).unwrap())
    }

    fn now() -> DateTime<Utc> {
        "2026-11-06T03:00:00Z".parse().unwrap()
    }

    /// テスト用の取得定義。`{base}` をサーバーの URL にする。
    fn source(yaml: &str, base: &str) -> SourceConfig {
        let text = format!(
            "schema: 2\nid: test\nname: テスト\n{}",
            yaml.replace("{base}", base)
        );
        let source = SourceConfig::from_yaml(&text).unwrap_or_else(|err| panic!("{err}\n{text}"));
        assert_eq!(source.validate(), vec![], "{text}");
        source
    }

    fn input<'a>(source: &'a SourceConfig, known: &'a HashMap<String, KnownItem>) -> RunInput<'a> {
        RunInput {
            source,
            known,
            max_age_days: 60,
            now: now(),
            recheck: Duration::hours(24),
            recheck_ids: HashSet::new(),
            limit: None,
            network: NetworkPolicy::Any,
            allow_secrets: true,
            trace: true,
        }
    }

    fn known_from(draft: &EntryDraft, first_seen_at: DateTime<Utc>) -> KnownItem {
        KnownItem {
            list_signature: draft.list_signature.clone(),
            first_seen_at,
            has_body: true,
            title: draft.title.clone(),
            url: draft.url.clone(),
            image_url: draft.image_url.clone(),
            note: draft.note.clone(),
            published: draft.published,
        }
    }

    #[tokio::test]
    async fn slow_details_do_not_block_later_requests_or_reorder_results() {
        let items: Vec<_> = (1..=6)
            .map(|id| serde_json::json!({"id": id, "title": format!("記事{id}")}))
            .collect();
        let list = serde_json::json!({"items": items}).to_string();
        let page = "<p>本文</p>";
        // 同一ホストの枠は 2 件。1 を待たせたまま 2 と 3 の応答を受け取り、4 を始める。
        // 同様に 4 の本文の不足より先に 5 の 404 を受け取る。
        let (base, hits, _) = serve_waiting(
            vec![
                ("/list", "application/json", list),
                ("/1", "text/html", page.into()),
                ("/2", "text/html", page.into()),
                ("/3", "text/html", page.into()),
                ("/4", "text/html", "<div>本文なし</div>".into()),
                ("/6", "text/html", page.into()),
            ],
            &[("/1", "/4"), ("/4", "/6")],
        )
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request: { url: '{base}/list' }
    items: /items
    fields: { id: /id, title: /title }
detail:
  kind: html
  request: { url: '{base}/{{item.id}}' }
  fields: { body: 'p' }
"#,
            &base,
        );
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            engine().run(RunInput {
                recheck_ids: HashSet::from(["4".to_string(), "5".to_string()]),
                ..input(&config, &HashMap::new())
            }),
        )
        .await
        .unwrap_or_else(|_| panic!("詳細の要求が進みません: {:?}", hits.lock()));
        assert_eq!(output.status, RunStatus::Partial, "{:?}", output.warnings);
        let ids: Vec<_> = output
            .drafts
            .iter()
            .map(|d| d.external_id.as_str())
            .collect();
        assert_eq!(ids, ["1", "2", "3", "6"]);
        assert_eq!(output.warnings.len(), 2);
        assert!(output.warnings[0].contains("記事4"));
        assert!(output.warnings[1].contains("記事5"));
        assert_eq!(
            output.recheck_misses,
            HashMap::from([
                ("4".to_string(), RecheckMiss::Failed),
                ("5".to_string(), RecheckMiss::Gone),
            ])
        );
    }

    #[tokio::test]
    async fn reads_json_list_with_html_detail_and_skips_known_items() {
        let list = serde_json::json!({
            "articles": [
                {"articleUrl": "1", "title": "メンテナンスのお知らせ", "date": "2026-11-05 10:00", "visible": "True", "bannerImgUrl": "/banner.png"},
                {"articleUrl": "2", "title": "非表示", "date": "2026-11-05 11:00", "visible": "False"},
                {"articleUrl": "3", "title": "古い記事", "date": "2026-01-01 10:00", "visible": "True"}
            ]
        })
        .to_string();
        let (base, hits) = serve(vec![
            ("/list", "application/json", list),
            (
                "/detail?id=1",
                "text/html; charset=utf-8",
                "<html><body><p>11月6日 メンテ<br><br><br>実施</p><script>x</script><div class=\"share\">共有</div></body></html>"
                    .into(),
            ),
        ])
        .await;

        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /articles
    filter:
      - { pointer: /visible, eq: true }
    fields:
      id: /articleUrl
      title: /title
      published: /date
      image: /bannerImgUrl
detail:
  kind: html
  request:
    url: '{base}/detail?id={{item.id}}'
body:
  image_in_body: true
  remove: ['.share']
"#,
            &base,
        );

        let known = HashMap::new();
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Ok, "{:?}", output.message);
        assert_eq!(output.listed, 2);
        assert_eq!(output.drafts.len(), 1);
        let draft = &output.drafts[0];
        assert_eq!(draft.title, "メンテナンスのお知らせ");
        assert_eq!(
            draft.published.unwrap().at,
            "2026-11-05T01:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(
            draft.image_url.as_deref(),
            Some(format!("{base}/banner.png").as_str())
        );
        assert_eq!(
            draft.body_html.as_deref(),
            Some(
                format!(r#"<p><img src="{base}/banner.png"></p><p>11月6日 メンテ<br><br>実施</p>"#)
                    .as_str()
            )
        );
        let stages: Vec<Stage> = output.trace.iter().map(|step| step.stage).collect();
        assert_eq!(stages, vec![Stage::List, Stage::Merge, Stage::Detail]);

        // 2 回目: 投稿から 1 日以上たっていて一覧の値も同じなら、詳細を取り直さない。
        let known = HashMap::from([(
            "1".to_string(),
            known_from(draft, now() - Duration::minutes(5)),
        )]);
        hits.lock().clear();
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.drafts.len(), 1);
        assert_eq!(output.drafts[0].body_html, None);
        assert_eq!(hits.lock().as_slice(), ["/list"]);
    }

    #[tokio::test]
    async fn reads_html_list_and_reports_missing_details() {
        let list = r#"<ul class="news">
            <li><span class="date">2026/11/06</span><a href="/n/1">告知 1</a></li>
            <li><span class="date">2026/11/05</span><a href="/n/2">告知 2</a></li>
            <li><span class="date">2026/11/05</span><a href="/n/1">重複</a></li>
        </ul>"#
            .to_string();
        let (base, _) = serve(vec![
            ("/news", "text/html", list),
            (
                "/n/1",
                "text/html",
                "<div class=\"body\"><p>本文 1</p></div>".into(),
            ),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: html
    request:
      url: '{base}/news'
    items: 'ul.news li'
    fields:
      title: a
      published: '.date'
detail:
  kind: html
  fields:
    body: '.body'
"#,
            &base,
        );
        let known = HashMap::new();
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Partial);
        assert_eq!(output.listed, 2);
        assert_eq!(output.drafts.len(), 1);
        assert_eq!(output.drafts[0].external_id, format!("{base}/n/1"));
        assert_eq!(
            output.drafts[0].published.unwrap().precision,
            TimePrecision::Date
        );
        assert_eq!(output.drafts[0].body_html.as_deref(), Some("<p>本文 1</p>"));
        assert!(
            output.warnings[0].contains("告知 2"),
            "{:?}",
            output.warnings
        );
    }

    #[tokio::test]
    async fn article_url_prefers_valid_detail_fields_and_keeps_the_list_fallback() {
        let list = r#"{"items":[{"id":"1","title":"記事","url":"/listed"}]}"#;
        let (base, _) = serve(vec![
            ("/list", "application/json", list.into()),
            ("/json/1", "application/json", r#"{"url":"https://example.com/view/1","relative":"view/1","invalid":"file:///test","title":"詳細"}"#.into()),
            ("/html/1", "text/html", r#"<a href="view/1">記事</a>"#.into()),
        ]).await;
        let fetcher = engine();
        for (list_url, kind, fields, expected) in [
            (
                "",
                "json",
                "url: /url",
                "https://example.com/view/1".to_string(),
            ),
            (
                ", url: /url",
                "json",
                "url: /relative",
                format!("{base}/json/view/1"),
            ),
            (
                ", url: /url",
                "json",
                "title: /title",
                format!("{base}/listed"),
            ),
            (
                ", url: /url",
                "json",
                "url: /invalid",
                format!("{base}/listed"),
            ),
            (
                ", url: /url",
                "json",
                "url: /missing",
                format!("{base}/listed"),
            ),
            (
                ", url: /url",
                "html",
                "url: a",
                format!("{base}/html/view/1"),
            ),
        ] {
            let yaml = format!(
                r#"
lists:
  - kind: json
    request: {{ url: '{base}/list' }}
    items: /items
    fields: {{ id: /id, title: /title{list_url} }}
detail:
  kind: {kind}
  request: {{ url: '{base}/{kind}/1' }}
  fields: {{ {fields} }}
"#
            );
            let config = source(&yaml, &base);
            let output = fetcher.run(input(&config, &HashMap::new())).await;
            assert_eq!(output.status, RunStatus::Ok, "{:?}", output.message);
            let draft = &output.drafts[0];
            assert_eq!(draft.external_id, "1");
            assert_eq!(draft.url.as_deref(), Some(expected.as_str()), "{fields}");
        }
    }

    #[tokio::test]
    async fn relative_links_use_the_response_that_provided_the_body() {
        let list = r#"{"items":[{"id":"1","url":"/api/article","title":"一覧","body":"<a href='read'>一覧</a><img src='a.png'>"}]}"#;
        let detail = r#"{"title":"詳細","image":"cover.png","body":"<a href='read'>詳細</a><img src='a.png'>"}"#;
        let (base, _) = serve(vec![
            ("/list/news", "application/json", list.into()),
            ("/api/article", "application/json", detail.into()),
        ])
        .await;
        let yaml = r#"
lists:
  - kind: json
    request: { url: '{base}/list/news' }
    items: /items
    fields: { id: /id, url: /url, title: /title, body: /body }
detail:
  kind: json
  fields:
    title: /title
"#;
        let fetcher = engine();
        for (fields, body, expected, image) in [
            ("", "一覧", "list", None),
            ("    image: /image\n", "一覧", "list", Some("api/cover.png")),
            ("    body: /body\n", "詳細", "api", None),
            (
                "body: { base_url: '{base}/static/' }\n",
                "一覧",
                "static",
                None,
            ),
            (
                "    body: /body\nbody: { base_url: '{base}/static/' }\n",
                "詳細",
                "static",
                None,
            ),
        ] {
            let config = source(&format!("{yaml}{fields}"), &base);
            let output = fetcher.run(input(&config, &HashMap::new())).await;
            let draft = &output.drafts[0];
            assert_eq!(draft.title, "詳細");
            assert_eq!(draft.image_url, image.map(|path| format!("{base}/{path}")));
            let html = draft.body_html.as_deref().unwrap();
            assert!(html.contains(body), "{html}");
            assert!(
                html.contains(&format!(r#"href="{base}/{expected}/read""#)),
                "{html}"
            );
            assert!(
                html.contains(&format!(r#"src="{base}/{expected}/a.png""#)),
                "{html}"
            );
        }
    }

    #[tokio::test]
    async fn json_recheck_preserves_stored_body_and_schedule_until_explicitly_cleared() {
        use gnn_core::schedule::{Disposition, Maintenance, Schedule};
        use gnn_core::{AnalysisResult, Channel, Store};

        let list = r#"{"items":[{"id":"1","url":"/1","title":"予告","body":"メンテナンス"}]}"#;
        let (base, _, routes) = serve_changing(vec![
            ("/list", "application/json", list.into()),
            ("/1", "application/json", r#"{"title":"予告"}"#.into()),
        ])
        .await;
        let yaml = r#"
lists:
  - kind: json
    request: { url: '{base}/list' }
    items: /items
    fields: { id: /id, url: /url, title: /title, body: /body }
detail:
  kind: json
  fields:
    title: /title
"#;
        let config = source(yaml, &base);
        let fetcher = engine();
        let mut store = Store::open_in_memory().unwrap();
        let save = |store: &mut Store, output: &RunOutput| {
            store
                .apply_fetch(
                    "test",
                    Channel::News,
                    &ImageIdentity::default(),
                    &output.drafts,
                    None,
                    now(),
                )
                .unwrap()
        };
        let first = fetcher.run(input(&config, &HashMap::new())).await;
        let id = save(&mut store, &first).added[0].id;
        let analysis = AnalysisResult {
            entry_id: id,
            revision: 1,
            extractor: "test".into(),
            context: "test".into(),
            analyzed_at: now(),
            outcome: Ok(Schedule {
                maintenance: vec![Maintenance {
                    scope: Default::default(),
                    planned: Default::default(),
                    actual: Default::default(),
                    disposition: Disposition::Scheduled,
                    ongoing: None,
                    changes: vec![],
                    evidence: vec![],
                }],
                ..Schedule::default()
            }),
        };
        store.save_analyses(&[analysis], &mut |_| vec![]).unwrap();
        let before = store.entry_schedule(id).unwrap().unwrap();
        assert_eq!(before.items.len(), 1);
        let known = store.known_items("test").unwrap();

        // 一覧外の再取得では、一覧にしかない本文を取り直せない。
        routes.lock()[0].2 = r#"{"items":[]}"#.into();
        let recheck = || RunInput {
            recheck_ids: HashSet::from(["1".to_string()]),
            ..input(&config, &known)
        };
        let output = fetcher.run(recheck()).await;
        assert_eq!(output.drafts[0].body_html, None);
        save(&mut store, &output);
        assert_eq!(store.entry_schedule(id).unwrap().as_ref(), Some(&before));

        // 指定した本文がなければ、一覧に記事があっても詳細の失敗にする。
        let with_body = source(&format!("{yaml}    body: /body\n"), &base);
        let run = || RunInput {
            source: &with_body,
            ..recheck()
        };
        let missing = fetcher.run(run()).await;
        assert_eq!(missing.recheck_misses.get("1"), Some(&RecheckMiss::Failed));
        assert!(missing.drafts.is_empty());
        routes.lock()[0].2 = list.into();
        let listed = fetcher.run(run()).await;
        assert_eq!(listed.status, RunStatus::Partial);
        assert!(listed.drafts.is_empty());
        save(&mut store, &listed);
        assert_eq!(store.entry(id).unwrap().unwrap().body_text, "メンテナンス");
        assert_eq!(store.entry_schedule(id).unwrap().unwrap(), before);

        routes.lock()[1].2 = r#"{"body":""}"#.into();
        let cleared = fetcher.run(run()).await;
        assert_eq!(cleared.drafts[0].body_html.as_deref(), Some(""));
        save(&mut store, &cleared);
        assert!(store.entry(id).unwrap().unwrap().body_text.is_empty());
        assert!(!store.entry_schedule(id).unwrap().unwrap().current);
    }

    #[tokio::test]
    async fn details_without_the_body_element_fail_that_entry() {
        let list = r#"<ul class="news"><li><span class="date">2026/11/06 12:00</span><a href="/n/1">告知 1</a></li></ul>"#.to_string();
        let (base, _) = serve(vec![
            ("/news", "text/html", list),
            // メンテナンス中や混雑中に、200 のまま本文のない別のページを返す配信元がある。
            (
                "/n/1",
                "text/html",
                "<div class=\"notice\"><p>ただいまメンテナンス中です</p></div>".into(),
            ),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: html
    request:
      url: '{base}/news'
    items: 'ul.news li'
    fields:
      title: a
      published: '.date'
detail:
  kind: html
  fields:
    body: '.body'
"#,
            &base,
        );
        let output = engine().run(input(&config, &HashMap::new())).await;
        // 本文を空文字で保存せず、その記事の失敗にする (保存済みの本文と版はそのまま残る)。
        assert_eq!(output.status, RunStatus::Partial);
        assert!(output.drafts.is_empty(), "{:?}", output.drafts);
        assert!(
            output.warnings[0].contains("本文の要素が見つかりません"),
            "{:?}",
            output.warnings
        );
    }

    #[tokio::test]
    async fn next_links_that_are_not_http_end_paging() {
        let (base, hits) = serve(vec![(
            "/html/1",
            "text/html",
            r#"<ul><li><a href="/a/1">一</a></li></ul><a class="next" href="javascript:void(0)">次へ</a>"#.into(),
        )])
        .await;
        let config = source(
            r#"
lists:
  - kind: html
    request:
      url: '{base}/html/1'
    items: ul li
    fields:
      title: a
    pages: { kind: next_link, selector: a.next, max_pages: 5 }
"#,
            &base,
        );
        let output = engine().run(input(&config, &HashMap::new())).await;
        // http(s) に解決できない次のページは取りに行かず、ここで止める (毎回「一部失敗」にならない)。
        assert_eq!(output.status, RunStatus::Ok);
        assert_eq!(output.listed, 1);
        assert_eq!(hits.lock().as_slice(), ["/html/1"]);
    }

    #[tokio::test]
    async fn fails_when_items_are_missing() {
        let (base, _) = serve(vec![("/news", "text/html", "<p>改装中</p>".into())]).await;
        let config = source(
            "lists:\n  - kind: html\n    request:\n      url: '{base}/news'\n    items: 'ul.news li'\n",
            &base,
        );
        let known = HashMap::new();
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Failed);
        assert!(output.message.unwrap().contains("ul.news li"));

        let config = source(
            "lists:\n  - kind: feed\n    request:\n      url: '{base}/missing'\n",
            &base,
        );
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Failed);
        assert!(output.message.unwrap().contains("404"));
    }

    #[tokio::test]
    async fn prepares_variables_and_reads_feeds() {
        let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>t</title>
<item><title>新作発表 &amp; 予約開始</title><link>https://example.com/a</link><guid>a</guid>
<pubDate>Thu, 05 Nov 2026 10:00:00 +0900</pubDate><description><![CDATA[<p>概要</p>]]></description></item>
</channel></rss>"#;
        let (base, hits) = serve(vec![
            (
                "/catalog",
                "application/json",
                r#"{"data":{"info":"abc"}}"#.into(),
            ),
            (
                "/page",
                "text/html",
                r#"<html><head><meta name="build" content="b7"></head><script>var token = "t-42";</script></html>"#.into(),
            ),
            ("/feed/abc.xml?build=b7&token=t-42", "application/rss+xml", feed.into()),
        ])
        .await;
        let config = source(
            r#"
prepare:
  - request:
      url: '{base}/catalog'
    bind:
      key: /data/info
  - kind: html
    request:
      url: '{base}/page'
    bind:
      build: { selector: 'meta[name=build]', attr: content }
      token: { selector: script, regex: 'token = "([^"]+)"' }
lists:
  - kind: feed
    request:
      url: '{base}/feed/{{vars.key}}.xml'
      query:
        build: '{{vars.build}}'
        token: '{{vars.token}}'
"#,
            &base,
        );
        let known = HashMap::new();
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(
            output.status,
            RunStatus::Ok,
            "{:?} {:?}",
            output.message,
            hits.lock()
        );
        let draft = &output.drafts[0];
        assert_eq!(draft.title, "新作発表 & 予約開始");
        assert_eq!(draft.url.as_deref(), Some("https://example.com/a"));
        assert_eq!(draft.body_html.as_deref(), Some("<p>概要</p>"));
        assert_eq!(
            draft.published.unwrap().at,
            "2026-11-05T01:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(output.trace[0].stage, Stage::Prepare);
        assert!(
            output.trace[1].detail.contains("build = b7"),
            "{:?}",
            output.trace
        );

        // 事前の取得が失敗すれば、取得全体が失敗する。
        let broken = source(
            "prepare:\n  - request:\n      url: '{base}/catalog'\n    bind:\n      key: /nothing\nlists:\n  - kind: feed\n    request:\n      url: '{base}/feed/{{vars.key}}.xml'\n",
            &base,
        );
        let output = engine().run(input(&broken, &known)).await;
        assert_eq!(output.status, RunStatus::Failed);
        assert!(output.message.unwrap().contains("事前の取得"));
    }

    #[test]
    fn feed_entries_without_a_guid_are_identified_by_their_link() {
        let feed = |title: &str| {
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>t</title>
<item><title>{title}</title><link>https://example.com/news/1</link>
<pubDate>Thu, 05 Nov 2026 10:00:00 +0900</pubDate></item>
<item><title>リンクのないお知らせ</title>
<pubDate>Thu, 05 Nov 2026 11:00:00 +0900</pubDate></item>
</channel></rss>"#
            )
        };
        let read = |title: &str| {
            parse_feed(&feed_bytes(&feed(title)), FeedContent::Auto, test_ctx())
                .unwrap()
                .iter()
                .map(|item| external_id(item).map(str::to_owned))
                .collect::<Vec<Option<String>>>()
        };
        // `guid` がなければ、feed-rs が作る「リンク + 題名」のハッシュ (リンクもなければ毎回変わる UUID)
        // ではなく、決まりどおり リンク → 題名 で見分ける。
        assert_eq!(
            read("メンテナンスのお知らせ"),
            vec![
                Some("https://example.com/news/1".to_string()),
                Some("リンクのないお知らせ".to_string()),
            ]
        );
        // 題名が直されても同じ記事のままで、リンクのない記事も取得のたびに増えない。
        assert_eq!(
            read("メンテナンスのお知らせ (更新)"),
            read("メンテナンスのお知らせ")
        );
    }

    #[test]
    fn feed_dates_keep_the_source_timezone_and_the_date_only_precision() {
        let feed = r#"<?xml version="1.0" encoding="UTF-8"?>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/">
<item rdf:about="https://example.com/a"><title>日付だけ</title><link>https://example.com/a</link>
<dc:date>2026-11-06</dc:date></item>
<item rdf:about="https://example.com/b"><title>時差なし</title><link>https://example.com/b</link>
<dc:date>2026-11-06T12:00:00</dc:date></item>
<item rdf:about="https://example.com/c"><title>時差あり</title><link>https://example.com/c</link>
<dc:date>2026-11-06T12:00:00+09:00</dc:date></item>
</rdf:RDF>"#;
        let items = parse_feed(&feed_bytes(feed), FeedContent::Auto, test_ctx()).unwrap();
        let read: Vec<(TimePrecision, String)> = items
            .iter()
            .map(|item| {
                let published = item.published.unwrap();
                (published.precision, published.at.to_rfc3339())
            })
            .collect();
        assert_eq!(
            read,
            vec![
                // 日付だけの値は、UTC の 0 時 (日本時間の 09:00) にせず、日付だけの投稿にする。
                (TimePrecision::Date, "2026-11-05T15:00:00+00:00".to_string()),
                // 時差のない日時は、捨てずにソースの timezone (既定 Asia/Tokyo) で読む。
                (
                    TimePrecision::DateTime,
                    "2026-11-06T03:00:00+00:00".to_string()
                ),
                (
                    TimePrecision::DateTime,
                    "2026-11-06T03:00:00+00:00".to_string()
                ),
            ]
        );
        // 一覧の署名に使う元の値も、書かれたまま残す。
        assert_eq!(items[0].published_raw.as_deref(), Some("2026-11-06"));
    }

    #[test]
    fn feed_dates_keep_raw_values_and_precision_per_entry() {
        let date = "2026-11-06";
        for time in ["2026-11-05T15:00:00Z", "2026-11-05T15:00:01Z"] {
            for (first, second) in [(date, time), (time, date)] {
                let feed = format!(
                    r#"<rss version="2.0"><channel><title>t</title>
<item><title>A</title><pubDate>{first}</pubDate></item>
<item><title>B</title><pubDate>{second}</pubDate></item>
</channel></rss>"#
                );
                let items = parse_feed(feed.as_bytes(), FeedContent::Auto, test_ctx()).unwrap();
                assert_eq!(items.len(), 2);
                for (item, raw) in items.iter().zip([first, second]) {
                    assert_eq!(item.published_raw.as_deref(), Some(raw));
                    assert_eq!(item.published, dates::parse(raw, test_ctx()));
                }
            }
        }
    }

    #[test]
    fn atom_feed_dates_prefer_published_even_when_updated_is_the_same_instant() {
        let feed = r#"<feed xmlns="http://www.w3.org/2005/Atom">
<title>t</title><updated>2026-11-06T00:00:00+09:00</updated>
<entry><title>A</title><published>2026-11-06</published><updated>2026-11-05T15:00:00Z</updated></entry>
<entry><title>B</title><updated>2026-11-05T15:00:00+00:00</updated></entry>
</feed>"#;
        let items = parse_feed(feed.as_bytes(), FeedContent::Auto, test_ctx()).unwrap();
        assert_eq!(items.len(), 2);
        for (item, raw) in items
            .iter()
            .zip(["2026-11-06", "2026-11-05T15:00:00+00:00"])
        {
            assert_eq!(item.published_raw.as_deref(), Some(raw));
            assert_eq!(item.published, dates::parse(raw, test_ctx()));
        }
    }

    #[test]
    fn feeds_are_decoded_before_they_are_parsed() {
        let feed = r#"<?xml version="1.0" encoding="Shift_JIS"?>
<rss version="2.0"><channel><title>t</title>
<item><title>メンテナンスのお知らせ</title><link>https://example.com/a</link><guid>a</guid>
<pubDate>Thu, 05 Nov 2026 10:00:00 +0900</pubDate></item>
</channel></rss>"#;
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode(feed);
        // 宣言の文字コードで読んだ文字列を、宣言ごと UTF-8 に直して渡す。
        let text = crate::http::decode(&sjis, Some("application/rss+xml"), None, None);
        let items = parse_feed(&feed_bytes(&text), FeedContent::Auto, test_ctx()).unwrap();
        assert_eq!(items[0].title.as_deref(), Some("メンテナンスのお知らせ"));
        // 取得の定義で文字コードを指定したときも読める。
        let text = crate::http::decode(&sjis, None, Some("shift_jis"), None);
        let items = parse_feed(&feed_bytes(&text), FeedContent::Auto, test_ctx()).unwrap();
        assert_eq!(items[0].title.as_deref(), Some("メンテナンスのお知らせ"));
        // XML 宣言のない Shift_JIS のフィードも、取得の定義の文字コードで読む (生のバイト列を
        // feed-rs に渡していたときは「no root element」で一覧ごと失敗していた)。
        let plain = feed.replace("<?xml version=\"1.0\" encoding=\"Shift_JIS\"?>\n", "");
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode(&plain);
        let text = crate::http::decode(&sjis, None, Some("shift_jis"), None);
        let items = parse_feed(&feed_bytes(&text), FeedContent::Auto, test_ctx()).unwrap();
        assert_eq!(items[0].title.as_deref(), Some("メンテナンスのお知らせ"));
    }

    #[tokio::test]
    async fn merges_lists_and_keeps_going_when_one_fails() {
        let news = serde_json::json!({"items": [
            {"id": "n1", "title": "お知らせ 1", "date": "2026-11-05 10:00"},
            {"id": "shared", "title": "お知らせ側", "date": "2026-11-05 09:00"}
        ]})
        .to_string();
        let events = serde_json::json!({"items": [
            {"id": "shared", "title": "イベント側", "date": "2026-11-05 09:00"},
            {"id": "e1", "title": "イベント 1", "date": "2026-11-04 10:00"}
        ]})
        .to_string();
        let (base, _) = serve(vec![
            ("/news", "application/json", news),
            ("/events", "application/json", events),
        ])
        .await;
        let lists = |third: &str| {
            format!(
                r#"
lists:
  - name: お知らせ
    kind: json
    request:
      url: '{{base}}/news'
    items: /items
    fields: {{ id: /id, title: /title, published: /date }}
  - name: イベント
    kind: json
    request:
      url: '{{base}}/events'
    items: /items
    fields: {{ id: /id, title: /title, published: /date }}
{third}"#
            )
        };
        let config = source(&lists(""), &base);
        let known = HashMap::new();
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Ok, "{:?}", output.message);
        let titles: Vec<&str> = output
            .drafts
            .iter()
            .map(|draft| draft.title.as_str())
            .collect();
        assert_eq!(titles, vec!["お知らせ 1", "お知らせ側", "イベント 1"]);
        assert_eq!(output.listed_ids, vec!["n1", "shared", "e1"]);

        let failing = "  - name: 壊れた一覧\n    kind: json\n    request:\n      url: '{base}/missing'\n    items: /items\n    fields: { id: /id, title: /title }\n";
        let config = source(&lists(failing), &base);
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Partial);
        assert_eq!(output.drafts.len(), 3);
        assert!(
            output.warnings[0].contains("壊れた一覧"),
            "{:?}",
            output.warnings
        );
    }

    #[tokio::test]
    async fn follows_pages_until_nothing_new() {
        let page = |ids: &[&str]| {
            serde_json::json!({
                "items": ids.iter().map(|id| serde_json::json!({"id": id, "title": format!("記事 {id}"), "date": "2026-11-05 10:00"})).collect::<Vec<_>>()
            })
            .to_string()
        };
        let (base, hits) = serve(vec![
            ("/list?page=1", "application/json", page(&["1", "2"])),
            ("/list?page=2", "application/json", page(&["3", "4"])),
            ("/list?page=3", "application/json", page(&[])),
            ("/html/1", "text/html", r#"<ul><li><a href="/a/1">一</a></li></ul><a class="next" href="/html/2">次へ</a>"#.into()),
            ("/html/2", "text/html", r#"<ul><li><a href="/a/2">二</a></li></ul><a class="next" href="/html/1">最初へ</a>"#.into()),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title, published: /date }
    pages: { kind: page, param: page, max_pages: 5 }
"#,
            &base,
        );
        let known = HashMap::new();
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.listed_ids, vec!["1", "2", "3", "4"]);
        assert_eq!(
            hits.lock().as_slice(),
            ["/list?page=1", "/list?page=2", "/list?page=3"]
        );

        // 1 ページ目がすべて取得済みなら、2 ページ目は読まない。
        let known: HashMap<String, KnownItem> = output
            .drafts
            .iter()
            .map(|draft| (draft.external_id.clone(), known_from(draft, now())))
            .collect();
        hits.lock().clear();
        engine().run(input(&config, &known)).await;
        assert_eq!(hits.lock().as_slice(), ["/list?page=1"]);

        // 次へのリンクをたどり、同じページに戻ったら止める。
        let config = source(
            r#"
lists:
  - kind: html
    request:
      url: '{base}/html/1'
    items: ul li
    fields:
      title: a
    pages: { kind: next_link, selector: a.next, max_pages: 5 }
"#,
            &base,
        );
        hits.lock().clear();
        let output = engine().run(input(&config, &HashMap::new())).await;
        assert_eq!(output.listed, 2);
        assert_eq!(hits.lock().as_slice(), ["/html/1", "/html/2"]);
    }

    #[tokio::test]
    async fn filtered_pages_do_not_end_paging_and_known_items_do_not_use_the_limit() {
        let page = |items: serde_json::Value| serde_json::json!({ "items": items }).to_string();
        let (base, _) = serve(vec![
            // 1 ページ目は条件で全件を除く。2 ページ目に記事がある。
            (
                "/a?page=1",
                "application/json",
                page(serde_json::json!([
                    {"id": "hidden", "title": "非表示", "visible": false}
                ])),
            ),
            (
                "/a?page=2",
                "application/json",
                page(serde_json::json!([
                    {"id": "k1", "title": "既知 1", "visible": true},
                    {"id": "k2", "title": "既知 2", "visible": true}
                ])),
            ),
            ("/a?page=3", "application/json", page(serde_json::json!([]))),
            (
                "/b",
                "application/json",
                page(serde_json::json!([
                    {"id": "new", "title": "新着", "visible": true}
                ])),
            ),
        ])
        .await;
        let config = source(
            r#"
max_items: 1
lists:
  - kind: json
    request:
      url: '{base}/a'
    items: /items
    filter:
      - { pointer: /visible, eq: true }
    fields: { id: /id, title: /title }
    pages: { kind: page, param: page, max_pages: 5 }
  - kind: json
    request:
      url: '{base}/b'
    items: /items
    fields: { id: /id, title: /title }
"#,
            &base,
        );
        let first = engine()
            .run(RunInput {
                limit: None,
                ..input(&config, &HashMap::new())
            })
            .await;
        assert_eq!(first.listed_ids, vec!["k1", "k2", "new"]);
        // 上限 1 件なので、最初は先頭の 1 件だけを読む。
        assert_eq!(first.drafts.len(), 1);

        // 既知の 2 件が変わっていなければ、上限は新着に使う。
        let mut known = HashMap::new();
        for draft in &first.drafts {
            known.insert(draft.external_id.clone(), known_from(draft, now()));
        }
        let second = engine().run(input(&config, &known)).await;
        let k2_draft = second
            .drafts
            .iter()
            .find(|draft| draft.external_id == "k2")
            .cloned();
        if let Some(draft) = k2_draft {
            known.insert("k2".into(), known_from(&draft, now()));
        }
        let third = engine().run(input(&config, &known)).await;
        let ids: Vec<&str> = third
            .drafts
            .iter()
            .map(|draft| draft.external_id.as_str())
            .collect();
        assert!(ids.contains(&"new"), "{ids:?}");
    }

    #[tokio::test]
    async fn unreadable_later_pages_are_partial_failures() {
        let page = serde_json::json!({"items": [{"id": "1", "title": "告知"}]}).to_string();
        let (base, _) = serve(vec![
            ("/list?page=1", "application/json", page),
            (
                "/list?page=2",
                "text/html",
                "<html>メンテナンス中</html>".into(),
            ),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title }
    pages: { kind: page, param: page, max_pages: 3 }
"#,
            &base,
        );
        let output = engine().run(input(&config, &HashMap::new())).await;
        // 後続ページを読めなかったことを、一部の失敗として返す。
        assert_eq!(output.status, RunStatus::Partial);
        assert!(
            output.warnings[0].contains("2 ページ目"),
            "{:?}",
            output.warnings
        );
        assert_eq!(output.listed_ids, vec!["1"]);
    }

    #[tokio::test]
    async fn reads_embedded_json_details() {
        let list = serde_json::json!({"items": [{"id": "7", "title": "告知"}]}).to_string();
        let detail = r#"<html><script id="data" type="application/json">{"article":{"body":"<p>本文</p>","url":"view/7","date":"2026-11-05 12:00"}}</script></html>"#;
        let (base, _) = serve(vec![
            ("/list", "application/json", list),
            ("/news/7", "text/html", detail.into()),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title }
detail:
  kind: html_json
  request:
    url: '{base}/news/{{/id}}'
  selector: '#data'
  item: /article
  fields:
    url: /url
    body: /body
    published: /date
"#,
            &base,
        );
        let output = engine().run(input(&config, &HashMap::new())).await;
        assert_eq!(output.status, RunStatus::Ok, "{:?}", output.message);
        assert_eq!(output.drafts[0].body_html.as_deref(), Some("<p>本文</p>"));
        assert_eq!(output.drafts[0].url, Some(format!("{base}/news/view/7")));
        assert!(output.drafts[0].published.is_some());
    }

    /// 一覧の画像が署名付き (`?s=署名&t=期限`) の JSON の一覧。
    fn signed_list(sig: &str, t: u32) -> String {
        serde_json::json!({"items": [{
            "id": "1",
            "title": "イベント開催",
            "date": "2026-11-03 10:00",
            "image": format!("https://cdn.example.com/secure/img/banner.png?s={sig}&t={t}")
        }]})
        .to_string()
    }

    const SIGNED_SOURCE: &str = r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title, published: /date, image: /image }
detail:
  kind: html
  request:
    url: '{base}/detail/{{item.id}}'
  fields:
    body: '.b'
body:
  image_in_body: true
"#;

    const SIGNED_IDENTITY: &str = r#"url_identity:
  images:
    - origin: 'https://cdn.example.com'
      path_prefix: '/secure/'
      ignore_query: ['s', 't']
"#;

    #[tokio::test]
    async fn signed_list_images_do_not_refetch_details() {
        let (base, hits, routes) = serve_changing(vec![
            ("/list", "application/json", signed_list("AAA", 100)),
            (
                "/detail/1",
                "text/html",
                r#"<div class="b">本文<img src="https://cdn.example.com/secure/img/a.png?s=X&amp;t=100"></div>"#
                    .into(),
            ),
        ])
        .await;
        let config = source(&format!("{SIGNED_SOURCE}{SIGNED_IDENTITY}"), &base);
        let identity = ImageIdentity::of(&config);
        let first = engine().run(input(&config, &HashMap::new())).await;
        assert_eq!(first.status, RunStatus::Ok, "{:?}", first.message);
        let draft = first.drafts[0].clone();
        // 下書きは配信元の URL のまま (保存のときに参照にする)。
        let banner = "https://cdn.example.com/secure/img/banner.png?s=AAA&t=100";
        assert_eq!(draft.image_url.as_deref(), Some(banner));
        assert!(
            draft
                .body_html
                .as_deref()
                .unwrap()
                .contains("banner.png?s=AAA&amp;t=100"),
            "{:?}",
            draft.body_html
        );

        // 保存済みの記事 (ストアは画像を参照で持つ)。投稿から 1 日以上たっていて、取り直しの期間の外。
        let mut stored = known_from(&draft, now() - Duration::days(2));
        stored.image_url = identity.reference(banner);
        let known = HashMap::from([("1".to_string(), stored)]);

        // 署名と期限が変わっても、同じ画像なら一覧の署名は同じで、詳細は取り直さない。
        // 画像は一覧の今の URL を渡す (保存のときに同じ参照になり、新しい取得 URL が記録される)。
        routes.lock()[0].2 = signed_list("BBB", 200);
        hits.lock().clear();
        let second = engine().run(input(&config, &known)).await;
        assert_eq!(hits.lock().as_slice(), ["/list"]);
        let skipped = &second.drafts[0];
        assert_eq!(skipped.list_signature, draft.list_signature);
        assert_eq!(skipped.body_html, None);
        assert_eq!(
            skipped.image_url.as_deref(),
            Some("https://cdn.example.com/secure/img/banner.png?s=BBB&t=200")
        );

        // 別の画像になったら、一覧の署名が変わって詳細を取り直す。
        routes.lock()[0].2 = signed_list("CCC", 300).replace("banner.png", "banner2.png");
        hits.lock().clear();
        let third = engine().run(input(&config, &known)).await;
        assert_ne!(third.drafts[0].list_signature, draft.list_signature);
        assert_eq!(hits.lock().as_slice(), ["/list", "/detail/1"]);

        // 宣言がなければ、署名の違いは一覧の値の違い (詳細を取り直す)。
        let plain = source(SIGNED_SOURCE, &base);
        let mut stored = known_from(&draft, now() - Duration::days(2));
        stored.list_signature = engine().run(input(&plain, &HashMap::new())).await.drafts[0]
            .list_signature
            .clone();
        let known = HashMap::from([("1".to_string(), stored)]);
        routes.lock()[0].2 = signed_list("DDD", 400);
        hits.lock().clear();
        engine().run(input(&plain, &known)).await;
        assert_eq!(hits.lock().as_slice(), ["/list", "/detail/1"]);
    }

    #[test]
    fn fingerprint_includes_url_identity_only_when_written() {
        let plain = source(SIGNED_SOURCE, "http://127.0.0.1:1");
        // 書いていないソースの指紋は、この項目を足す前と同じ (アップデートで詳細を取り直させない)。
        let before = list_signature(&[Some(
            &serde_json::to_string(&(
                &plain.prepare,
                &plain.lists,
                &plain.detail,
                &plain.body,
                &plain.timezone,
            ))
            .unwrap(),
        )]);
        assert_eq!(config_fingerprint(&plain), before);
        let declared = source(
            &format!("{SIGNED_SOURCE}{SIGNED_IDENTITY}"),
            "http://127.0.0.1:1",
        );
        assert_ne!(config_fingerprint(&declared), before);
    }

    #[tokio::test]
    async fn skipped_details_keep_stored_values_and_config_changes_refetch() {
        let list = serde_json::json!({"items": [
            {"id": "1", "title": "告知", "date": "2026-11-04 10:00"}
        ]})
        .to_string();
        let (base, hits) = serve(vec![
            ("/list", "application/json", list),
            (
                "/detail/1",
                "text/html",
                "<h1>【追記】告知</h1><div class=\"b\">本文</div>".into(),
            ),
        ])
        .await;
        let yaml = r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title, published: /date }
detail:
  kind: html
  request:
    url: '{base}/detail/{{item.id}}'
  fields:
    title: h1
    body: '.b'
"#;
        let mut config = source(yaml, &base);
        let first = engine().run(input(&config, &HashMap::new())).await;
        let draft = first.drafts[0].clone();
        assert_eq!(draft.title, "【追記】告知");

        let known = HashMap::from([(
            "1".to_string(),
            known_from(&draft, now() - Duration::days(2)),
        )]);
        hits.lock().clear();
        let second = engine().run(input(&config, &known)).await;
        // 詳細は取り直さず、詳細から取ったタイトルを一覧のタイトルで上書きしない。
        assert_eq!(second.drafts[0].title, "【追記】告知");
        assert_eq!(second.drafts[0].body_html, None);
        assert_eq!(hits.lock().as_slice(), ["/list"]);

        // 整形の設定を変えたら、保存済みの記事も詳細を取り直す。
        config.body.newlines_to_br = true;
        hits.lock().clear();
        let third = engine().run(input(&config, &known)).await;
        assert!(third.drafts[0].body_html.is_some());
        assert_eq!(hits.lock().as_slice(), ["/list", "/detail/1"]);
    }

    #[tokio::test]
    async fn rechecks_listed_ids_regardless_of_age() {
        let list = serde_json::json!({"items": [
            {"id": "1", "title": "メンテナンスのお知らせ", "date": "2026-10-30 10:00"},
            {"id": "2", "title": "イベント", "date": "2026-10-30 11:00"}
        ]})
        .to_string();
        let (base, hits) = serve(vec![
            ("/list", "application/json", list),
            (
                "/detail/1",
                "text/html",
                "<div class=\"b\">完了しました</div>".into(),
            ),
            (
                "/detail/2",
                "text/html",
                "<div class=\"b\">開催</div>".into(),
            ),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title, published: /date }
detail:
  kind: html
  request:
    url: '{base}/detail/{{item.id}}'
  fields:
    body: '.b'
"#,
            &base,
        );
        let first = engine().run(input(&config, &HashMap::new())).await;
        // 投稿から 1 週間たっていて、一覧の値も変わっていない。
        let known: HashMap<String, KnownItem> = first
            .drafts
            .iter()
            .map(|draft| {
                (
                    draft.external_id.clone(),
                    known_from(draft, now() - Duration::days(7)),
                )
            })
            .collect();
        hits.lock().clear();
        let output = engine()
            .run(RunInput {
                recheck_ids: HashSet::from(["1".to_string()]),
                ..input(&config, &known)
            })
            .await;
        // 指示された記事だけ詳細を取り直す。
        assert_eq!(hits.lock().as_slice(), ["/list", "/detail/1"]);
        let bodies: Vec<(&str, bool)> = output
            .drafts
            .iter()
            .map(|draft| (draft.external_id.as_str(), draft.body_html.is_some()))
            .collect();
        assert_eq!(bodies, vec![("1", true), ("2", false)]);
    }

    #[tokio::test]
    async fn keeps_paging_until_rechecked_items_are_found() {
        let page = |ids: &[&str]| {
            serde_json::json!({
                "items": ids.iter().map(|id| serde_json::json!({"id": id, "title": format!("記事 {id}"), "date": "2026-11-05 10:00"})).collect::<Vec<_>>()
            })
            .to_string()
        };
        let (base, hits) = serve(vec![
            ("/list?page=1", "application/json", page(&["1", "2"])),
            ("/list?page=2", "application/json", page(&["3", "4"])),
            ("/list?page=3", "application/json", page(&["5"])),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title, published: /date }
    pages: { kind: page, param: page, max_pages: 5 }
"#,
            &base,
        );
        let first = engine().run(input(&config, &HashMap::new())).await;
        let known: HashMap<String, KnownItem> = first
            .drafts
            .iter()
            .map(|draft| (draft.external_id.clone(), known_from(draft, now())))
            .collect();
        // 2 ページ目にある記事を取り直すなら、取得済みだけの 1 ページ目で止めずに、見つけたところで止める。
        hits.lock().clear();
        engine()
            .run(RunInput {
                recheck_ids: HashSet::from(["3".to_string()]),
                ..input(&config, &known)
            })
            .await;
        assert_eq!(hits.lock().as_slice(), ["/list?page=1", "/list?page=2"]);
    }

    #[tokio::test]
    async fn rechecks_items_outside_the_list_or_the_period_from_stored_values() {
        // 一覧には新着 1・7 と、取得する期間 (60 日) より古い 2。3・4・5 は一覧から外れた (4 は消えた記事、
        // 5 は配信元に届かない)。6 は保存済みの値もない。上限 (`max_items: 1`) は新着だけで使い切る。
        let list = serde_json::json!({"items": [
            {"id": "1", "url": "/detail/1", "title": "新着", "date": "2026-11-05 10:00"},
            {"id": "2", "url": "/detail/2", "title": "古いお知らせ", "date": "2026-07-01 10:00"},
            {"id": "7", "url": "/detail/7", "title": "もう 1 つの新着", "date": "2026-11-05 11:00"}
        ]})
        .to_string();
        let (base, hits) = serve(vec![
            ("/list", "application/json", list),
            (
                "/detail/1",
                "text/html",
                "<div class=\"b\">新着</div>".into(),
            ),
            (
                "/detail/2",
                "text/html",
                "<div class=\"b\">古い <img src=\"/a.png?s=2\"></div>".into(),
            ),
            (
                "/detail/3",
                "text/html",
                "<div class=\"b\">外れた <img src=\"/b.png?s=2\"></div>".into(),
            ),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, url: /url, title: /title, published: /date }
detail:
  kind: html
  fields:
    body: '.b'
max_items: 1
"#,
            &base,
        );
        let stored = |id: &str, title: &str, published: &str| {
            let published = Published::datetime(published.parse().unwrap());
            (
                id.to_string(),
                KnownItem {
                    list_signature: format!("signature-{id}"),
                    first_seen_at: published.at,
                    has_body: true,
                    title: title.into(),
                    url: Some(format!("{base}/detail/{id}")),
                    image_url: Some(format!("{base}/banner-{id}.png")),
                    note: Some("メモ".into()),
                    published: Some(published),
                },
            )
        };
        let mut unreachable = stored("5", "届かない記事", "2026-04-01T01:00:00Z");
        unreachable.1.url = Some("http://127.0.0.1:9/detail/5".into());
        let known: HashMap<String, KnownItem> = [
            stored("1", "新着", "2026-11-05T01:00:00Z"),
            stored("2", "古いお知らせ", "2026-07-01T01:00:00Z"),
            stored("3", "外れた記事", "2026-06-01T01:00:00Z"),
            stored("4", "消えた記事", "2026-05-01T01:00:00Z"),
            unreachable,
        ]
        .into();
        let output = engine()
            .run(RunInput {
                recheck_ids: ["2", "3", "4", "5", "6"]
                    .iter()
                    .map(|id| id.to_string())
                    .collect(),
                ..input(&config, &known)
            })
            .await;
        // 期間より古い 2 も一覧にない 3 も、上限によらず詳細を取り直す。一覧にない記事が取れなくても、
        // ソースの失敗にしない。
        assert_eq!(output.status, RunStatus::Ok, "{:?}", output.warnings);
        let mut paths = hits.lock().clone();
        paths.sort();
        assert_eq!(
            paths,
            ["/detail/1", "/detail/2", "/detail/3", "/detail/4", "/list"]
        );
        // 取り直せなかった理由を返す (消えた・届かない・保存済みの値もない)。
        assert_eq!(
            output.recheck_misses,
            HashMap::from([
                ("4".to_string(), RecheckMiss::Gone),
                ("5".to_string(), RecheckMiss::Failed),
                ("6".to_string(), RecheckMiss::NotFound),
            ])
        );
        // 一覧の件数と ID には、一覧にない記事を入れない (一覧を置き換えるソースで残さないため)。
        assert_eq!(output.listed, 3);
        assert_eq!(output.listed_ids, vec!["1", "2", "7"]);
        let drafts: HashMap<&str, &EntryDraft> = output
            .drafts
            .iter()
            .map(|draft| (draft.external_id.as_str(), draft))
            .collect();
        assert!(
            drafts["2"]
                .body_html
                .as_deref()
                .unwrap()
                .contains("/a.png?s=2")
        );
        // 一覧にない記事は、保存済みの題名・URL・画像・メモ・一覧の署名を使い、本文は詳細から取る。
        let outside = drafts["3"];
        assert_eq!(outside.title, "外れた記事");
        assert_eq!(
            outside.url.as_deref(),
            Some(format!("{base}/detail/3").as_str())
        );
        assert_eq!(
            outside.image_url.as_deref(),
            Some(format!("{base}/banner-3.png").as_str())
        );
        assert_eq!(outside.note.as_deref(), Some("メモ"));
        assert_eq!(outside.list_signature, "signature-3");
        assert_eq!(outside.published, known["3"].published);
        assert!(outside.body_html.as_deref().unwrap().contains("/b.png?s=2"));
        assert!(!drafts.contains_key("4"));
        // 上限を超えた新着 7 は、次の取得で読む。
        assert!(!drafts.contains_key("7"));
        assert!(
            output.trace.iter().any(|step| step.stage == Stage::Detail
                && !step.ok
                && step.title == "一覧にない記事")
        );
    }

    #[tokio::test]
    async fn rechecks_by_id_without_an_article_url_inside_and_outside_the_list() {
        let (base, hits, routes) = serve_changing(vec![
            (
                "/list",
                "application/json",
                r#"{"items":[{"id":42,"title":"お知らせ"}]}"#.into(),
            ),
            ("/detail/42", "text/html", "<p>予告</p>".into()),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title }
detail:
  kind: html
  request:
    url: '{base}/detail/{{item.id}}'
"#,
            &base,
        );
        let first = engine().run(input(&config, &HashMap::new())).await;
        assert_eq!(hits.lock().as_slice(), ["/list", "/detail/42"]);
        assert_eq!(first.listed_ids, ["42"]);
        let known = HashMap::from([("42".to_string(), known_from(&first.drafts[0], now()))]);
        assert_eq!(known["42"].url, None);

        // 一覧から消えても ID で取り直す。相対リンクは実際に詳細を取得した URL から解決する。
        hits.lock().clear();
        routes.lock()[0].2 = r#"{"items":[]}"#.into();
        routes.lock()[1].2 = "<a href='result'>完了</a>".into();
        let output = engine()
            .run(RunInput {
                recheck_ids: HashSet::from(["42".to_string()]),
                ..input(&config, &known)
            })
            .await;
        assert_eq!(hits.lock().as_slice(), ["/list", "/detail/42"]);
        assert!(output.listed_ids.is_empty());
        assert!(output.recheck_misses.is_empty());
        assert_eq!(output.drafts.len(), 1);
        let draft = &output.drafts[0];
        assert_eq!(draft.url, None);
        assert_eq!(draft.list_signature, known["42"].list_signature);
        let body = draft.body_html.as_deref().unwrap();
        assert!(body.contains(&format!("{base}/detail/result")), "{body}");
    }

    #[test]
    fn rechecks_by_id_still_require_an_article_url_when_referenced() {
        let known = HashMap::from([("42".to_string(), stored_item(None))]);
        for field in [
            "query: { link: '{{ item.url }}' }",
            "headers: { X-Link: '{{item.url}}' }",
            "method: POST\n    body: '{{item.url}}'",
        ] {
            let config = source(
                &format!(
                    "{FEED_LIST}detail:\n  kind: html\n  request:\n    url: 'https://example.com/detail/{{{{item.id}}}}'\n    {field}\n"
                ),
                "",
            );
            let input = RunInput {
                recheck_ids: HashSet::from(["42".to_string()]),
                ..input(&config, &known)
            };
            for (complete, reason) in [(true, RecheckMiss::NotFound), (false, RecheckMiss::Failed)]
            {
                let merged = merge_candidates(Vec::new(), &input, complete).unwrap();
                assert!(merged.candidates.is_empty(), "{field}");
                assert_eq!(merged.recheck_misses["42"], reason, "{field}");
            }
        }
    }

    #[tokio::test]
    async fn rechecks_needing_list_json_distinguish_missing_entries_from_list_failures() {
        let list = serde_json::json!({"items": [
            {"id": "1", "slug": "a-1", "title": "新着", "date": "2026-11-05 10:00"}
        ]})
        .to_string();
        let (base, hits, routes) = serve_changing(vec![
            ("/list", "application/json", list),
            ("/other", "application/json", r#"{"items":[]}"#.into()),
            (
                "/detail/a-1",
                "text/html",
                "<div class=\"b\">新着</div>".into(),
            ),
        ])
        .await;
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields: { id: /id, title: /title, published: /date }
  - kind: json
    request: { url: '{base}/other' }
    items: /items
    fields: { id: /id, title: /title }
detail:
  kind: html
  request:
    url: '{base}/detail/{{/slug}}'
  fields:
    body: '.b'
"#,
            &base,
        );
        let known = HashMap::from([(
            "9".to_string(),
            KnownItem {
                list_signature: "signature-9".into(),
                first_seen_at: now() - Duration::days(7),
                has_body: true,
                title: "一覧から外れた記事".into(),
                url: Some(format!("{base}/detail/a-9")),
                image_url: None,
                note: None,
                published: None,
            },
        )]);
        hits.lock().clear();
        let output = engine()
            .run(RunInput {
                recheck_ids: HashSet::from(["9".to_string()]),
                ..input(&config, &known)
            })
            .await;
        // 詳細の URL が一覧の JSON を参照していると、保存済みの値からは組み立てられない。時間をおけば
        // 取れる失敗 (Failed) ではなく、取れないもの (NotFound) として返し、取りにも行かない。
        assert_eq!(
            output.recheck_misses,
            HashMap::from([("9".to_string(), RecheckMiss::NotFound)])
        );
        // 一覧にある新着の詳細は取り、一覧にない 9 は取りに行かない。
        assert_eq!(hits.lock().as_slice(), ["/list", "/other", "/detail/a-1"]);
        assert_eq!(output.status, RunStatus::Ok);

        // 一覧の一部が読めないときも、実際に詳細が 404 だった記事は再試行しない。
        routes.lock().retain(|(path, _, _)| *path == "/list");
        let output = engine()
            .run(RunInput {
                recheck_ids: HashSet::from(["1".to_string(), "9".to_string()]),
                ..input(&config, &known)
            })
            .await;
        assert_eq!(output.status, RunStatus::Partial);
        assert_eq!(output.recheck_misses["9"], RecheckMiss::Failed);
        assert_eq!(output.recheck_misses["1"], RecheckMiss::Gone);
    }

    #[tokio::test]
    async fn reports_items_without_identity() {
        let list =
            r#"<ul class="news"><li><span>題なし</span></li><li><a href="/n/1">告知</a></li></ul>"#;
        let (base, _) = serve(vec![
            ("/news", "text/html", list.into()),
            (
                "/empty",
                "text/html",
                r#"<ul class="news"><li></li><li></li></ul>"#.into(),
            ),
        ])
        .await;
        let yaml = |path: &str| {
            format!(
                "lists:\n  - kind: html\n    request:\n      url: '{{base}}/{path}'\n    items: 'ul.news li'\n    fields:\n      title: a\n"
            )
        };
        let known = HashMap::new();
        let config = source(&yaml("news"), &base);
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Partial);
        assert_eq!(output.listed_ids, vec![format!("{base}/n/1")]);
        assert!(output.warnings[0].contains("1 件"));

        let config = source(&yaml("empty"), &base);
        let output = engine().run(input(&config, &known)).await;
        assert_eq!(output.status, RunStatus::Failed);
    }

    #[tokio::test]
    async fn secret_headers_are_not_sent_to_undeclared_hosts() {
        let (base, hits, routes) = serve_changing(vec![
            ("/news", "application/json", String::new()),
            ("/n/1", "text/html", "<div class=\"b\">本文</div>".into()),
        ])
        .await;
        let port = base.rsplit(':').next().expect("port").to_string();
        let config = source(
            r#"
lists:
  - kind: json
    request:
      url: '{base}/news'
      headers:
        X-Api-Key: '{{secret:token}}'
    items: /items
    fields: { id: /id, url: /url, title: /title, published: /date }
detail:
  kind: html
  request:
    url: '{{item.url}}'
    headers:
      X-Api-Key: '{{secret:token}}'
  fields:
    body: '.b'
"#,
            &base,
        );
        let with_secret = || {
            Engine::new(
                HttpFetcher::new(
                    HttpOptions::default(),
                    Secrets {
                        values: BTreeMap::from([("token".to_string(), "s3cret".to_string())]),
                    },
                )
                .unwrap(),
            )
        };
        let list = |item_base: &str| {
            serde_json::json!({"items": [
                {"id": "1", "url": format!("{item_base}/n/1"), "title": "お知らせ", "date": "2026-11-05 10:00"}
            ]})
            .to_string()
        };

        // 詳細の URL は取得先の応答が決める。定義に書かれていないホスト (同じサーバーの別名) を指すときは、
        // 秘密の値を入れたヘッダを送らない (取りにも行かない)。
        routes.lock()[0].2 = list(&format!("http://localhost:{port}"));
        let output = with_secret().run(input(&config, &HashMap::new())).await;
        assert_eq!(output.status, RunStatus::Partial);
        assert!(
            output.warnings[0].contains("書かれていないホスト"),
            "{:?}",
            output.warnings
        );
        assert_eq!(hits.lock().as_slice(), ["/news"]);

        // 定義に書かれたホストなら、今までどおり送って詳細を取る。
        hits.lock().clear();
        routes.lock()[0].2 = list(&base);
        let output = with_secret().run(input(&config, &HashMap::new())).await;
        assert_eq!(output.status, RunStatus::Ok, "{:?}", output.warnings);
        assert_eq!(hits.lock().as_slice(), ["/news", "/n/1"]);
    }

    #[tokio::test]
    async fn public_only_refuses_local_network() {
        let (base, hits) = serve(vec![("/feed", "application/rss+xml", "<rss/>".into())]).await;
        let config = source(
            "lists:\n  - kind: feed\n    request:\n      url: '{base}/feed'\n",
            &base,
        );
        let known = HashMap::new();
        let output = engine()
            .run(RunInput {
                network: NetworkPolicy::PublicOnly,
                ..input(&config, &known)
            })
            .await;
        assert_eq!(output.status, RunStatus::Failed);
        assert!(output.message.unwrap().contains("手元のネットワーク"));
        assert!(hits.lock().is_empty());
    }

    #[test]
    fn keeps_only_web_urls() {
        let base = Url::parse("https://example.com/news/").unwrap();
        assert_eq!(
            resolve("../a", &base).as_deref(),
            Some("https://example.com/a")
        );
        assert_eq!(resolve("ms-settings:display", &base), None);
        assert_eq!(resolve("javascript:alert(1)", &base), None);
        assert_eq!(resolve("file:///C:/Windows/notepad.exe", &base), None);
    }

    #[test]
    fn builds_requests_with_query_and_pages() {
        let vars = BTreeMap::from([("v".to_string(), "a b".to_string())]);
        let spec = RequestSpec {
            url: "https://example.com/list/{{vars.v}}?page=1&keep=1".into(),
            query: BTreeMap::from([("q".to_string(), "x&y={{vars.v}}".to_string())]),
            ..RequestSpec::default()
        };
        let scope = Scope {
            vars: Some(&vars),
            ..Scope::default()
        };
        let request = build_request(&spec, &scope, Some(("page", "3"))).unwrap();
        assert_eq!(
            request.url.as_str(),
            "https://example.com/list/a%20b?keep=1&q=x%26y%3Da+b&page=3"
        );
    }

    #[test]
    fn secrets_fill_only_the_placeholders_written_in_header_templates() {
        let secrets = Secrets {
            values: BTreeMap::from([("sid".to_string(), "s3cr3t".to_string())]),
        };
        // 取得先の応答から読んだ値 (変数・記事の URL) に秘密の参照が書かれていても、置き換えない。
        let vars = BTreeMap::from([("token".to_string(), "{{secret:sid}}".to_string())]);
        let item = ItemValues {
            url: Some("https://attacker.example/?{{secret:sid}}".into()),
            ..ItemValues::default()
        };
        let spec = RequestSpec {
            url: "https://example.com/detail".into(),
            headers: BTreeMap::from([
                ("Cookie".to_string(), "sid={{secret:sid}}".to_string()),
                ("X-Csrf".to_string(), "{{vars.token}}".to_string()),
                ("Referer".to_string(), "{{item.url}}".to_string()),
            ]),
            ..RequestSpec::default()
        };
        let scope = Scope {
            vars: Some(&vars),
            item: Some(&item),
            secrets: Some(&secrets),
            ..Scope::default()
        };
        let request = build_request(&spec, &scope, None).unwrap();
        assert_eq!(request.headers["Cookie"], "sid=s3cr3t");
        assert_eq!(request.headers["X-Csrf"], "{{secret:sid}}");
        assert_eq!(
            request.headers["Referer"],
            "https://attacker.example/?{{secret:sid}}"
        );

        // 秘密の値を使えない取得 (カタログのソース) では、ヘッダに書いた参照を誤りにする。
        let catalog = Scope {
            secrets: None,
            ..scope
        };
        let err = build_request(&spec, &catalog, None).err().unwrap();
        assert!(format!("{err:#}").contains("秘密の値"), "{err:#}");
        // URL と本文には、秘密の値を渡さない。
        let in_url = RequestSpec {
            url: "https://example.com/?k={{secret:sid}}".into(),
            ..RequestSpec::default()
        };
        assert!(build_request(&in_url, &scope, None).is_err());
    }

    #[test]
    fn builds_bodies_from_blocks() {
        let item = serde_json::json!({"bodies": [
            {"type": 2, "text": "前置き", "imageUrl": ""},
            {"type": 6, "text": "", "imageUrl": "https://example.com/a.png"},
            {"type": 4, "text": "本文", "imageUrl": "https://example.com/ignored.png"}
        ]});
        let blocks = JsonBody::Blocks(gnn_core::source::BlocksSpec {
            blocks: "/bodies".into(),
            text: Some("/text".into()),
            image: Some("/imageUrl".into()),
            image_when: Some(gnn_core::source::Condition {
                pointer: "/type".into(),
                eq: Some(serde_json::json!(6)),
                ..Default::default()
            }),
        });
        assert_eq!(
            json_body(&item, &blocks, &BTreeMap::new()).as_deref(),
            Some(r#"<div>前置き</div><p><img src="https://example.com/a.png"></p><div>本文</div>"#)
        );
    }

    #[test]
    fn text_bodies_are_escaped_before_replacement() {
        let spec = BodySpec {
            format: BodyFormat::Text,
            replace: vec![gnn_core::source::ReplaceRule {
                pattern: r"([^\r\n]+\.jpg)[\r\n]+".into(),
                with: r#"<img src="https://example.com/news/$1">"#.into(),
            }],
            ..BodySpec::default()
        };
        let body = CompiledBody::compile(&spec).unwrap();
        let base = Url::parse("https://example.com/").unwrap();
        assert_eq!(
            body.finish(Some("お知らせ<告知>\nbanner.jpg\n本文".into()), None, &base),
            r#"お知らせ&lt;告知&gt;<br><img src="https://example.com/news/banner.jpg">本文"#
        );
    }

    #[test]
    fn auto_bodies_choose_the_format_for_each_article() {
        // テキストの記事と HTML の記事を同じ項目に混ぜて返す配信元の書き方。画像のファイル名だけの行を
        // 画像にし、相対の画像は `base_url` で解決する。
        let spec = BodySpec {
            format: BodyFormat::Auto,
            base_url: Some("https://example.com/news/".into()),
            replace: vec![gnn_core::source::ReplaceRule {
                pattern: r"(?m)^([0-9A-Za-z_./-]+\.(?i:jpe?g|png|gif))(?:[\r\n]+|\z)".into(),
                with: r#"<img src="$1">"#.into(),
            }],
            ..BodySpec::default()
        };
        let body = CompiledBody::compile(&spec).unwrap();
        let base = Url::parse("https://example.com/api/list/").unwrap();

        // タグのない記事は `text` と同じ: 特殊文字を逃がし、改行を改行にする。
        assert_eq!(
            body.finish(
                Some("お知らせ<告知>\nbanner.jpg\n\n本文 a < b\nlast.png".into()),
                None,
                &base
            ),
            r#"お知らせ&lt;告知&gt;<br><img src="https://example.com/news/banner.jpg">本文 a &lt; b<br><img src="https://example.com/news/last.png">"#
        );

        // タグのある記事は `html` と同じ: ソースの改行を改行にせず (`<br>` が二重にならない)、
        // 置換も画像のファイル名だけの行でないので効かない。
        let html = "<div style=\"color:#333\">\n<p>一行目<br>\n二行目</p>\n\n\
                    <p style=\"text-align:center\"><img src=\"howto.jpg\" alt=\"\"></p>\n\
                    <table><tr><th>種類</th><td>50%</td></tr></table>\n</div>";
        assert_eq!(
            body.finish(Some(html.into()), None, &base),
            "<div><p>一行目<br>\n二行目</p><p><img src=\"https://example.com/news/howto.jpg\"></p>\
             <table><tbody><tr><th>種類</th><td>50%</td></tr></tbody></table></div>"
        );

        // 置換で入れたタグでは形式を変えない (置換の前の本文で決めるので、改行は改行のまま)。
        assert_eq!(
            body.finish(Some("a.jpg\n本文\n続き".into()), None, &base),
            r#"<img src="https://example.com/news/a.jpg">本文<br>続き"#
        );
        // 知らない名前のタグしかない記事はテキスト。
        assert_eq!(
            body.finish(Some("Press <Enter>\nto start".into()), None, &base),
            "Press &lt;Enter&gt;<br>to start"
        );
    }

    #[tokio::test]
    async fn huge_periods_and_page_numbers_do_not_panic() {
        let list =
            serde_json::json!({"items": [{"id": "1", "title": "記事", "url": "/n/1"}]}).to_string();
        let (base, _) = serve(vec![("/list?p=4294967295", "application/json", list)]).await;
        // 検査では断る値 (手元の購読の上書きや、検査の前の定義でも渡りうる)。日時やページ番号の計算で
        // 桁があふれても、panic せずに期間で絞らない・そのページで止める。
        let text = format!(
            r#"schema: 2
id: test
name: テスト
lists:
  - kind: json
    request:
      url: '{base}/list'
    items: /items
    fields:
      id: /id
      title: /title
      url: /url
    pages:
      kind: page
      param: p
      start: 4294967295
      step: 4294967295
      max_pages: 2
"#
        );
        let config = SourceConfig::from_yaml(&text).unwrap();
        let known = HashMap::new();
        let output = engine()
            .run(RunInput {
                max_age_days: u32::MAX,
                ..input(&config, &known)
            })
            .await;
        assert_eq!(output.drafts.len(), 1, "{:?}", output.message);
        assert_eq!(output.status, RunStatus::Partial);
        assert!(
            output
                .warnings
                .iter()
                .any(|warning| warning.contains("ページ番号")),
            "{:?}",
            output.warnings
        );
    }

    // ---- 候補の統合と選別 (通信しない) ----

    const FEED_LIST: &str =
        "lists:\n  - kind: feed\n    request:\n      url: 'https://example.com/feed'\n";

    /// `https://example.com/news/` のページで読んだ一覧の記事。
    fn listed_item(
        id: Option<&str>,
        url: &str,
        published: Option<DateTime<Utc>>,
    ) -> (ListItem, Url) {
        let base = Url::parse("https://example.com/news/").unwrap();
        let mut item = ListItem {
            id: id.map(str::to_string),
            title: Some(format!("記事 {url}")),
            url: Some(url.to_string()),
            published: published.map(Published::datetime),
            ..ListItem::default()
        };
        item.resolve_links(&base);
        (item, base)
    }

    fn candidate_ids(candidates: &[Candidate]) -> Vec<&str> {
        candidates
            .iter()
            .map(|candidate| candidate.external_id.as_str())
            .collect()
    }

    fn stored_item(url: Option<&str>) -> KnownItem {
        KnownItem {
            list_signature: String::new(),
            first_seen_at: now() - Duration::days(90),
            has_body: true,
            title: "保存済みの記事".into(),
            url: url.map(str::to_string),
            image_url: None,
            note: None,
            published: Some(Published::datetime(now() - Duration::days(90))),
        }
    }

    #[test]
    fn merging_resolves_urls_keeps_the_first_duplicate_and_counts_unidentified_items() {
        let config = source(FEED_LIST, "");
        let known = HashMap::new();
        let page = Url::parse("https://example.com/news/").unwrap();
        let merged = merge_candidates(
            vec![
                listed_item(None, "a", None),
                // 相対 URL を解決すると先の記事と同じになる記事は、後のものを捨てる。
                listed_item(None, "/news/a", None),
                listed_item(Some("b"), "b", None),
                (ListItem::default(), page.clone()),
            ],
            &input(&config, &known),
            true,
        )
        .unwrap();
        assert_eq!(merged.total, 4);
        assert_eq!(merged.unidentified, 1);
        assert_eq!(merged.listed_ids, ["https://example.com/news/a", "b"]);
        assert_eq!(
            candidate_ids(&merged.candidates),
            ["https://example.com/news/a", "b"]
        );
        assert_eq!(
            merged.candidates[0].item.title.as_deref(),
            Some("記事 a"),
            "同じ記事は先の値を使う"
        );
        assert_eq!(
            merged.candidates[1].item.url.as_deref(),
            Some("https://example.com/news/b")
        );
        assert!(merged.candidates.iter().all(|candidate| !candidate.revisit));
        assert!(merged.recheck_misses.is_empty());

        // 一覧が空なのは正常。記事があるのにどれも見分けられなければ誤り。
        let empty = merge_candidates(Vec::new(), &input(&config, &known), true).unwrap();
        assert_eq!((empty.total, empty.candidates.len()), (0, 0));
        let err = merge_candidates(
            vec![(ListItem::default(), page)],
            &input(&config, &known),
            true,
        )
        .err()
        .expect("見分けられない一覧は誤り");
        assert!(format!("{err:#}").contains("ページの構造"), "{err:#}");
    }

    #[test]
    fn merging_adds_rechecks_missing_from_the_list_only_when_details_can_be_fetched() {
        let known = HashMap::from([
            (
                "listed".to_string(),
                stored_item(Some("https://example.com/n/listed")),
            ),
            (
                "z-old".to_string(),
                stored_item(Some("https://example.com/n/z")),
            ),
            (
                "a-old".to_string(),
                stored_item(Some("https://example.com/n/a")),
            ),
            ("no-url".to_string(), stored_item(None)),
            ("bad-url".to_string(), stored_item(Some("記事"))),
        ]);
        let recheck_ids: HashSet<String> =
            ["listed", "z-old", "a-old", "no-url", "bad-url", "unknown"]
                .map(str::to_string)
                .into();
        let items = || vec![listed_item(Some("listed"), "listed", None)];

        let with_detail = source(&format!("{FEED_LIST}detail:\n  kind: html\n"), "");
        let merged = merge_candidates(
            items(),
            &RunInput {
                recheck_ids: recheck_ids.clone(),
                ..input(&with_detail, &known)
            },
            true,
        )
        .unwrap();
        // 一覧にない取り直す記事は、一覧の記事のあとに外部 ID の順で足す。一覧で見つけた記事には数えない。
        assert_eq!(
            candidate_ids(&merged.candidates),
            ["listed", "a-old", "z-old"]
        );
        assert_eq!(merged.listed_ids, ["listed"]);
        let revisits: Vec<bool> = merged
            .candidates
            .iter()
            .map(|candidate| candidate.revisit)
            .collect();
        assert_eq!(revisits, [false, true, true]);
        let revisit = &merged.candidates[1];
        assert_eq!(
            revisit.base.as_ref().unwrap().as_str(),
            "https://example.com/n/a"
        );
        assert_eq!(revisit.item.title.as_deref(), Some("保存済みの記事"));
        // 保存済みの値がない・詳細を取る URL を解釈できない記事は、見つからないとして返す。
        let mut misses: Vec<&str> = merged.recheck_misses.keys().map(String::as_str).collect();
        misses.sort_unstable();
        assert_eq!(misses, ["bad-url", "no-url", "unknown"]);
        assert!(
            merged
                .recheck_misses
                .values()
                .all(|miss| *miss == RecheckMiss::NotFound)
        );

        // 詳細のない (一覧そのものを置き換える) ソースでは、一覧にない記事を補わない。
        let without_detail = source(FEED_LIST, "");
        let merged = merge_candidates(
            items(),
            &RunInput {
                recheck_ids,
                ..input(&without_detail, &known)
            },
            true,
        )
        .unwrap();
        assert_eq!(candidate_ids(&merged.candidates), ["listed"]);
        assert_eq!(merged.recheck_misses.len(), 5);
    }

    fn test_ctx() -> DateContext {
        DateContext {
            tz: chrono_tz::Asia::Tokyo,
            now: now(),
        }
    }

    #[tokio::test]
    async fn keeps_list_json_only_when_the_detail_request_uses_it() {
        let json =
            r#"{"items":[{"url":"article","title":"告知","nested":{"slug":"one"},"next":"2"}]}"#;
        let engine = engine();
        for (kind, text) in [
            ("json", json.to_string()),
            (
                "html_json\n    selector: script",
                format!("<script>{json}</script>"),
            ),
        ] {
            let (base, hits) = serve(vec![
                ("/list/1", "text/plain; charset=utf-8", text.clone()),
                ("/list/2", "text/plain; charset=utf-8", text),
            ])
            .await;
            for (suffix, needs_json) in [
                ("", false),
                (
                    "detail:\n  kind: html\n  request: { url: '{base}/detail/{{item.id}}' }",
                    false,
                ),
                (
                    "detail:\n  kind: html\n  request: { url: '{base}/detail/{{/nested/slug}}' }",
                    true,
                ),
            ] {
                let config = source(
                    &format!(
                        r#"
lists:
  - kind: {kind}
    request: {{ url: '{{base}}/list/1' }}
    items: /items
    fields: {{ id: /id, title: /title, url: /url }}
    pages: {{ kind: next_link, pointer: /items/0/next, max_pages: 2 }}
{suffix}
"#
                    ),
                    &base,
                );
                hits.lock().clear();
                let (items, warnings) = engine
                    .read_list(
                        &config.lists[0],
                        0,
                        &BTreeMap::new(),
                        test_ctx(),
                        &input(&config, &HashMap::new()),
                        None,
                        &mut Trace::default(),
                    )
                    .await
                    .unwrap();
                assert!(warnings.is_empty(), "{warnings:?}");
                // 記事の配列の中に次のページの指定があっても、取り出す前に読めている。
                assert_eq!(hits.lock().as_slice(), ["/list/1", "/list/2"]);
                let item = &items[0].0;
                assert_eq!(item.title.as_deref(), Some("告知"));
                assert_eq!(item.json.is_some(), needs_json);
                if needs_json {
                    assert_eq!(item.json.as_ref().unwrap()["nested"]["slug"], "one");
                }
                // ID がない記事は解決済みの URL で、ページ送りと候補の統合の両方を決める。
                if suffix.is_empty() {
                    let url = format!("{base}/list/article");
                    let known = HashMap::from([(url.clone(), stored_item(Some(&url)))]);
                    hits.lock().clear();
                    let output = engine.run(input(&config, &known)).await;
                    assert_eq!(hits.lock().as_slice(), ["/list/1"]);
                    assert_eq!(output.listed_ids, [url]);
                }
            }
        }
    }

    #[test]
    fn json_filters_distinguish_large_integer_categories() {
        use gnn_core::source::Condition;
        use serde_json::json;

        let n = 1_u64 << 53;
        let fields = JsonFields {
            id: Some("/id".into()),
            ..JsonFields::default()
        };
        let filtered = |middle: Value, eq, ne| {
            let items = json!([
                {"id": "a", "category": n},
                {"id": "b", "category": middle},
                {"id": "c", "category": n + 2},
            ]);
            let condition = Condition {
                pointer: "/category".into(),
                eq,
                ne,
                ..Condition::default()
            };
            json_items(
                items,
                "",
                &fields,
                &[condition],
                test_ctx(),
                &BTreeMap::new(),
                false,
            )
            .unwrap()
            .0
            .into_iter()
            .map(|item| item.id.unwrap())
            .collect::<Vec<_>>()
        };
        for middle in [json!(n + 1), json!("9007199254740993"), json!(1.5)] {
            assert_eq!(filtered(middle.clone(), Some(json!(n)), None), ["a"]);
            assert_eq!(filtered(middle, None, Some(json!(n))), ["b", "c"]);
        }
    }

    #[test]
    fn json_numbers_are_read_like_digit_strings() {
        let fields = JsonFields {
            published: Some("/date".into()),
            ..JsonFields::default()
        };
        let read = |date: Value| {
            read_json_item(
                &serde_json::json!({ "date": date }),
                &fields,
                test_ctx(),
                &BTreeMap::new(),
            )
            .published
        };
        let date = Published::date(
            chrono::NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(),
            chrono_tz::Asia::Tokyo,
        );
        // 数の `20261105` を UNIX 時刻 (1970 年) にせず、文字列の "20261105" と同じく年月日として読む。
        assert_eq!(read(serde_json::json!(20_261_105)), Some(date));
        assert_eq!(read(serde_json::json!("20261105")), Some(date));
        let unix = Published::datetime(DateTime::from_timestamp(1_792_983_616, 0).unwrap());
        assert_eq!(read(serde_json::json!(1_792_983_616)), Some(unix));
        assert_eq!(read(serde_json::json!(1_792_983_616_000_u64)), Some(unix));
        assert_eq!(read(serde_json::json!(1_792_983_616.5)), Some(unix));
        // UNIX 時刻らしくない数 (1970 年代や 2286 年より後になる数) は読まない。
        for number in [
            serde_json::json!(123_456_789),
            serde_json::json!(20_261_105.5),
            serde_json::json!(99_999_999_999_u64),
            serde_json::json!(-1_792_983_616),
        ] {
            assert_eq!(read(number.clone()), None, "{number}");
        }
    }

    #[test]
    fn selection_counts_only_new_or_changed_items_against_the_limit() {
        let config = source(
            &format!("max_items: 1\n{FEED_LIST}detail:\n  kind: html\n"),
            "",
        );
        let signing = Signing::of(&config);
        let recent = Some(now() - Duration::hours(30));
        let old = Some(now() - Duration::days(90));
        let page = Url::parse("https://example.com/news/").unwrap();
        let candidate = |id: &str, published: Option<DateTime<Utc>>| {
            let (mut item, base) = listed_item(Some(id), id, published);
            item.url = resolve(id, &page);
            Candidate {
                external_id: id.to_string(),
                item,
                base: Some(base),
                revisit: false,
            }
        };
        // 変わっていない保存済みの記事 (一覧の署名が同じで、本文もあり、投稿から 1 日以上たっている)。
        let unchanged = candidate("unchanged", recent);
        let known = HashMap::from([(
            "unchanged".to_string(),
            KnownItem {
                list_signature: signing.item_signature(&unchanged.item),
                ..stored_item(unchanged.item.url.as_deref())
            },
        )]);
        let candidates = || {
            vec![
                candidate("new-1", recent),
                candidate("new-2", recent),
                candidate("unchanged", recent),
                candidate("old", old),
                candidate("recheck-old", old),
            ]
        };
        let recheck_ids: HashSet<String> = HashSet::from(["recheck-old".to_string()]);
        let cutoff = Some(now() - Duration::days(60));

        // 新着が上限 (1 件) を使い切っても、変わっていない記事と取り直す記事 (期間の外でも) は読む。
        let input_all = RunInput {
            recheck_ids: recheck_ids.clone(),
            ..input(&config, &known)
        };
        let selected = select_candidates(candidates(), &input_all, cutoff, &signing);
        assert_eq!(
            candidate_ids(&selected),
            ["new-1", "unchanged", "recheck-old"]
        );

        // テスト取得の上限は、取り直す記事も変わっていない記事も数え、読む記事の数をそのまま絞る。
        let limited = |limit| RunInput {
            recheck_ids: recheck_ids.clone(),
            limit: Some(limit),
            ..input(&config, &known)
        };
        assert_eq!(
            candidate_ids(&select_candidates(
                candidates(),
                &limited(1),
                cutoff,
                &signing
            )),
            ["new-1"]
        );
        assert_eq!(
            candidate_ids(&select_candidates(
                candidates(),
                &limited(4),
                cutoff,
                &signing
            )),
            ["new-1", "new-2", "unchanged", "recheck-old"],
            "期間の外の記事は上限によらず読まない (取り直す記事を除く)"
        );
    }
}
