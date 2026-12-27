//! 記事の本文。ニュースと「今日の予定」の画面で同じものを使う。
//!
//! 上に操作の帯 (戻る・既読の切り替え・元の記事を開く) を固定し、その下を 1 本のスクロールにして、
//! 最大 704px の段に、ゲームと日時・題名・予定のチップ・読み取った予定のカード・本文を並べる。
//! 本文 (TextView) は外側のスクロールの中で自然な高さにし、中で別にスクロールさせない。
//!
//! 開いている記事の本文が取得で変わったときは、読んでいる位置を動かさないよう、先頭にいなければ
//! 差し替えずに「記事が更新されました」を出す (予定だけの変化はすぐ反映する)。

use std::sync::Arc;

use chrono::{Local, Utc};
use gnn_core::source::BodySpec;
use gnn_core::text::{find_matches, mark_html};
use gnn_core::{Entry, EntrySchedule};
use gnn_fetch::clean::{CleanOptions, clean_html};
use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Context, ElementId, EventEmitter, FontWeight, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, Subscription, Task, Window, div,
    point, px,
};

use crate::format;
use crate::http_client::{ImageLoader, display_html, display_uri};
use crate::services::image_sources;
use crate::state::{AppEvent, AppState};
use crate::ui::components::{EmptyState, ScheduleCard, ScheduleChip, SourceAvatar, open_web_url};

mod images;

/// 本文の段の最大幅 (日本語でおよそ 44 文字)。
const COLUMN_MAX_WIDTH: f32 = 704.;

/// 本文の画面から、それを置いた画面への知らせ。既読・未読の変化は [`AppEvent::ReadChanged`] で
/// すべての画面に届く。
#[derive(Debug, Clone)]
pub enum ArticleEvent {
    /// 記事を開いて本文を読み込んだ。選んだ記事を既読にするのはこのあと。
    Opened(i64),
    /// 狭いときの「お知らせに戻る」を押した。
    Back,
}

/// 開いている記事の中身。
struct Loaded {
    entry: Entry,
    /// 画面に渡す形にした本文 (検索語の印を付ける前)。
    html: Arc<String>,
    schedule: Option<EntrySchedule>,
}

/// 本文を複製せずに渡す。同じ記事の読み直しで本文が変わらなければ同じ Arc を使う。
struct MarkRequest {
    id: i64,
    html: Arc<String>,
    query: String,
}

impl MarkRequest {
    fn new(id: i64, html: &Arc<String>, query: &str) -> Self {
        Self {
            id,
            html: html.clone(),
            query: query.to_owned(),
        }
    }

    fn parts(&self) -> Vec<images::Part> {
        if self.query.trim().is_empty() {
            images::parts(&self.html)
        } else {
            images::parts(&mark_html(&self.html, &self.query))
        }
    }

    fn matches(&self, id: Option<i64>, html: Option<&Arc<String>>, query: &str) -> bool {
        id == Some(self.id)
            && html.is_some_and(|html| Arc::ptr_eq(html, &self.html))
            && self.query == query
    }
}

/// 検索語を変えたときは、題名と本文の印をそろえて入れ替える。
struct Marked {
    query: String,
    parts: Vec<images::Part>,
}

#[derive(PartialEq, Eq)]
enum Opening {
    Idle,
    Loading,
    Marking,
}

impl Opening {
    fn finish(&mut self, displayed: Option<&str>, query: &str) -> bool {
        if *self != Self::Marking || displayed != Some(query) {
            return false;
        }
        *self = Self::Idle;
        true
    }
}

fn reuse_html(html: String, previous: [Option<Arc<String>>; 2]) -> Arc<String> {
    previous
        .into_iter()
        .flatten()
        .find(|old| old.as_str() == html)
        .unwrap_or_else(|| Arc::new(html))
}

fn display_options(body: &BodySpec) -> CleanOptions<'static> {
    CleanOptions {
        newlines_to_br: body.newlines_to_br,
        tidy: body.tidy,
        ..CleanOptions::default()
    }
}

fn article_html(html: &str, options: CleanOptions<'_>) -> String {
    let html = display_html(html);
    // 取得定義で改行の扱いが変わっても、取得済みの記事は開いたときから正しく表示する。
    if options.newlines_to_br && html.contains('\n') {
        clean_html(&html, options)
    } else {
        html.into_owned()
    }
}

pub struct ArticleView {
    app: gpui_kit::Entity<AppState>,
    id: Option<i64>,
    /// 読み直しが重なっても、選んだ記事の本文が表示できてから一度だけ Opened を知らせる。
    opening: Opening,
    loaded: Option<Loaded>,
    /// 検索語の印を付けた本文。本文と検索語が同じなら作り直さない。
    marked: Option<Marked>,
    mark_task: Task<()>,
    /// ストアを読んでから表示するまでに変わった既読状態。
    read_override: Option<bool>,
    query: String,
    /// 読んでいる間に取得で変わった本文 (「更新を見る」で差し替える)。
    pending: Option<Loaded>,
    /// 「お知らせに戻る」を出すか (狭いとき)。
    back_label: Option<SharedString>,
    /// 何も開いていないときの案内 (題と説明)。
    empty_hint: (&'static str, &'static str),
    /// 開こうとした記事が、使わない成人向けのソースの記事だった。
    hidden: bool,
    scroll: ScrollHandle,
    task: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<ArticleEvent> for ArticleView {}

impl ArticleView {
    pub fn new(app: gpui_kit::Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&app, |this, app, event, cx| match event {
            // ほかの画面 (一覧の一括の既読など) で変えた既読を合わせる。
            AppEvent::ReadChanged { ids, read } => {
                if let Some(id) = this.id.filter(|id| ids.contains(id)) {
                    this.set_read_local(id, *read, cx);
                }
            }
            // 使うソースが変わった。成人向けのソースを使うのをやめたなら、開いている記事を閉じる。
            AppEvent::EntriesChanged => {
                let hidden = this
                    .loaded
                    .as_ref()
                    .is_some_and(|loaded| app.read(cx).hides(&loaded.entry.summary.source_id));
                if hidden {
                    this.hide(cx);
                }
            }
            _ => {}
        });
        Self {
            _subscription: subscription,
            app,
            id: None,
            opening: Opening::Idle,
            loaded: None,
            marked: None,
            mark_task: Task::ready(()),
            read_override: None,
            query: String::new(),
            pending: None,
            back_label: None,
            empty_hint: (
                "記事を選んでください",
                "一覧で記事を選ぶと、ここに本文が出ます。",
            ),
            hidden: false,
            scroll: ScrollHandle::new(),
            task: Task::ready(()),
        }
    }

    /// 何も開いていないときの案内。
    pub fn with_empty_hint(mut self, title: &'static str, description: &'static str) -> Self {
        self.empty_hint = (title, description);
        self
    }

    /// 開いている記事の既読。
    pub fn is_read(&self) -> Option<bool> {
        self.loaded.as_ref().map(|loaded| loaded.entry.summary.read)
    }

    /// 狭いときに出す「戻る」の文言。`None` なら出さない。
    pub fn set_back(&mut self, label: Option<&'static str>, cx: &mut Context<Self>) {
        let label = label.map(SharedString::from);
        if self.back_label != label {
            self.back_label = label;
            cx.notify();
        }
    }

    /// 検索語 (題名と本文で目立たせる)。
    pub fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.query != query {
            self.query = query.to_string();
            self.remark(cx);
        }
    }

    fn clear_body(&mut self) {
        self.opening = Opening::Idle;
        self.loaded = None;
        self.pending = None;
        self.marked = None;
        self.mark_task = Task::ready(());
        self.read_override = None;
    }

    /// 記事を開く。前に取れなかった本文の画像を読み直させる (記事を開き直せば直る)。
    pub fn show(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.id != Some(id) {
            self.id = Some(id);
            self.clear_body();
            self.hidden = false;
            self.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
        self.opening = Opening::Loading;
        self.load(id, cx);
    }

    /// 何も開いていない状態にする。
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.id = None;
        self.clear_body();
        self.hidden = false;
        self.task = Task::ready(());
        cx.notify();
    }

    /// 開いている記事を、使わない成人向けのソースの記事として閉じる (本文も画像も出さない)。
    fn hide(&mut self, cx: &mut Context<Self>) {
        self.clear_body();
        self.hidden = true;
        cx.notify();
    }

    /// 開いている記事を読み直す (記事や予定が変わったとき)。
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            self.load(id, cx);
        }
    }

    /// ほかの画面で既読を変えたときに合わせる (差し替えを待っている本文にも)。
    pub fn set_read_local(&mut self, id: i64, read: bool, cx: &mut Context<Self>) {
        if self.id == Some(id) {
            self.read_override = Some(read);
        }
        let mut changed = false;
        for loaded in [self.loaded.as_mut(), self.pending.as_mut()]
            .into_iter()
            .flatten()
            .filter(|loaded| loaded.entry.summary.id == id)
        {
            changed |= loaded.entry.summary.read != read;
            loaded.entry.summary.read = read;
        }
        if changed {
            cx.notify();
        }
    }

    fn remark(&mut self, cx: &mut Context<Self>) {
        let Some(loaded) = &self.loaded else {
            return;
        };
        // 連続入力で、作り直す前の検索語に戻った。
        if self
            .marked
            .as_ref()
            .is_some_and(|marked| marked.query == self.query)
        {
            self.mark_task = Task::ready(());
            self.finish_opening(cx);
            return;
        }
        // 印を付け直す間も同じ本文を表示し続け、スクロール位置を保つ。
        let request = MarkRequest::new(loaded.entry.summary.id, &loaded.html, &self.query);
        self.mark_task = cx.spawn(async move |this, cx| {
            let (request, parts) = cx
                .background_executor()
                .spawn(async move {
                    let parts = request.parts();
                    (request, parts)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let html = this.loaded.as_ref().map(|loaded| &loaded.html);
                if !request.matches(this.id, html, &this.query) {
                    return;
                }
                this.marked = Some(Marked {
                    query: request.query,
                    parts,
                });
                this.finish_opening(cx);
                cx.notify();
            });
        });
    }

    fn finish_opening(&mut self, cx: &mut Context<Self>) {
        let displayed = self.marked.as_ref().map(|marked| marked.query.as_str());
        if let Some(id) = self.id
            && self.opening.finish(displayed, &self.query)
        {
            cx.emit(ArticleEvent::Opened(id));
        }
    }

    /// 記事を読む。開いたばかり (`opening`) なら、画像を読み直させ、読み込めたら `Opened` を知らせる。
    fn load(&mut self, id: i64, cx: &mut Context<Self>) {
        let services = self.app.read(cx).services().clone();
        self.read_override = None;
        let retry_images =
            self.opening == Opening::Loading && cx.try_global::<ImageLoader>().is_some();
        self.task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    services.with_store(|store| -> anyhow::Result<_> {
                        Ok((store.entry(id)?, store.entry_schedule(id)?))
                    })
                })
                .await;
            let (entry, schedule) = match result {
                Ok(found) => found,
                Err(err) => {
                    tracing::error!("記事を読めません: {err:#}");
                    return;
                }
            };
            let Some(entry) = entry else {
                let _ = this.update(cx, |this, cx| {
                    if this.id == Some(id) {
                        this.clear_body();
                        cx.notify();
                    }
                });
                return;
            };
            // 設定だけ画面から受け取り、ストアのロックを外してから本文の整形と画像抽出を行う。
            let Ok((options, previous)) = this.read_with(cx, |this, cx| {
                let options = this
                    .app
                    .read(cx)
                    .source(&entry.summary.source_id)
                    .map(|source| display_options(&source.body))
                    .unwrap_or_default();
                let previous = [&this.loaded, &this.pending]
                    .map(|loaded| loaded.as_ref().map(|loaded| loaded.html.clone()));
                (options, previous)
            }) else {
                return;
            };
            let (mut next, uris) = cx
                .background_executor()
                .spawn(async move {
                    let uris: Vec<String> = if retry_images {
                        image_sources(&entry.body_html)
                            .iter()
                            .map(|uri| display_uri(uri).into_owned())
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let html = reuse_html(article_html(&entry.body_html, options), previous);
                    (
                        Loaded {
                            entry,
                            html,
                            schedule,
                        },
                        uris,
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.id != Some(id) {
                    return;
                }
                // 使わない成人向けのソースの記事は、通知や前に開いていた記事からでも出さない。
                if this.app.read(cx).hides(&next.entry.summary.source_id) {
                    this.hide(cx);
                    return;
                }
                this.hidden = false;
                if let Some(read) = this.read_override.take() {
                    next.entry.summary.read = read;
                }
                let opened = this.opening == Opening::Loading;
                if opened && let Some(loader) = cx.try_global::<ImageLoader>() {
                    let loader = loader.0.clone();
                    loader.retry_failed(&uris, cx);
                }
                let body_changed = this
                    .loaded
                    .as_ref()
                    .is_some_and(|loaded| !Arc::ptr_eq(&loaded.html, &next.html));
                let reading = this.scroll.offset().y < px(0.);
                if !opened && body_changed && reading {
                    // 読んでいる位置を動かさない。予定と既読はすぐ反映する。
                    if let Some(loaded) = this.loaded.as_mut() {
                        loaded.schedule = next.schedule.clone();
                        loaded.entry.summary.read = next.entry.summary.read;
                    }
                    this.pending = Some(next);
                } else {
                    let same_body = !body_changed && this.loaded.is_some();
                    this.loaded = Some(next);
                    this.pending = None;
                    // 本文が同じなら作り直さない (予定だけが変わったときに表示を崩さないため)。
                    if !same_body {
                        this.marked = None;
                        this.remark(cx);
                    }
                }
                if opened {
                    this.opening = Opening::Marking;
                    this.finish_opening(cx);
                }
                cx.notify();
            });
        });
    }

    fn apply_pending(&mut self, cx: &mut Context<Self>) {
        if let Some(mut next) = self.pending.take() {
            // 帯を出したあとに変えた既読を引き継ぐ。
            if let Some(loaded) = &self.loaded {
                next.entry.summary.read = loaded.entry.summary.read;
            }
            self.loaded = Some(next);
            self.marked = None;
            self.remark(cx);
            self.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    /// 既読と未読を切り替える (`M` キーと操作の帯のボタン)。
    pub fn toggle_read(&mut self, cx: &mut Context<Self>) {
        let Some((id, read)) = self
            .loaded
            .as_ref()
            .map(|loaded| (loaded.entry.summary.id, !loaded.entry.summary.read))
        else {
            return;
        };
        if let Some(loaded) = self.loaded.as_mut() {
            loaded.entry.summary.read = read;
        }
        self.app
            .update(cx, |app, cx| app.set_read(vec![id], read, cx));
        cx.notify();
    }

    /// 元の記事をブラウザで開く (`O`・`Enter` と操作の帯のボタン)。
    pub fn open_original(&self, cx: &mut App) {
        if let Some(url) = self
            .loaded
            .as_ref()
            .and_then(|loaded| loaded.entry.summary.url.clone())
        {
            open_web_url(&url, cx);
        }
    }

    fn highlights(
        text: &str,
        query: &str,
        cx: &App,
    ) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        let style = HighlightStyle {
            background_color: Some(cx.theme().warning.opacity(0.35)),
            ..HighlightStyle::default()
        };
        find_matches(text, query)
            .into_iter()
            .map(|range| (range, style))
            .collect()
    }

    fn render_action_bar(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let theme = cx.theme();
        let summary = self.loaded.as_ref().map(|loaded| &loaded.entry.summary);
        let read = summary.is_some_and(|summary| summary.read);
        let has_url = summary.is_some_and(|summary| summary.url.is_some());
        h_flex()
            .flex_none()
            .h(px(44.))
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .when_some(self.back_label.clone(), |this, label| {
                this.child(
                    Button::new("article-back")
                        .small()
                        .ghost()
                        .icon(IconName::ArrowLeft)
                        .label(label)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ArticleEvent::Back))),
                )
            })
            .child(div().flex_1())
            .when(summary.is_some(), |this| {
                this.child(
                    Button::new("article-toggle-read")
                        .small()
                        .ghost()
                        .icon(if read {
                            IconName::Mail
                        } else {
                            IconName::MailOpen
                        })
                        .label(if read {
                            "未読に戻す"
                        } else {
                            "既読にする"
                        })
                        .tooltip("既読・未読を切り替える (M)")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_read(cx))),
                )
                .child(
                    Button::new("article-open-original")
                        .small()
                        .outline()
                        .icon(IconName::ExternalLink)
                        .label("元の記事を開く")
                        .disabled(!has_url)
                        .tooltip(if has_url {
                            "ブラウザで開く (O)"
                        } else {
                            "元の記事の URL がありません"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.open_original(cx))),
                )
            })
            .into_any_element()
    }
}

impl Render for ArticleView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let action_bar = self.render_action_bar(cx);
        let (Some(loaded), Some(marked)) = (&self.loaded, &self.marked) else {
            let empty = if self.hidden {
                let description = if self.app.read(cx).catalog_status().checked_at.is_none() {
                    "カタログを取り込むと、表示できるソースを確認できます。"
                } else {
                    "成人向けのソースのお知らせです。設定の「成人向けのソースを使う」を入れているときだけ表示します。"
                };
                div().size_full().child(
                    EmptyState::new(IconName::EyeOff, "このお知らせは表示しません")
                        .description(description),
                )
            } else if self.id.is_some() {
                div().size_full()
            } else {
                // 何も開いていない本文の欄は画面でいちばん大きな空きなので、アプリのロゴを置く。
                div()
                    .size_full()
                    .child(EmptyState::with_logo(self.empty_hint.0).description(self.empty_hint.1))
            };
            return v_flex()
                .size_full()
                .when(self.back_label.is_some(), |this| this.child(action_bar))
                .child(empty)
                .into_any_element();
        };
        let summary = &loaded.entry.summary;
        let app = self.app.read(cx);
        let source = app.source(&summary.source_id);
        let name = source.map_or(summary.source_id.clone(), |source| source.name.clone());
        let icon = source.and_then(|source| source.icon.clone());
        let post_tz = source.map_or(chrono_tz::Asia::Tokyo, |source| source.post_timezone());
        let now = Utc::now();
        let badges = app
            .agenda()
            .badges(summary.id, now, &AppState::days(now), &Local);
        let card = loaded
            .schedule
            .clone()
            .filter(ScheduleCard::has_content)
            .map(|schedule| {
                ScheduleCard::new(
                    summary.id,
                    summary.source_id.clone(),
                    schedule,
                    loaded.entry.body_checked_at,
                )
            });
        let title_highlights = Self::highlights(&summary.title, &marked.query, cx);
        let body = if loaded.entry.body_html.trim().is_empty() {
            EmptyState::new(IconName::FileText, "本文はありません")
                .description("元の記事を開いて読んでください。")
                .into_any_element()
        } else {
            v_flex()
                .id(ElementId::NamedInteger("article".into(), summary.id as u64))
                .w_full()
                .gap_2()
                .children(marked.parts.iter().enumerate().map(|(index, part)| {
                    match part {
                        images::Part::Html(html) => TextView::html(
                            ElementId::NamedInteger("article-text".into(), index as u64),
                            html.clone(),
                        )
                        .scrollable(false)
                        .selectable(true)
                        .on_link_click(|url, _, _, cx| {
                            if url.starts_with("mailto:") {
                                cx.open_url(url);
                            } else {
                                open_web_url(url, cx);
                            }
                        })
                        .w_full()
                        .into_any_element(),
                        images::Part::Image(image) => image.render(index, cx).into_any_element(),
                    }
                }))
                .into_any_element()
        };

        let column = v_flex()
            .w_full()
            .max_w(px(COLUMN_MAX_WIDTH))
            .px_6()
            .pt_6()
            .pb_12()
            .gap_5()
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_size(px(13.))
                            .line_height(px(20.))
                            .text_color(theme.muted_foreground)
                            .child(SourceAvatar::new(name.clone(), icon).small())
                            .child(div().font_medium().text_color(theme.foreground).child(name))
                            .child("·")
                            .child(format::full_time(
                                summary.published,
                                summary.first_seen_at,
                                post_tz,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(24.))
                            .line_height(px(34.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(
                                StyledText::new(summary.title.clone())
                                    .with_highlights(title_highlights),
                            ),
                    )
                    .when(!badges.is_empty(), |this| {
                        this.child(h_flex().flex_wrap().gap_1p5().children(
                            badges.into_iter().enumerate().map(|(index, badge)| {
                                ScheduleChip::new(
                                    ElementId::NamedInteger("article-badge".into(), index as u64),
                                    badge,
                                )
                            }),
                        ))
                    }),
            )
            .children(card)
            .child(
                div()
                    .w_full()
                    .text_size(px(16.))
                    .line_height(px(28.))
                    .child(body),
            );

        v_flex()
            .size_full()
            .child(action_bar)
            .when(self.pending.is_some(), |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .gap_2()
                        .px_4()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.muted)
                        .text_sm()
                        .child(Icon::new(IconName::RefreshCw).small())
                        .child(div().flex_1().child("記事が更新されました"))
                        .child(
                            Button::new("article-apply-update")
                                .xsmall()
                                .outline()
                                .label("更新を見る")
                                .on_click(cx.listener(|this, _, _, cx| this.apply_pending(cx))),
                        ),
                )
            })
            .child(
                div()
                    .id("article-frame")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("article-scroll")
                            .size_full()
                            .track_scroll(&self.scroll)
                            .overflow_y_scroll()
                            .child(h_flex().w_full().justify_center().child(column)),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_marks_after_switching_articles_bodies_queries_or_hiding() {
        let html = Arc::new("<p>メンテナンス</p>".to_owned());
        let request = MarkRequest::new(3, &html, "メンテ");
        assert!(request.matches(Some(3), Some(&html), "メンテ"));
        assert!(!request.matches(Some(4), Some(&html), "メンテ"));
        assert!(!request.matches(Some(3), Some(&html), "ナンス"));
        assert!(!request.matches(Some(3), None, "メンテ"));
        assert!(!request.matches(None, None, "メンテ"));
        // 同じ記事を開き直した場合、文字列が同じでも前に開いたときの結果は使わない。
        let reopened = Arc::new((*html).clone());
        assert!(!request.matches(Some(3), Some(&reopened), "メンテ"));
        // 更新を保留中は今読んでいる本文に印を付け、「更新を見る」で切り替えたら捨てる。
        let updated = Arc::new("<p>メンテナンス完了</p>".to_owned());
        assert!(!request.matches(Some(3), Some(&updated), "メンテ"));
    }

    #[test]
    fn reuses_displayed_and_pending_bodies_for_schedule_only_changes() {
        let shown = Arc::new("<p>読んでいる本文</p>".to_string());
        let pending = Arc::new("<p>追記後</p>".to_string());
        let previous = [Some(shown.clone()), Some(pending.clone())];
        let same = reuse_html((*shown).clone(), previous.clone());
        assert!(Arc::ptr_eq(&shown, &same));
        let updated = reuse_html((*pending).clone(), previous);
        assert!(Arc::ptr_eq(&pending, &updated));
    }

    #[test]
    fn opens_once_after_the_latest_marks_are_ready() {
        let mut opening = Opening::Loading;
        // 同じ記事を開き直し、前の印が先に届いても、読み直した本文が出るのを待つ。
        assert!(!opening.finish(Some("予定"), "予定"));
        opening = Opening::Marking;
        assert!(!opening.finish(None, "予定"));
        assert!(!opening.finish(Some("予定"), "延期"));
        assert!(opening.finish(Some("延期"), "延期"));
        assert!(!opening.finish(Some("延期"), "延期"));
    }

    #[test]
    fn background_marks_keep_grapheme_ranges_and_image_order() {
        let html = Arc::new(
            r#"<p>前メンテ後</p><img src="https://example.com/a.png"><p>ﾒﾝﾃ</p>"#.to_owned(),
        );
        let request = MarkRequest::new(3, &html, "メンテ");
        let parts = std::thread::spawn(move || request.parts()).join().unwrap();
        let [
            images::Part::Html(first),
            images::Part::Image(_),
            images::Part::Html(last),
        ] = parts.as_slice()
        else {
            panic!("本文と画像の順序が変わった");
        };
        assert_eq!(first.as_ref(), "<p>前<mark>メンテ</mark>後</p>");
        assert_eq!(last.as_ref(), "<p><mark>ﾒﾝﾃ</mark></p>");
    }

    #[test]
    #[ignore = "本文の強調と分割を一覧の読み込み前に行っていた時間と、現在の依頼の準備時間を比べる"]
    fn measure_article_search_preparation() {
        use std::hint::black_box;
        use std::time::Instant;

        for (label, paragraph, count) in [
            ("短文", "<p>メンテナンスのお知らせ</p>", 1),
            ("長文", "<p>メンテナンスのお知らせ</p>", 4_000),
            (
                "画像あり",
                r#"<p>メンテナンスのお知らせ</p><p><img src="https://example.com/a.png"></p>"#,
                4_000,
            ),
        ] {
            let html = Arc::new(paragraph.repeat(count));
            let mut before = Vec::new();
            let mut after = Vec::new();
            for iteration in 0..9 {
                let start = Instant::now();
                let previous = images::parts(&mark_html(black_box(html.as_str()), "メンテ"));
                let blocking = start.elapsed();
                let start = Instant::now();
                let request = MarkRequest::new(3, black_box(&html), "メンテ");
                let prepare = start.elapsed();
                assert_eq!(request.parts().len(), previous.len());
                if iteration >= 2 {
                    before.push(blocking);
                    after.push(prepare);
                }
            }
            before.sort_unstable();
            after.sort_unstable();
            println!(
                "{label} 従来の同期処理 {:?}、一覧の読み込み開始後の依頼準備 {:?}（描画・タスクの起動を除く）",
                before[3], after[3]
            );
        }
    }

    #[test]
    fn displays_line_breaks_in_saved_articles_when_requested_by_the_source() {
        let body = BodySpec {
            newlines_to_br: true,
            ..BodySpec::default()
        };
        let saved = "<p><img src=\"https://example.com/banner.png#wide\"></p><div>\r\n告知\r\n\r\n【開催期間】\r\n本日から\r\n</div>";
        assert_eq!(
            article_html(saved, display_options(&body)),
            "<p><img src=\"https://example.com/banner.png\"></p><div>告知<br><br>【開催期間】<br>本日から</div>"
        );
        assert!(article_html(saved, CleanOptions::default()).contains("告知\r\n\r\n【開催期間】"));
    }
}
