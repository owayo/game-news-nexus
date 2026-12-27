//! 画面全体で共有する状態。設定・カタログ・使うソース・取得状況・未読数・予定の表を持つ。

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use anyhow::{Result, bail};
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use gnn_core::agenda::{self, Agenda, Day, DayEntry, Days, SourceMark};
use gnn_core::catalog::{Catalog, ResolvedSource, SourceOrigin};
use gnn_core::config::LocalSourceFile;
use gnn_core::source::Channel;
use gnn_core::store::EntryCounts;
use gnn_core::{AppSettings, FetchRun, RunStatus, SourceConfig, SourceState, Subscriptions};
use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, Global, Task};

use crate::services::{AddedEntry, CatalogStatus, ServiceEvent, Services, next_fetch};

/// 画面。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    News,
    /// 今日・明日の予定。
    Agenda,
    Sources,
    Settings,
}

/// ウィンドウを開き直したときに戻す画面の状態 (起動しているあいだだけ覚える)。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewMemory {
    pub page: Page,
    /// ニュースで絞り込んでいるゲーム。
    pub news_filter: Option<String>,
    /// ニュースを予定で絞る条件。
    pub news_schedule: Option<gnn_core::agenda::ScheduleFilter>,
    /// ニュースで開いていた記事。
    pub news_selected: Option<i64>,
}

/// 短い間に届いた取得完了や既読の知らせをまとめる。最初の知らせからの待ち時間は延ばさない。
const COUNT_COALESCE: StdDuration = StdDuration::from_millis(50);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CountRefresh {
    entries: bool,
    history: bool,
}

impl CountRefresh {
    const ENTRIES: Self = Self {
        entries: true,
        history: false,
    };
    const HISTORY: Self = Self {
        entries: false,
        history: true,
    };
    const ALL: Self = Self {
        entries: true,
        history: true,
    };
}

/// 件数と取得状況は一度に 1 回だけ読む。読み始めた後に来た知らせは次の回にまとめる。
#[derive(Default)]
struct CountQueue {
    active: bool,
    pending: CountRefresh,
}

impl CountQueue {
    /// 待つタスクを新しく始めるときだけ true。
    fn request(&mut self, request: CountRefresh) -> bool {
        self.pending.entries |= request.entries;
        self.pending.history |= request.history;
        !std::mem::replace(&mut self.active, true)
    }

    fn start(&mut self) -> CountRefresh {
        std::mem::take(&mut self.pending)
    }

    /// 読んでいる間に変わったものは古い結果を使わず、次の回で反映する。
    fn finish(&mut self, loaded: CountRefresh) -> CountRefresh {
        self.active = self.pending.entries || self.pending.history;
        CountRefresh {
            entries: loaded.entries && !self.pending.entries,
            history: loaded.history && !self.pending.history,
        }
    }
}

/// 予定の表を読み直す知らせが続いたときに、まとめるために待つ時間。
const AGENDA_COALESCE: StdDuration = StdDuration::from_millis(300);
/// 予定の状態が変わる時刻を待つ間隔の上限。これより長く待たず、日付の変わり目と
/// スリープからの復帰 (時刻の飛び) を確かめる。
const CLOCK_MAX_WAIT: StdDuration = StdDuration::from_secs(60);
const CLOCK_MIN_WAIT: StdDuration = StdDuration::from_millis(500);
/// 待った時間よりこれ以上時刻が進んでいたら、スリープから戻ったとみなす。
const RESUME_SLACK: Duration = Duration::seconds(30);

const APP_UPDATE_INTERVAL: StdDuration = StdDuration::from_secs(24 * 60 * 60);

#[derive(Debug, Default)]
pub enum AppUpdateStatus {
    #[default]
    Unchecked,
    Checking,
    UpToDate,
    Available(String),
    Failed(String),
}

/// 画面へ知らせる変化。
#[derive(Debug, Clone)]
pub enum AppEvent {
    /// 記事が増えた・変わった・既読になった。一覧を読み直す。
    EntriesChanged,
    /// 巡回で新着があった。
    NewEntries(Vec<AddedEntry>),
    /// 予定の表を読み直した。予定の開始・終了の時刻・日付の変わり目・スリープからの復帰でも
    /// 読み直す。一覧の並び (今日・明日の予定) とバッジを計算し直す。
    AgendaChanged,
    /// 記事の既読・未読が変わった (どの画面で変えても、ほかの画面の表示を合わせる)。
    ReadChanged { ids: Vec<i64>, read: bool },
}

/// 予定表を差し替えると、そこから作った今日・明日の一覧も一緒に破棄する。
#[derive(Default)]
struct AgendaView {
    agenda: Arc<Agenda>,
    today: RefCell<Option<Rc<DayList>>>,
    tomorrow: RefCell<Option<Rc<DayList>>>,
}

pub(crate) struct DayList {
    pub entries: Vec<DayEntry>,
    count: usize,
    valid: Range<DateTime<Utc>>,
}

impl AgendaView {
    fn new(agenda: Agenda) -> Self {
        Self {
            agenda: Arc::new(agenda),
            today: RefCell::default(),
            tomorrow: RefCell::default(),
        }
    }

    /// サイドバーと予定画面で同じ行を使う。スリープ復帰などで時計の通知より描画が先に来ても、
    /// 状態の変わり目や日付をまたいだ一覧は使わない。
    fn day(&self, day: Day, now: DateTime<Utc>, tz: &impl chrono::TimeZone) -> Rc<DayList> {
        let mut cached = match day {
            Day::Today => self.today.borrow_mut(),
            Day::Tomorrow => self.tomorrow.borrow_mut(),
        };
        if let Some(list) = cached.as_ref()
            && list.valid.contains(&now)
        {
            return list.clone();
        }
        let days = Days::at(now, tz);
        let entries = self.agenda.day_entries(day, now, &days, tz);
        let list = Rc::new(DayList {
            count: entries.iter().filter(|entry| entry.counts()).count(),
            entries,
            valid: now..next_clock_tick(self.agenda.next_boundary(now), days.today.end),
        });
        *cached = Some(list.clone());
        list
    }
}

/// ソースを入れ替えるまで有効な、各一覧の中での位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceRow {
    Source { index: usize, enabled: bool },
    Unavailable { index: usize, adult: bool },
    Broken(usize),
}

struct SourceName {
    row: SourceRow,
    name: String,
    id: String,
    group: String,
}

/// ソース画面とサイドバーの表示順。未読数や取得状況は描画時に読む。
pub struct SourceOrder {
    rows: Vec<SourceName>,
    /// サイドバーに出すゲームの、sources 内の位置。
    pub games: Vec<usize>,
}

impl SourceOrder {
    pub fn new(sources: &[ResolvedSource], catalog: &Catalog, local: &[LocalSourceFile]) -> Self {
        let mut rows = Vec::with_capacity(sources.len() + catalog.unavailable().len());
        for (index, source) in sources.iter().enumerate() {
            let group = source
                .group
                .as_deref()
                .map_or("手元", |id| catalog.group_name(id));
            rows.push(SourceName {
                row: SourceRow::Source {
                    index,
                    enabled: source.enabled,
                },
                name: source.config.name.to_lowercase(),
                id: source.id().to_lowercase(),
                group: group.to_lowercase(),
            });
        }
        for (index, entry) in catalog.unavailable().iter().enumerate() {
            rows.push(SourceName {
                row: SourceRow::Unavailable {
                    index,
                    adult: entry.adult,
                },
                name: entry.name.to_lowercase(),
                id: entry.id.to_lowercase(),
                group: catalog.group_name(&entry.group).to_lowercase(),
            });
        }
        for (index, file) in local.iter().enumerate() {
            if file.source.is_err() {
                let id = file.id.to_lowercase();
                rows.push(SourceName {
                    row: SourceRow::Broken(index),
                    name: format!("{id}.yaml"),
                    id,
                    group: "手元".into(),
                });
            }
        }
        rows.sort_by(|a, b| a.name.cmp(&b.name));
        let games = rows
            .iter()
            .filter_map(|entry| match entry.row {
                SourceRow::Source {
                    index,
                    enabled: true,
                } if sources[index].config.channel == Channel::News => Some(index),
                _ => None,
            })
            .collect();
        Self { rows, games }
    }

    /// 検索語は入力時に小文字にしてある。壊れたファイルの拡張子は並べ替えにだけ使う。
    pub fn matching(&self, query: &str) -> impl Iterator<Item = SourceRow> {
        self.rows
            .iter()
            .filter(move |entry| {
                query.is_empty()
                    || entry.id.contains(query)
                    || entry.group.contains(query)
                    || (!matches!(entry.row, SourceRow::Broken(_)) && entry.name.contains(query))
            })
            .map(|entry| entry.row)
    }
}

pub struct AppState {
    services: Services,
    settings: AppSettings,
    pub app_update: AppUpdateStatus,
    /// 使うソース。off のものも含む。
    sources: Vec<ResolvedSource>,
    source_order: OnceCell<SourceOrder>,
    /// 使わない成人向けのソース。記事を開く・通知するときにも隠す。
    hidden: BTreeSet<String>,
    catalog: Arc<Catalog>,
    catalog_status: CatalogStatus,
    subscriptions: Subscriptions,
    local_files: Vec<LocalSourceFile>,
    states: HashMap<String, SourceState>,
    /// ソースごとの保存済みの記事数と未読数 (お知らせ)。
    entry_counts: HashMap<String, EntryCounts>,
    count_queue: CountQueue,
    /// ソースごとの最後の取得の記録。
    last_runs: HashMap<String, FetchRun>,
    view: ViewMemory,
    running: HashSet<String>,
    last_cycle_at: Option<DateTime<Utc>>,
    /// 次にウィンドウを開いたときに知らせること。
    notice: Option<String>,
    /// on のお知らせのソースの予定の表 (今の前後の範囲)。一覧のバッジと並び、サイドバーの印に使う。
    agenda_view: AgendaView,
    /// ソースごとのサイドバーの印 (予定の表と今の時刻から計算したもの)。
    marks: HashMap<String, SourceMark>,
    agenda_loading: bool,
    /// 読み込み中に、もう一度読み直す知らせが来た。
    agenda_dirty: bool,
    agenda_task: Task<()>,
    clock: Task<()>,
}

impl EventEmitter<AppEvent> for AppState {}

struct GlobalAppState(Entity<AppState>);

impl Global for GlobalAppState {}

impl AppState {
    pub fn init(services: Services, cx: &mut App) -> Entity<Self> {
        let state = cx.new(|cx| {
            let mut state = Self {
                settings: services.settings(),
                app_update: AppUpdateStatus::default(),
                sources: services.sources(),
                source_order: OnceCell::new(),
                hidden: services.hidden_sources(),
                catalog: services.catalog(),
                catalog_status: services.catalog_status(),
                subscriptions: services.subscriptions(),
                local_files: services.local_files(),
                services,
                states: HashMap::new(),
                entry_counts: HashMap::new(),
                count_queue: CountQueue::default(),
                last_runs: HashMap::new(),
                view: ViewMemory::default(),
                running: HashSet::new(),
                last_cycle_at: None,
                notice: None,
                agenda_view: AgendaView::default(),
                marks: HashMap::new(),
                agenda_loading: false,
                agenda_dirty: false,
                agenda_task: Task::ready(()),
                clock: Task::ready(()),
            };
            state.refresh_counts(CountRefresh::ALL, cx);
            state.reload_agenda(cx);
            cx.spawn(async move |this, cx| {
                while this.update(cx, Self::check_app_update).is_ok() {
                    cx.background_executor().timer(APP_UPDATE_INTERVAL).await;
                }
            })
            .detach();
            state
        });
        // スリープから戻ったら、新着がなくても予定の状態 (メンテ中かなど) を計算し直す。
        let weak = state.downgrade();
        cx.on_system_wake(move |cx| {
            let _ = weak.update(cx, |state, cx| state.reload_agenda(cx));
        })
        .detach();
        cx.set_global(GlobalAppState(state.clone()));
        state
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalAppState>().0.clone()
    }

    pub fn services(&self) -> &Services {
        &self.services
    }

    pub fn set_notice(&mut self, notice: String) {
        self.notice = Some(notice);
    }

    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    /// 使わない成人向けのソースの記事は、通知や前に開いていた記事からも直接開かない。
    /// カタログを取り込むまでは、公開区分を確認できないソースの記事も隠す。
    pub fn hides(&self, source_id: &str) -> bool {
        self.hidden.contains(source_id)
            || (self.catalog_status.checked_at.is_none() && self.source(source_id).is_none())
    }

    /// 成人向けのソースを使うか変える (同意した時刻。`None` で使わない)。切るときは、保存に
    /// 失敗しても先に使うのをやめる ([`Services::set_adult_consent`])。
    pub fn set_adult_consent(
        &mut self,
        consented_at: Option<DateTime<Utc>>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let result = self.services.set_adult_consent(consented_at);
        self.settings = self.services.settings();
        self.reload_sources(cx);
        result
    }

    /// 使うソース。off のものも含む。
    pub fn sources(&self) -> &[ResolvedSource] {
        &self.sources
    }

    pub fn source_order(&self) -> &SourceOrder {
        self.source_order
            .get_or_init(|| SourceOrder::new(&self.sources, &self.catalog, &self.local_files))
    }

    /// on のソースの定義。
    pub fn enabled_sources(&self) -> impl Iterator<Item = &SourceConfig> {
        self.sources
            .iter()
            .filter(|source| source.enabled)
            .map(|source| &source.config)
    }

    /// on のソースの ID。`channel` で絞る。
    pub fn enabled_ids(&self, channel: Channel) -> Vec<String> {
        self.enabled_sources()
            .filter(|source| source.channel == channel)
            .map(|source| source.id.clone())
            .collect()
    }

    pub fn resolved(&self, id: &str) -> Option<&ResolvedSource> {
        self.sources.iter().find(|source| source.id() == id)
    }

    /// ソースの定義 (購読の上書きを反映したもの)。on/off は問わない。
    pub fn source(&self, id: &str) -> Option<&SourceConfig> {
        self.resolved(id).map(|source| &source.config)
    }

    pub fn catalog(&self) -> &Arc<Catalog> {
        &self.catalog
    }

    pub fn catalog_status(&self) -> &CatalogStatus {
        &self.catalog_status
    }

    pub fn local_icon(&self, id: &str) -> Option<&str> {
        let key = self
            .resolved(id)
            .map_or(id, |source| &source.subscription_id);
        self.subscriptions.get(key)?.icon.as_deref()
    }

    /// 手元の定義のファイル。読めないものも含む。
    pub fn local_files(&self) -> &[LocalSourceFile] {
        &self.local_files
    }

    pub fn local_file(&self, id: &str) -> Option<&LocalSourceFile> {
        self.local_files.iter().find(|file| file.id == id)
    }

    pub fn state_of(&self, id: &str) -> Option<&SourceState> {
        self.states.get(id)
    }

    pub fn is_running(&self, id: &str) -> bool {
        self.running.contains(id)
    }

    pub fn running_count(&self) -> usize {
        self.running.len()
    }

    pub fn last_cycle_at(&self) -> Option<DateTime<Utc>> {
        self.last_cycle_at
    }

    pub fn unread(&self, channel: Channel, source_id: &str) -> usize {
        match channel {
            Channel::News => self
                .entry_counts
                .get(source_id)
                .map_or(0, |counts| counts.unread),
        }
    }

    /// 保存済みの記事の数 (お知らせ)。
    pub fn entry_count(&self, source_id: &str) -> usize {
        self.entry_counts
            .get(source_id)
            .map_or(0, |counts| counts.total)
    }

    /// 最後の取得の記録。
    pub fn last_run(&self, source_id: &str) -> Option<&FetchRun> {
        self.last_runs.get(source_id)
    }

    /// ウィンドウを開き直したときに戻す画面の状態。
    pub fn view(&self) -> &ViewMemory {
        &self.view
    }

    /// 画面の状態を覚える (画面に知らせない)。
    pub fn remember_view(&mut self, edit: impl FnOnce(&mut ViewMemory)) {
        edit(&mut self.view);
    }

    /// 今日に関係する予定の件数 (終わった・中止・延期を除く)。
    pub fn today_count(&self) -> usize {
        self.day_list(Day::Today, Utc::now()).count
    }

    pub(crate) fn day_list(&self, day: Day, now: DateTime<Utc>) -> Rc<DayList> {
        self.agenda_view.day(day, now, &Local)
    }

    /// on のソースの未読の合計。
    pub fn unread_total(&self, channel: Channel) -> usize {
        self.enabled_sources()
            .filter(|source| source.channel == channel)
            .map(|source| self.unread(channel, &source.id))
            .sum()
    }

    /// 失敗している on のソースの数。
    pub fn failing_count(&self) -> usize {
        self.enabled_sources()
            .filter(|source| {
                self.states
                    .get(&source.id)
                    .is_some_and(|state| state.last_status == Some(RunStatus::Failed))
            })
            .count()
    }

    /// 次に取得が回ってくる時刻。
    pub fn next_due(&self) -> Option<DateTime<Utc>> {
        self.enabled_sources()
            .map(|source| {
                next_fetch(
                    self.settings.interval_for(source),
                    self.state_of(&source.id),
                )
                .map_or_else(Utc::now, |next| next.at)
            })
            .min()
    }

    /// 既読変更では取得履歴を、記事に変化のない取得では記事数を読み直さない。
    fn refresh_counts(&mut self, request: CountRefresh, cx: &mut Context<Self>) {
        if !self.count_queue.request(request) {
            return;
        }
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(COUNT_COALESCE).await;
                let Ok(request) = this.update(cx, |this, _| this.count_queue.start()) else {
                    return;
                };
                let services = services.clone();
                let loaded = cx
                    .background_spawn(async move {
                        services.with_store(|store| -> Result<_> {
                            let counts = request
                                .entries
                                .then(|| store.entry_and_unread_counts(Channel::News))
                                .transpose()?;
                            let history = if request.history {
                                Some((store.source_states()?, store.last_runs()?))
                            } else {
                                None
                            };
                            Ok((counts, history))
                        })
                    })
                    .await;
                let again = this.update(cx, |this, cx| {
                    let current = this.count_queue.finish(request);
                    match loaded {
                        Ok((counts, history)) => {
                            if current.entries
                                && let Some(counts) = counts
                            {
                                this.entry_counts = counts;
                            }
                            if current.history
                                && let Some((states, runs)) = history
                            {
                                this.states = states;
                                this.last_runs = runs;
                            }
                            if current.entries || current.history {
                                cx.notify();
                            }
                        }
                        Err(err) => tracing::error!("取得状況を読めません: {err:#}"),
                    }
                    this.count_queue.active
                });
                if !matches!(again, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// 記事の既読・未読を変える。画面にはすぐ知らせ、ストアにはあとで書く。
    pub fn set_read(&mut self, ids: Vec<i64>, read: bool, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        cx.emit(AppEvent::ReadChanged {
            ids: ids.clone(),
            read,
        });
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    services.with_store(|store| -> Result<()> {
                        let now = Utc::now();
                        for id in &ids {
                            store.set_read(*id, read, now)?;
                        }
                        Ok(())
                    })
                })
                .await;
            if let Err(err) = result {
                tracing::error!("既読を変えられません: {err:#}");
            }
            let _ = this.update(cx, |this, cx| {
                this.refresh_counts(CountRefresh::ENTRIES, cx)
            });
        })
        .detach();
    }

    /// ストアで既読・未読を変えた (一括の既読と、その取り消し) ことを画面に知らせる。
    pub fn read_changed(&mut self, ids: Vec<i64>, read: bool, cx: &mut Context<Self>) {
        if !ids.is_empty() {
            cx.emit(AppEvent::ReadChanged { ids, read });
        }
        self.refresh_counts(CountRefresh::ENTRIES, cx);
    }

    /// 記事が変わったことを知らせる。
    pub fn entries_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_counts(CountRefresh::ALL, cx);
        cx.emit(AppEvent::EntriesChanged);
        self.reload_agenda(cx);
    }

    /// 予定の表 (on のお知らせのソース)。
    pub fn agenda(&self) -> &Arc<Agenda> {
        &self.agenda_view.agenda
    }

    /// サイドバーの印。今メンテナンスの予定の時間内か、今日メンテナンスがあるソースだけ。
    pub fn maintenance_mark(&self, source_id: &str) -> Option<&SourceMark> {
        self.marks.get(source_id)
    }

    /// 予定の表をストアから読み直し、サイドバーの印を計算し直して画面に知らせる。
    ///
    /// 知らせが続いたら少し待ってまとめて読む。読み込み中に呼ばれたら、読み終えてからもう一度読む
    /// (取り込み直後のように知らせが続いても、途中の結果を出しながら最後の状態まで追いつく)。
    pub fn reload_agenda(&mut self, cx: &mut Context<Self>) {
        if self.agenda_loading {
            self.agenda_dirty = true;
            return;
        }
        self.agenda_loading = true;
        let services = self.services.clone();
        let ids = self.enabled_ids(Channel::News);
        self.agenda_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AGENDA_COALESCE).await;
            let now = Utc::now();
            let loaded = cx
                .background_spawn(async move {
                    services.with_store(|store| {
                        store.agenda(
                            Some(&ids),
                            now - agenda::LOAD_BEHIND,
                            now + agenda::LOAD_AHEAD,
                        )
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.agenda_loading = false;
                match loaded {
                    Ok(items) => this.agenda_view = AgendaView::new(Agenda::new(items)),
                    Err(err) => tracing::error!("予定の表を読めません: {err:#}"),
                }
                this.refresh_marks();
                this.clock = Self::spawn_clock(cx);
                cx.emit(AppEvent::AgendaChanged);
                cx.notify();
                if std::mem::take(&mut this.agenda_dirty) {
                    this.reload_agenda(cx);
                }
            });
        });
    }

    fn refresh_marks(&mut self) {
        let now = Utc::now();
        self.marks = self.agenda().marks(now, &Days::at(now, &Local), &Local);
    }

    /// 予定の状態が変わる次の時刻 (開始・終了など) か日付の変わり目を待ち、来たら予定の表を読み直す。
    /// 待った時間より大きく時刻が進んでいたら (スリープから戻った)、そのときも読み直す。
    ///
    /// 日付の変わり目 (端末の地域時刻の 0 時) も、状態が変わる時刻として待つ。完了の報告のないメンテナンスの
    /// 印は日付が変わったら外すので ([`agenda::Moment`])、0 時ちょうどに読み直す (待つ間隔の上限ごとに日付を
    /// 確かめるのは、地域時刻の設定が変わったときなどの備えとして残す)。
    fn spawn_clock(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let started = Utc::now();
            let Ok(boundary) = this.update(cx, |this, _| this.agenda().next_boundary(started))
            else {
                return;
            };
            let next = next_clock_tick(boundary, Self::days(started).today.end);
            let mut last = started;
            loop {
                let now = Utc::now();
                let wait = if next <= now {
                    CLOCK_MIN_WAIT
                } else {
                    (next - now).to_std().unwrap_or(CLOCK_MAX_WAIT)
                }
                .clamp(CLOCK_MIN_WAIT, CLOCK_MAX_WAIT);
                cx.background_executor().timer(wait).await;
                let now = Utc::now();
                let crossed = next <= now;
                let new_day = local_date(now) != local_date(last);
                let resumed =
                    now - last > Duration::from_std(wait).unwrap_or_default() + RESUME_SLACK;
                last = now;
                if crossed || new_day || resumed {
                    // 読み直したら、新しい表で時計を作り直す。
                    let _ = this.update(cx, |this, cx| this.reload_agenda(cx));
                    return;
                }
            }
        })
    }

    /// サービスから使うソースを読み直す。
    fn reload_sources(&mut self, cx: &mut Context<Self>) {
        let enabled_before: Vec<String> = self
            .enabled_sources()
            .map(|source| source.id.clone())
            .collect();
        let hidden_before = std::mem::take(&mut self.hidden);
        self.sources = self.services.sources();
        self.hidden = self.services.hidden_sources();
        self.settings = self.services.settings();
        self.catalog = self.services.catalog();
        self.catalog_status = self.services.catalog_status();
        self.subscriptions = self.services.subscriptions();
        self.local_files = self.services.local_files();
        self.source_order.take();
        let enabled_after: Vec<String> = self
            .enabled_sources()
            .map(|source| source.id.clone())
            .collect();
        if enabled_before != enabled_after || hidden_before != self.hidden {
            // on/off が変わると、一覧に出す記事と予定の表が変わる。隠すソースが変わると、開いている
            // 記事も閉じる (本文の画面が `EntriesChanged` で確かめる)。
            self.entries_changed(cx);
        }
        self.prune_icons(cx);
        cx.notify();
    }

    pub fn handle_service_event(&mut self, event: ServiceEvent, cx: &mut Context<Self>) {
        match event {
            ServiceEvent::FetchStarted { source_id } => {
                self.running.insert(source_id);
                cx.notify();
            }
            ServiceEvent::FetchFinished(summary) => {
                self.running.remove(&summary.source_id);
                cx.notify();
                if summary.changed() {
                    self.entries_changed(cx);
                } else {
                    self.refresh_counts(CountRefresh::HISTORY, cx);
                }
            }
            ServiceEvent::CycleFinished { added, pruned } => {
                self.last_cycle_at = Some(Utc::now());
                self.running = self.services.running();
                cx.notify();
                if pruned > 0 {
                    cx.emit(AppEvent::EntriesChanged);
                    self.reload_agenda(cx);
                }
                // 取得のあとで off にした・使うのをやめた (成人向けのソースの同意を切ったなど) ソースの
                // 新着は知らせない。
                let mut added = added;
                added.retain(|entry| {
                    !self.hides(&entry.source_id)
                        && self
                            .resolved(&entry.source_id)
                            .is_some_and(|source| source.enabled)
                });
                if !added.is_empty() {
                    cx.emit(AppEvent::NewEntries(added));
                }
                self.refresh_counts(CountRefresh::ALL, cx);
            }
            ServiceEvent::ScheduleChanged { sources } => {
                // 画面に出していない (off の) ソースだけなら、読み直さなくてよい。
                let shown = self.enabled_ids(Channel::News);
                if sources.iter().any(|id| shown.contains(id)) {
                    self.reload_agenda(cx);
                }
            }
            ServiceEvent::SourcesChanged => self.reload_sources(cx),
            ServiceEvent::EntriesChanged => self.entries_changed(cx),
            // 画像の読み直しと、ウィンドウの出し入れ・終了は app.rs が受け持つ。
            ServiceEvent::ImagesCached { .. }
            | ServiceEvent::RetryImages(_)
            | ServiceEvent::ImagesDiscarded(_)
            | ServiceEvent::ShowWindow
            | ServiceEvent::Quit => {}
        }
    }

    pub fn update_settings(&mut self, settings: AppSettings, cx: &mut Context<Self>) -> Result<()> {
        self.services.save_settings(settings.clone())?;
        self.settings = settings;
        cx.notify();
        Ok(())
    }

    pub fn check_app_update(&mut self, cx: &mut Context<Self>) {
        if matches!(self.app_update, AppUpdateStatus::Checking) {
            return;
        }
        self.app_update = AppUpdateStatus::Checking;
        cx.notify();
        let result = self.services.check_app_update();
        cx.spawn(async move |this, cx| {
            let Ok(result) = result.await else { return };
            let _ = this.update(cx, |this, cx| {
                this.app_update = match result {
                    Ok(Some(version)) => {
                        if this.services.mark_app_update_notified(&version) {
                            crate::app::notify_app_update(&version, cx);
                        }
                        AppUpdateStatus::Available(version)
                    }
                    Ok(None) => AppUpdateStatus::UpToDate,
                    Err(err) => {
                        tracing::warn!("アプリの更新を確認できません: {err:#}");
                        AppUpdateStatus::Failed(err.to_string())
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// ソースの購読の ID。一般向けの版の代わりに使う成人向けの版は、一般向けの版の購読を使う
    /// ([`ResolvedSource::subscription_id`])。
    fn subscription_id(&self, id: &str) -> String {
        self.resolved(id)
            .map_or_else(|| id.to_string(), |source| source.subscription_id.clone())
    }

    /// ソースを on/off する。
    pub fn set_enabled(&mut self, id: &str, enabled: bool, cx: &mut Context<Self>) -> Result<()> {
        let key = self.subscription_id(id);
        self.services
            .update_subscriptions(|subscriptions| subscriptions.set_enabled(&key, enabled))?;
        self.reload_sources(cx);
        Ok(())
    }

    /// ソースのアイコンを変える。`None` で外す。
    pub fn set_icon(
        &mut self,
        id: &str,
        icon: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let enabled = self.resolved(id).is_some_and(|source| source.enabled);
        let key = self.subscription_id(id);
        self.services.update_subscriptions(|subscriptions| {
            let existed = subscriptions.get(&key).is_some();
            let entry = subscriptions.entry(&key);
            entry.icon = icon;
            // アイコンのために足した購読で、off のソースを on にしない。
            if !existed {
                entry.enabled = enabled;
            }
        })?;
        self.reload_sources(cx);
        Ok(())
    }

    /// 手元のネットワーク (localhost・LAN) への取得を許す。手元の定義だけ。
    pub fn set_allow_private_network(
        &mut self,
        id: &str,
        allow: bool,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        if self
            .resolved(id)
            .is_some_and(|source| source.origin == SourceOrigin::Catalog)
        {
            bail!("カタログのソースは手元のネットワークに取得できません");
        }
        let key = self.subscription_id(id);
        self.services.update_subscriptions(|subscriptions| {
            subscriptions.entry(&key).allow_private_network = allow;
        })?;
        self.reload_sources(cx);
        Ok(())
    }

    /// 手元の定義を保存する。`is_new` なら on にする。
    pub fn save_local_source(
        &mut self,
        id: &str,
        text: &str,
        is_new: bool,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.services.save_local_source(id, text, is_new)?;
        self.reload_sources(cx);
        Ok(())
    }

    /// カタログのソースを、手元で直せるよう写す (上書き)。on/off とアイコンはそのまま。
    pub fn copy_to_local(&mut self, id: &str, cx: &mut Context<Self>) -> Result<()> {
        let Some(entry) = self.catalog.get(id) else {
            bail!("カタログに `{id}` がありません");
        };
        // カタログの中の相対パスの Schema の指定は、手元のファイルでは届かないので URL にする。
        let text: String = entry
            .text
            .lines()
            .map(|line| {
                if line.trim_start().starts_with("# yaml-language-server:") {
                    format!(
                        "# yaml-language-server: $schema={}",
                        gnn_core::config::SCHEMA_URL
                    )
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        self.services.save_local_source(id, &text, false)?;
        self.reload_sources(cx);
        Ok(())
    }

    /// 手元の定義を消す。カタログの上書きならカタログの定義に戻し、手元だけのソースなら
    /// その記事も消す。
    ///
    /// `delete_entries` は利用者が記事も消すと確かめたか。確かめていなければ、手元だけの
    /// ソースになっていても記事は消さない (確認のあとでカタログが変わることがあるため)。
    pub fn delete_local_source(
        &mut self,
        id: &str,
        delete_entries: bool,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let local_only = self.catalog.get(id).is_none();
        self.services.delete_local_source(id)?;
        self.reload_sources(cx);
        if local_only && delete_entries {
            let services = self.services.clone();
            let id = id.to_string();
            cx.spawn(async move |this, cx| {
                let result = cx
                    .background_spawn(async move { services.delete_entries_of(&id) })
                    .await;
                if let Err(err) = result {
                    tracing::error!("ソースの記事を消せません: {err:#}");
                }
                let _ = this.update(cx, |this, cx| this.entries_changed(cx));
            })
            .detach();
        }
        Ok(())
    }

    /// カタログを今すぐ取り込む。
    pub fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        self.catalog_status.checking = true;
        self.services.refresh_catalog();
        cx.notify();
    }

    /// どのソースからも使われなくなったアイコンの画像を消す。
    fn prune_icons(&self, cx: &mut Context<Self>) {
        let icons_dir = self.services.paths().icons_dir();
        let mut in_use = self.subscriptions.icons();
        in_use.extend(
            self.local_files
                .iter()
                .filter_map(|file| file.source.as_ref().ok())
                .filter_map(|source| source.icon.clone()),
        );
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = crate::icons::prune(&icons_dir, &in_use) {
                    tracing::warn!("使っていないアイコンを消せません: {err:#}");
                }
            })
            .detach();
    }

    /// 今すぐ取得する。`None` は on のすべて。
    pub fn fetch_now(&mut self, ids: Option<Vec<String>>, cx: &mut Context<Self>) {
        let targets: Vec<String> = match &ids {
            Some(ids) => ids.clone(),
            None => self
                .enabled_sources()
                .map(|source| source.id.clone())
                .collect(),
        };
        self.running.extend(targets);
        self.services.fetch_now(ids);
        cx.notify();
    }

    /// 表示の地域時刻の今日と明日。
    pub fn days(now: DateTime<Utc>) -> Days {
        Days::at(now, &Local)
    }

    /// 新しいソース ID を作る。`base` が空いていればそのまま使う。
    /// カタログと手元の定義の両方と重ならないようにする。
    pub fn unique_source_id(&self, base: &str) -> String {
        let taken = |id: &str| {
            self.catalog.get(id).is_some()
                || self.local_file(id).is_some()
                || self.resolved(id).is_some()
        };
        if !taken(base) {
            return base.to_string();
        }
        (2..)
            .map(|n| format!("{base}_{n}"))
            .find(|candidate| !taken(candidate))
            .expect("空いている ID")
    }
}

/// 表示の地域時刻の暦日。
fn local_date(at: DateTime<Utc>) -> NaiveDate {
    at.with_timezone(&Local).date_naive()
}

/// 予定の表を次に読み直す時刻。予定の状態が変わる次の時刻 (`boundary`) と、日付の変わり目 (`midnight`。
/// 今日の終わり) の早いほう。
fn next_clock_tick(boundary: Option<DateTime<Utc>>, midnight: DateTime<Utc>) -> DateTime<Utc> {
    boundary.map_or(midnight, |boundary| boundary.min(midnight))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;
    use chrono_tz::Asia::Tokyo;
    use gnn_core::agenda::{AgendaItem, AgendaPeriod, ReportRef, ResolvedMaintenance};
    use gnn_core::schedule::{
        Certainty, Disposition, Period, PeriodKind, Scope, Slot, TimeValue, When, Window, Zone,
    };

    fn jst(day: u32, hour: u32) -> DateTime<Utc> {
        Tokyo
            .with_ymd_and_hms(2026, 12, day, hour, 0, 0)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn time(day: u32, hour: u32) -> Slot<TimeValue> {
        Slot::Value(TimeValue {
            when: When::Instant {
                at: jst(day, hour),
                zone: Zone::Offset(9 * 3600),
            },
            certainty: Certainty::Explicit,
            evidence: Vec::new(),
        })
    }

    fn event(entry_id: i64, start: Slot<TimeValue>, end: Slot<TimeValue>) -> AgendaItem {
        AgendaItem {
            entry_id,
            source_id: "game".into(),
            detail: AgendaPeriod {
                index: 0,
                period: Period {
                    kind: PeriodKind::Event,
                    label: None,
                    window: Window { start, end },
                    changes: Vec::new(),
                    evidence: Vec::new(),
                },
            }
            .into(),
        }
    }

    #[test]
    fn daily_rows_are_shared_until_the_end_or_local_midnight() {
        let view = AgendaView::new(Agenda::new(vec![
            event(1, time(16, 10), time(17, 14)),
            event(2, time(18, 10), time(19, 10)),
        ]));
        let today = |now| view.day(Day::Today, now, &Tokyo);
        let first = today(jst(17, 12));
        let tomorrow = view.day(Day::Tomorrow, jst(17, 12), &Tokyo);
        assert_eq!(first.entries[0].entry_id, 1);
        assert_eq!(tomorrow.entries[0].entry_id, 2);
        assert!(Rc::ptr_eq(&first, &today(jst(17, 13))));
        assert_eq!(today(jst(17, 14)).count, 0);
        assert_eq!(today(jst(18, 0)).entries[0].entry_id, 2);
        // 時計の更新通知が来る前に復帰した場合と、時計が戻った場合。
        assert_eq!(today(jst(20, 8)).count, 0);
        assert_eq!(today(jst(17, 12)).count, 1);
    }

    #[test]
    fn daily_count_matches_folded_rows_when_the_agenda_changes() {
        let now = jst(17, 12);
        let maintenance = |entry_id, disposition, reports| AgendaItem {
            entry_id,
            source_id: "game".into(),
            detail: ResolvedMaintenance {
                index: 0,
                scope: Scope::Unknown,
                disposition,
                planned: Window {
                    start: time(17, 10),
                    end: time(17, 13),
                },
                actual: Window::default(),
                changes: Vec::new(),
                ongoing: None,
                resolved_by: None,
                reports,
            }
            .into(),
        };
        let mut view = AgendaView::new(Agenda::new(vec![
            maintenance(1, Disposition::Scheduled, vec![]),
            maintenance(2, Disposition::Scheduled, vec![]),
        ]));
        let scheduled = view.day(Day::Today, now, &Tokyo);
        assert_eq!(scheduled.entries.len(), 1);
        assert_eq!(scheduled.count, 1);
        view = AgendaView::new(Agenda::new(vec![
            maintenance(
                1,
                Disposition::Completed,
                vec![ReportRef {
                    entry_id: 2,
                    index: 0,
                }],
            ),
            maintenance(2, Disposition::Completed, vec![]),
        ]));
        let completed = view.day(Day::Today, now, &Tokyo);
        assert_eq!(completed.entries.len(), 1);
        assert_eq!(completed.entries[0].entry_id, 1);
        assert_eq!(completed.count, 0);
        assert_eq!(
            completed.count,
            view.agenda.today_count(now, &Days::at(now, &Tokyo), &Tokyo)
        );
    }

    #[test]
    #[ignore = "サイドバーの再描画で日別一覧を作る回数と所要時間を比較する"]
    fn benchmark_today_count() {
        use std::time::Instant;

        let now = jst(17, 12);
        for size in [480, 960, 1920] {
            let view = AgendaView::new(Agenda::new(
                (0..size)
                    .map(|id| event(id, time(17, 15), time(20, 15)))
                    .collect(),
            ));
            let start = Instant::now();
            for _ in 0..20 {
                assert_eq!(
                    view.agenda.today_count(now, &Days::at(now, &Tokyo), &Tokyo),
                    size as usize
                );
            }
            let before = start.elapsed();
            let start = Instant::now();
            let first = view.day(Day::Today, now, &Tokyo);
            assert_eq!(first.count, size as usize);
            for _ in 1..20 {
                assert!(Rc::ptr_eq(&first, &view.day(Day::Today, now, &Tokyo)));
            }
            eprintln!(
                "{size} 記事の一覧作成 20 回 {before:?}、初回作成と再利用 19 回 {:?}",
                start.elapsed()
            );
        }
    }

    #[test]
    fn count_refreshes_coalesce_before_and_during_a_read() {
        let mut queue = CountQueue::default();
        assert!(queue.request(CountRefresh::HISTORY));
        for _ in 1..24 {
            assert!(!queue.request(CountRefresh::HISTORY));
        }
        assert!(!queue.request(CountRefresh::ALL));
        let first = queue.start();
        assert_eq!(first, CountRefresh::ALL);

        // 読み取り中の既読・取り消しは 1 回にまとめ、先に読んだ件数は使わない。
        for _ in 0..10 {
            assert!(!queue.request(CountRefresh::ENTRIES));
        }
        assert_eq!(queue.finish(first), CountRefresh::HISTORY);
        assert!(queue.active);
        let again = queue.start();
        assert_eq!(again, CountRefresh::ENTRIES);
        assert_eq!(queue.finish(again), CountRefresh::ENTRIES);
        assert!(!queue.active);

        // 取得に失敗して記事が変わらなければ、取得状況だけを更新する。
        assert!(queue.request(CountRefresh::HISTORY));
        let history = queue.start();
        assert_eq!(history, CountRefresh::HISTORY);
        assert!(!queue.request(CountRefresh::ALL));
        assert_eq!(queue.finish(history), CountRefresh::default());
        assert_eq!(queue.start(), CountRefresh::ALL);
    }

    #[test]
    fn clock_waits_for_midnight_unless_a_boundary_comes_first() {
        let at = |hour, minute| Utc.with_ymd_and_hms(2026, 12, 17, hour, minute, 0).unwrap();
        // 日本時間の 12/18 0:00。
        let midnight = at(15, 0);
        // 状態が変わる時刻がなくても、日付の変わり目で読み直す (完了の報告のないメンテナンスの印を外す)。
        assert_eq!(next_clock_tick(None, midnight), midnight);
        assert_eq!(next_clock_tick(Some(at(10, 30)), midnight), at(10, 30));
        // 日付の変わり目より後の区切り (終了予定の 12 時間後など) は、0 時に読み直してから待ち直す。
        assert_eq!(next_clock_tick(Some(at(20, 0)), midnight), midnight);
    }
}
