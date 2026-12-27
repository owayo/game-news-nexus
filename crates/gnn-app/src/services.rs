//! アプリ全体で 1 つのサービス。設定・カタログ・購読・ストア・取得エンジンを持ち、
//! 常駐の定期取得とカタログの取り込みを回す。
//!
//! 取得は画面とは独立した tokio ランタイムで動き、結果は [`ServiceEvent`] として
//! 画面側へ送る。ウィンドウを閉じてトレイに入っていても取得は続く。
//!
//! 予定の読み取り (`gnn-schedule`) も同じランタイムで回す。保存済みの記事のうち読み直しが要るもの
//! (未解析・抽出器が新しい・本文が変わった・ソースの地域時刻が変わった) を少しずつ取り出し、
//! ストアのロックを外して読み、記事の版を照合して保存する。
//!
//! 終わるときは [`Services::shutdown`] で止める。止める合図を立てると、新しい処理 (定期取得・カタログの
//! 取り込み・予定の読み取り・巡回のあとの片付け) を始めず、取得の通信を取り消す。始まっているストアへの
//! 書き込みは途中で切らずに終わるまで待ち、そのあとストアを閉じる。runtime の上の処理はすべて
//! [`Services::spawn`] (と `blocking`) で始め、終わるときに待つ処理として数える。

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use chrono_tz::Tz;
use futures::StreamExt as _;
use gnn_core::agenda::{self, AgendaDetail, Resolution, SourceSchedule};
use gnn_core::catalog::{
    Adopted, CATALOG_READER_VERSION, CATALOG_URL, Catalog, ResolvedSource, hidden_adult_sources,
    resolve,
};
use gnn_core::config::{CachedFile, CatalogCache, LocalSourceFile};
use gnn_core::image_ref;
use gnn_core::source::Channel;
use gnn_core::store::{AnalysisCursor, NewEntry};
use gnn_core::{
    AnalysisInput, AnalysisResult, AppPaths, AppSettings, ConfigStore, EntryDraft, FetchRun,
    ImageHolder, ImageIdentity, RunStatus, SourceConfig, SourceState, Store, Subscriptions,
};
use gnn_fetch::image_cache::{ImageFetchError, Refreshed};
use gnn_fetch::{
    CatalogFetch, CatalogFiles, Engine, HttpFetcher, HttpOptions, ImageCache, NetworkPolicy,
    RecheckMiss, RunInput, RunOutput,
};
use parking_lot::{Mutex, RwLock};
use tokio::sync::{Notify, Semaphore, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::image_recovery::{RecoveryBatch, RecoveryItem, RecoveryQueue};

/// 定期取得の判定をする間隔。
const TICK: StdDuration = StdDuration::from_secs(60);
/// 投稿からこの時間内の記事は、毎回詳細を取り直す (追記に追いつくため)。
/// 予定の時間が近いメンテナンスの記事は、投稿からの時間によらず取り直す (`agenda::needs_recheck`)。
const RECHECK_HOURS: i64 = 48;
/// 1 回にまとめて予定を読む記事の数。読むあいだはストアのロックを外す。
const ANALYSIS_BATCH: usize = 48;
/// 最初の 1 回を表示したあと、同じソースの予定表を作り直す回数を抑えるためにまとめる上限。
const ANALYSIS_BATCHES_PER_SAVE: usize = 4;
/// カタログを取り込み直す間隔。
const CATALOG_REFRESH_HOURS: i64 = 24;
/// 初回の取り込みに失敗したときの再試行の間隔。
const CATALOG_FIRST_RETRY_MINUTES: i64 = 5;
/// 1 つのソースの取得にかけてよい時間。
const FETCH_TIMEOUT: StdDuration = StdDuration::from_secs(300);
/// 画像キャッシュの上限。
const IMAGE_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
/// 画像キャッシュを残す日数。
const IMAGE_CACHE_DAYS: u64 = 180;
/// 1 枚の画像の上限。
pub const MAX_IMAGE_BYTES: usize = 15 * 1024 * 1024;
/// 終わるときに、動いている処理とストアへの書き込みを待つ上限。macOS は
/// `applicationWillTerminate` の中で待つので長くしない (`--quit` を呼ぶインストーラーは 10 秒待つ)。
pub const SHUTDOWN_TIMEOUT: StdDuration = StdDuration::from_secs(3);
/// 終わるときにストアを閉じたあとの、ストアの処理の誤り。
const STORE_CLOSED: &str = "終了の処理でストアを閉じたため、使えません";
/// 取得で見た画像の参照 (`url_identity.images`) を、配信元で確かめ直すまでの時間。参照は鍵が変わらないので、
/// 配信元が同じパスの画像を差し替えても、確かめ直さないと古い画像を出し続ける。
const IMAGE_REVALIDATE_AFTER: StdDuration = StdDuration::from_secs(24 * 3600);
/// 1 回の取得で確かめ直す画像の上限。残りは次の取得で確かめる。
const IMAGE_REVALIDATE_LIMIT: usize = 32;
/// 1 回の取得で確かめ直す画像の大きさの上限 (検証子のない配信元では、確かめ直すたびに全部を取る)。
const IMAGE_REVALIDATE_BYTES: u64 = 64 * 1024 * 1024;
/// 確かめ直しに失敗した画像を、次に確かめるまでの時間 (続けて失敗すると倍にし、[`IMAGE_RETRY_MAX`] まで)。
const IMAGE_RETRY_BASE: StdDuration = StdDuration::from_secs(30 * 60);
const IMAGE_RETRY_MAX: StdDuration = StdDuration::from_secs(24 * 3600);
/// 先読みで同時に取る画像の数。
const IMAGE_PREFETCH_CONCURRENCY: usize = 4;
/// 定期・手動の取得を合わせて先読みを引き受ける枚数 (通信中も含む)。
const IMAGE_PREFETCH_LIMIT: usize = 1024;
/// 取得 URL で取れなかった本文の画像を取り直すときに、詳細を取り直す記事の数 (画像ごと)。
const RECOVERY_HOLDERS_PER_IMAGE: usize = 3;
/// 取り直し 1 回で、詳細を取り直す記事の数の上限。
const RECOVERY_RECHECK_LIMIT: usize = 10;
/// 取り直しても新しい取得 URL で取れない画像がこの数だけ重なったら、そのソースの取り直しを休む。
const RECOVERY_PAUSE_AFTER: usize = 2;
/// 取り直しを休む時間。
const RECOVERY_PAUSE: StdDuration = StdDuration::from_secs(3600);

/// サービスから画面への知らせ。
#[derive(Debug, Clone)]
pub enum ServiceEvent {
    FetchStarted {
        source_id: String,
    },
    FetchFinished(FetchSummary),
    /// 記事の移行や整理を終えた。一覧と予定を読み直す。
    EntriesChanged,
    /// 1 回の巡回が終わった。新着を通知に使う。`pruned` は保存期間を過ぎて消した記事の数。
    CycleFinished {
        added: Vec<AddedEntry>,
        pruned: usize,
    },
    /// カタログ・購読・手元の定義が変わり、使うソースが変わった。
    SourcesChanged,
    /// 予定の表が変わった (読み取りの結果を保存した・記事が消えて突き合わせを作り直した)。
    /// `sources` は表を作り直したソース。新着とは別の知らせで、既読や並びの時刻は変わっていない。
    ScheduleChanged {
        sources: Vec<String>,
    },
    /// 画像キャッシュに画像を入れた (先読み・取り直し) か、配信元で差し替わっていたので入れ直した
    /// (確かめ直し)。値はキャッシュの鍵 (画像の参照か URL)。画面は、失敗を覚えている画像を読み直し、
    /// 入れ直した画像は表示できていても読み直す。
    ImagesCached {
        available: Vec<String>,
        changed: Vec<String>,
    },
    /// 画面の HTTP クライアントが、一時的に取れなかった画像を読み直す時刻になった (値は画面が求めた URI と
    /// 予約の番号)。
    RetryImages(Vec<(String, u64)>),
    /// 画面の HTTP クライアントが、gpui が読めなかったキャッシュの画像 (確かめていないもの) を捨てた (値は
    /// キャッシュの鍵)。画面は、覚えている失敗を消して読み直させる (キャッシュにないので取り直す)。
    ImagesDiscarded(Vec<String>),
    /// 2 つ目に起動されたアプリやトレイからの「ウィンドウを出して」。
    ShowWindow,
    /// トレイからの「終了」と、`--quit` で起動されたアプリからの終了の依頼 (instance.rs)。
    Quit,
}

#[derive(Debug, Clone)]
pub struct FetchSummary {
    pub source_id: String,
    pub status: RunStatus,
    pub message: Option<String>,
    pub listed: usize,
    pub added: usize,
    pub updated: usize,
    /// 一覧から消えて削除した記事の数 (新作・近日リリース)。
    pub removed: usize,
}

impl FetchSummary {
    /// 記事が増えたり変わったり消えたりしたか。
    pub fn changed(&self) -> bool {
        self.added > 0 || self.updated > 0 || self.removed > 0
    }
}

/// 新しく保存された記事。
#[derive(Debug, Clone)]
pub struct AddedEntry {
    pub entry_id: i64,
    /// 取得したソース。通知する前に、今も使っているかを確かめる。
    pub source_id: String,
    pub source_name: String,
    pub channel: Channel,
    pub title: String,
}

/// カタログの取り込みの状況。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogStatus {
    /// 取り込んだ版 (コミットの SHA など)。
    pub revision: Option<String>,
    /// 最後に取り込みを確かめた時刻。まだ取得できていなければ `None`。
    pub checked_at: Option<DateTime<Utc>>,
    /// 取り込み中か。
    pub checking: bool,
    /// 直前の取り込みの誤り。
    pub error: Option<String>,
}

/// 取得先の制限と秘密の値の扱いを、ソースの出どころから決める。
pub fn fetch_permissions(source: &ResolvedSource) -> (NetworkPolicy, bool) {
    let network = if source.allow_private_network {
        NetworkPolicy::Any
    } else {
        NetworkPolicy::PublicOnly
    };
    (network, !source.origin.is_catalog())
}

#[derive(Clone)]
pub struct Services(Arc<Inner>);

/// 取得用の tokio のランタイム。落とすときに、残っている処理を待たない。
///
/// 終わるときに待つのは [`Services::shutdown`] が期限を決めて行う。`Runtime` をそのまま落とすと、
/// 動いているブロッキングの処理 (待たないと決めた画像の掃除・取り消したカタログの読み込み・期限を
/// 過ぎた書き込み) が終わるまで待ち続け、runtime のスレッドの上で落とすと panic する。
struct FetchRuntime(Option<tokio::runtime::Runtime>);

impl std::ops::Deref for FetchRuntime {
    type Target = tokio::runtime::Runtime;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("ランタイムは落とすときまである")
    }
}

impl Drop for FetchRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

/// 止める合図のあとなので、ストアの処理を始めなかった ([`Services::blocking`])。
/// 終わる途中のことなので、誤りとして記録しない。
#[derive(Debug)]
struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("終了の途中のため、ストアの処理を始めませんでした")
    }
}

impl std::error::Error for Stopped {}

fn is_stopped(err: &anyhow::Error) -> bool {
    err.is::<Stopped>()
}

/// テストで競合の順番を決めるため、処理を止めて待たせる場所 (`Services::pause`)。どれもその処理の直前。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pause {
    /// `spawn` が止める合図を確かめたあと、処理を数える前 (受け付けの中)。
    Register,
    /// `blocking` がストアのロックを取りに行く前。
    StoreLock,
    /// 書き出し用の接続を開いたあと、ファイルに書き始める前。
    LegacyExport,
    /// `shutdown` がストアを閉じる前 (閉じる係の中)。
    Close,
}

#[cfg(test)]
type PauseHook = Arc<dyn Fn(Pause) + Send + Sync>;

#[cfg(test)]
type PrefetchProbe = (flume::Sender<String>, flume::Receiver<()>);

/// 取得中の印 (`Inner::running`)。落とすと外す (取り消したとき・始めなかったときも残らない)。
struct Running {
    services: Services,
    id: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.services.0.running.lock().remove(&self.id);
    }
}

struct Inner {
    config: ConfigStore,
    runtime: FetchRuntime,
    /// 終わるときに閉じて `None` にする ([`Services::shutdown`])。
    store: Mutex<Option<Store>>,
    /// 手動と定期の巡回が重なっても、古い内容で後から上書きしない。
    legacy_export: Mutex<()>,
    engine: Engine,
    images: ImageCache,
    events: flume::Sender<ServiceEvent>,
    shared: RwLock<Shared>,
    running: Mutex<HashSet<String>>,
    /// 同時に取得するソースの数を、手動の取得と定期の取得をまとめて抑える。
    permits: Mutex<(usize, Arc<Semaphore>)>,
    /// 取り直しを含め、どのソースからの画像も同じ通信枠を使う。
    image_permits: Semaphore,
    /// 先読みを引き受けた画像。別の巡回やソースが同じ鍵を重ねて並べないようにする。
    prefetch_keys: Mutex<HashSet<String>>,
    prefetch_released: Notify,
    #[cfg(test)]
    prefetch_probe: RwLock<Option<PrefetchProbe>>,
    wake: Notify,
    /// 使うソースを決め直すたびに進める。取得中のソースが外れたら取り消すために見る
    /// ([`Services::source_removed`])。
    sources_version: tokio::sync::watch::Sender<u64>,
    /// 予定の読み取りを促す (取得の保存・旧形式の取り込み・ソースの変更・記事の削除のあと)。
    analysis_wake: Notify,
    last_image_prune: Mutex<Option<SystemTime>>,
    /// カタログの取り込みを同時に 1 つに限る。
    catalog_lock: tokio::sync::Mutex<()>,
    /// 止める合図 (終わるときに立てる)。立ったら新しい処理を始めず、取得の通信を取り消す。
    stop: CancellationToken,
    /// runtime の上で動いている処理 (ループ・取得・カタログの取り込み・予定の読み取り・ストアの処理)。
    /// 終わるときに、これが空になるのを待つ。
    tasks: TaskTracker,
    /// 処理の受け付け ([`Services::spawn`]) と止める合図を並べる。合図の直前に受け付けた処理を、
    /// 待つ処理に数えそこねないため。持ったまま待たない。
    admission: Mutex<()>,
    /// [`Services::shutdown`] の結果。終わる処理は 1 度だけ行い、2 回目からはこれを返す。
    shutdown: Mutex<Option<bool>>,
    /// テストで、決めた場所で処理を止める ([`Pause`])。
    #[cfg(test)]
    pause: RwLock<Option<PauseHook>>,
    /// 通信しないテストではカタログの取得も止める。
    #[cfg(test)]
    catalog_offline: std::sync::atomic::AtomicBool,
    /// 取得 URL で取れなかった画像の参照の、取り直しの待ち行列。
    recovery: Mutex<RecoveryQueue>,
    recovery_wake: Notify,
    /// 先読みで取れなかった画像 (キャッシュの鍵ごと)。取れたら消す。
    image_failures: Mutex<HashMap<String, ImageFailure>>,
    /// 同じアイコンを使うソースの同時取得や、失敗後の再取得を 1 日 1 回にまとめる。
    icon_checks: Mutex<IconChecks>,
}

#[derive(Default)]
struct IconChecks {
    day: NaiveDate,
    urls: HashSet<String>,
}

impl IconChecks {
    fn reserve(&mut self, url: &str, today: NaiveDate) -> bool {
        if self.day != today {
            self.day = today;
            self.urls.clear();
        }
        self.urls.insert(url.to_owned())
    }
}

/// 先読み・確かめ直しで取れなかった画像。
#[derive(Debug, Clone, Copy)]
struct ImageFailure {
    /// 時間をおけば取れそうか (通信の失敗・5xx・429)。
    transient: bool,
    /// 続けて失敗した回数。
    count: u32,
    /// これより前には確かめ直さない (キャッシュにない画像は、取得のたびに取りに行く)。
    retry_at: Instant,
    /// 配信元が指定した待ち時間 (Retry-After) が明ける時刻。キャッシュにない画像も、これより前には取りに行かない。
    not_before: Option<Instant>,
}

impl ImageFailure {
    /// 前の失敗 (あれば) に続けて失敗した。
    fn after(previous: Option<&ImageFailure>, err: &ImageFetchError, now: Instant) -> Self {
        let count = previous.map_or(1, |previous| previous.count.saturating_add(1));
        let backoff = IMAGE_RETRY_BASE
            .saturating_mul(1u32 << (count - 1).min(10))
            .min(IMAGE_RETRY_MAX);
        let not_before = err.retry_after().map(|wait| now + wait);
        Self {
            transient: err.is_transient(),
            count,
            retry_at: not_before.map_or(now + backoff, |at| at.max(now + backoff)),
            not_before,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrefetchMode {
    /// 通常の巡回。画像が揃う前に記事を通知する。
    Background,
    /// 画像の復旧判定と --fetch-once は、画像が揃うまで待つ。
    Wait,
}

/// 1 つのソースの取得の頼み。
struct FetchJob {
    source: ResolvedSource,
    prefetch: PrefetchMode,
    /// 予定の近いメンテナンスの記事のほかに、詳細を取り直す記事の外部 ID
    /// (取得 URL で取れなかった本文の画像を持つ記事)。
    recheck: HashSet<String>,
}

impl From<ResolvedSource> for FetchJob {
    fn from(source: ResolvedSource) -> Self {
        Self {
            source,
            prefetch: PrefetchMode::Background,
            recheck: HashSet::new(),
        }
    }
}

/// 1 つのソースの取得の結果。
struct FetchOutcome {
    summary: FetchSummary,
    added: Vec<AddedEntry>,
    /// 詳細を取り直す記事のうち、取れなかったもの (`RunOutput::recheck_misses`)。
    recheck_misses: HashMap<String, RecheckMiss>,
}

/// ソースごとの、予定を読むときの文脈。
#[derive(Debug, Clone)]
struct AnalysisContext {
    /// 地域時刻の明記がない本文の日時を読む地域時刻。
    timezone: Tz,
    /// 「サーバー時間」の地域時刻。
    server_timezone: Option<Tz>,
    /// 保存した結果と比べる指紋。変われば読み直す。
    fingerprint: String,
}

impl AnalysisContext {
    fn of(source: &SourceConfig) -> Self {
        let timezone = source.schedule_timezone();
        let server_timezone = source.server_timezone();
        Self {
            fingerprint: format!(
                "timezone={};server_timezone={}",
                timezone.name(),
                server_timezone.map_or("-", |tz| tz.name())
            ),
            timezone,
            server_timezone,
        }
    }
}

struct Shared {
    settings: AppSettings,
    last_notified_version: Option<String>,
    catalog: Arc<Catalog>,
    catalog_status: CatalogStatus,
    /// 固定のカタログから返された ETag。
    catalog_etag: Option<String>,
    subscriptions: Subscriptions,
    local: Vec<LocalSourceFile>,
    resolved: Vec<ResolvedSource>,
    /// 使わない成人向けのソース。記事を開く・通知する・書き出すときにも隠す。
    hidden: BTreeSet<String>,
}

impl Shared {
    fn resolve(&mut self) {
        let local: Vec<SourceConfig> = self
            .local
            .iter()
            .filter_map(|file| file.source.as_ref().ok().cloned())
            .collect();
        self.resolved = resolve(
            &self.catalog,
            &self.subscriptions,
            &local,
            self.settings.adult_content(),
        );
        self.hidden = hidden_adult_sources(&self.catalog, &local, &self.resolved);
    }

    fn can_clean_articles(&self, id: &str) -> bool {
        if let Some(source) = self.resolved.iter().find(|source| source.id() == id) {
            return !source.enabled;
        }
        // カタログ未取得・定義の読み込みエラー・使っていない版は、定義が消えたものとみなさない。
        self.catalog_status.checked_at.is_some()
            && self.catalog.get(id).is_none()
            && self.local.iter().all(|file| file.id != id)
            && !self.catalog.problems().iter().any(|problem| {
                std::path::Path::new(&problem.path)
                    .file_stem()
                    .is_some_and(|stem| stem == id)
            })
    }
}

/// カタログの `inherit_articles` の組で、一般向けの版の記事を成人向けの版へ移す (組ごとに 1 度だけ。
/// [`Store::inherit_articles`])。移した記事があれば `true`。
fn inherit_editions(store: &mut Store, catalog: &Catalog) -> bool {
    let mut moved_any = false;
    for (general, adult) in catalog.inherited_editions() {
        match store.inherit_articles(&general, &adult) {
            Ok(Some(moved)) => {
                tracing::info!("{general} の記事 {moved} 件を、成人向けの版 {adult} に移しました");
                moved_any |= moved > 0;
            }
            Ok(None) => {}
            Err(err) => tracing::error!("{general} の記事を {adult} に移せません: {err:#}"),
        }
    }
    moved_any
}

/// 購読に足したカタログのソースをログに残す (on にしたものと、設定に従って off のまま足したもの)。
fn log_adopted(adopted: &Adopted) {
    if !adopted.enabled.is_empty() {
        tracing::info!(
            "カタログに加わったソースを on にしました: {}",
            adopted.enabled.join(", ")
        );
    }
    if !adopted.held.is_empty() {
        tracing::info!(
            "カタログに加わったソースを off のまま足しました (新しいゲームを自動で追加する設定がオフ。ソース画面で on にできます): {}",
            adopted.held.join(", ")
        );
    }
}

/// 取得の結果などを知らせる移行の結果。起動のあとで画面に出す。
#[derive(Debug, Clone, Default)]
pub struct StartupNotes {
    /// 旧形式の `sources.toml` を移した。
    pub migrated: Option<gnn_core::config::LegacyMigration>,
}

impl Services {
    /// 設定を読み、ストアを開き、ランタイムを立ち上げる。
    pub fn start(
        paths: AppPaths,
        events: flume::Sender<ServiceEvent>,
    ) -> Result<(Self, StartupNotes)> {
        paths.ensure()?;
        let config = ConfigStore::new(paths.clone());
        let settings = config.load_settings()?;
        let secrets = config.load_secrets()?;
        let mut store = Store::open(&paths.database_file())?;

        // 固定の取得先から取り込んだ控えを使う。前の読み方で書いた控えは使わず、起動後に取り直す。
        let cache = config
            .load_catalog_cache()?
            .filter(|cache| cache.location == CATALOG_URL && cache.is_current())
            .and_then(|cache| {
                let catalog = cache.catalog();
                (!catalog.is_empty() || !catalog.unavailable().is_empty())
                    .then_some((cache, catalog))
            });
        let (catalog, catalog_status, catalog_etag) = match cache {
            Some((cache, catalog)) => {
                (
                    catalog,
                    CatalogStatus {
                        revision: cache.revision.clone(),
                        checked_at: Some(cache.fetched_at),
                        ..CatalogStatus::default()
                    },
                    // アプリの版が変わったら ETag は使わない (304 で読み直せなくなるため)。
                    cache.etag.filter(|_| {
                        cache.app_version.as_deref() == Some(gnn_core::source::APP_VERSION)
                    }),
                )
            }
            None => (Catalog::default(), CatalogStatus::default(), None),
        };
        // 取得を始める前に、一般向けの版がこれまで成人向けの版の取得先から取得していた記事を移す。
        inherit_editions(&mut store, &catalog);

        // 購読: なければ旧形式から移すか、既定のグループを on にする。
        let setup = config.initialize_subscriptions(&catalog, &settings)?;
        let notes = StartupNotes {
            migrated: setup.migrated,
        };
        let subscriptions = setup.subscriptions;
        log_adopted(&setup.adopted);
        let local = config.load_local_sources()?;
        for file in &local {
            if let Err(err) = &file.source {
                tracing::warn!("手元の定義 {} を読めません: {err}", file.path.display());
            }
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .thread_name("gnn-fetch")
            .enable_all()
            .build()
            .context("取得用のランタイムを起動できません")?;
        let http = HttpFetcher::new(
            HttpOptions {
                user_agent: settings
                    .user_agent
                    .clone()
                    .unwrap_or_else(|| gnn_fetch::http::DEFAULT_USER_AGENT.to_string()),
                ..HttpOptions::default()
            },
            secrets,
        )?;

        let last_notified_version = config.load_notified_version().unwrap_or_else(|err| {
            tracing::warn!("前回通知したアプリの版を読めません: {err:#}");
            None
        });
        let mut shared = Shared {
            settings,
            last_notified_version,
            catalog: Arc::new(catalog),
            catalog_status,
            catalog_etag,
            subscriptions,
            local,
            resolved: Vec::new(),
            hidden: BTreeSet::new(),
        };
        shared.resolve();

        Ok((
            Self(Arc::new(Inner {
                config,
                runtime: FetchRuntime(Some(runtime)),
                store: Mutex::new(Some(store)),
                legacy_export: Mutex::new(()),
                engine: Engine::new(http),
                images: ImageCache::new(paths.images_dir()),
                events,
                shared: RwLock::new(shared),
                running: Mutex::new(HashSet::new()),
                permits: Mutex::new((0, Arc::new(Semaphore::new(1)))),
                image_permits: Semaphore::new(IMAGE_PREFETCH_CONCURRENCY),
                prefetch_keys: Mutex::default(),
                prefetch_released: Notify::new(),
                #[cfg(test)]
                prefetch_probe: RwLock::default(),
                wake: Notify::new(),
                sources_version: tokio::sync::watch::channel(0).0,
                analysis_wake: Notify::new(),
                last_image_prune: Mutex::new(None),
                catalog_lock: tokio::sync::Mutex::new(()),
                stop: CancellationToken::new(),
                tasks: TaskTracker::new(),
                admission: Mutex::new(()),
                shutdown: Mutex::new(None),
                #[cfg(test)]
                pause: RwLock::new(None),
                #[cfg(test)]
                catalog_offline: std::sync::atomic::AtomicBool::new(false),
                recovery: Mutex::new(RecoveryQueue::default()),
                recovery_wake: Notify::new(),
                image_failures: Mutex::new(HashMap::new()),
                icon_checks: Mutex::default(),
            })),
            notes,
        ))
    }

    pub fn paths(&self) -> &AppPaths {
        self.0.config.paths()
    }

    pub fn images(&self) -> &ImageCache {
        &self.0.images
    }

    pub fn runtime(&self) -> tokio::runtime::Handle {
        self.0.runtime.handle().clone()
    }

    /// 画像の取得に使う HTTP クライアント。本文の画像はどのソースのものでも
    /// 第三者の HTML から来るので、手元のネットワークへは取りに行かない。
    pub fn http_client(&self) -> reqwest::Client {
        self.0
            .engine
            .http()
            .client(NetworkPolicy::PublicOnly)
            .clone()
    }

    /// アイコンを配信元に問い合わせ、同じ URL で画像が差し替わっていれば画面にも反映する。
    pub fn refresh_icon(&self, url: String) -> oneshot::Receiver<Result<Refreshed>> {
        let (sender, receiver) = oneshot::channel();
        let services = self.clone();
        self.spawn(async move {
            let url = ImageCache::normalize(&url);
            let fetch = async {
                if ImageCache::is_internal(&url) {
                    bail!("配信元のアイコン画像の URL を指定してください");
                }
                Ok(download_image(&services.http_client(), services.images(), &url, &url).await?)
            };
            if let Some(result) = services.unless_stopped(fetch).await {
                if result.is_ok() {
                    // 手動で確かめたときは、ディスクと画面に残っている画像が違っていても読み直す。
                    let _ = services.0.events.send(ServiceEvent::ImagesCached {
                        available: Vec::new(),
                        changed: vec![url],
                    });
                }
                let _ = sender.send(result);
            }
        });
        receiver
    }

    pub fn check_app_update(&self) -> oneshot::Receiver<Result<Option<String>>> {
        let (sender, receiver) = oneshot::channel();
        let services = self.clone();
        self.spawn(async move {
            let check = gnn_fetch::app_update::available_version(services.0.engine.http());
            if let Some(result) = services.unless_stopped(check).await {
                let _ = sender.send(result);
            }
        });
        receiver
    }

    /// 通知する版を記録し、今回知らせるときだけ true を返す。保存に失敗しても起動中は覚えておく。
    pub fn mark_app_update_notified(&self, version: &str) -> bool {
        let mut shared = self.0.shared.write();
        if shared
            .last_notified_version
            .as_deref()
            .is_some_and(|last| !gnn_core::source::compare_versions(version, last).is_gt())
        {
            return false;
        }
        shared.last_notified_version = Some(version.to_owned());
        if let Err(err) = self.0.config.save_notified_version(version) {
            tracing::warn!("通知したアプリの版を保存できません: {err:#}");
        }
        true
    }

    pub fn events(&self) -> flume::Sender<ServiceEvent> {
        self.0.events.clone()
    }

    /// ストアを使う。呼び出し側のスレッドで同期的に動くので、画面のスレッドからは呼ばない。
    /// 終わるときにストアを閉じたあと ([`Services::shutdown`]) は、`f` を呼ばずに誤りを返す。
    pub fn with_store<R>(&self, f: impl FnOnce(&mut Store) -> Result<R>) -> Result<R> {
        let mut store = self.0.store.lock();
        f(store.as_mut().context(STORE_CLOSED)?)
    }

    /// 止める合図が立っているか (終わる途中か)。
    fn stopping(&self) -> bool {
        self.0.stop.is_cancelled()
    }

    /// `future` を動かし、止める合図が来たら取り消して `None` を返す。合図と同時に済んだときも
    /// 合図を先に見る (`CancellationToken::run_until_cancelled` は済んだほうを先に見るので使わない)。
    async fn unless_stopped<F: Future>(&self, future: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            () = self.0.stop.cancelled() => None,
            output = future => Some(output),
        }
    }

    /// runtime で処理を始め、終わるときに待つ処理として数える。止める合図のあとは始めずに `None`
    /// (`task` は落とす)。始まるのが合図のあとになった処理は、入口で合図を見て抜ける。
    fn spawn<F>(&self, task: F) -> Option<tokio::task::JoinHandle<F::Output>>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let _admission = self.0.admission.lock();
        if self.stopping() {
            return None;
        }
        #[cfg(test)]
        self.pause(Pause::Register);
        Some(self.0.tasks.spawn_on(task, self.0.runtime.handle()))
    }

    /// テストで、競合の順番を決めるために `at` で止まる ([`Pause`])。
    #[cfg(test)]
    fn pause(&self, at: Pause) {
        let hook = self.0.pause.read().clone();
        if let Some(hook) = hook {
            hook(at);
        }
    }

    /// 画面で使う止める合図 (画像の取得を取り消すため)。立てるのは [`Services::shutdown`] だけ。
    pub fn stop_signal(&self) -> CancellationToken {
        self.0.stop.child_token()
    }

    /// 画像の参照 (ソース ID, 鍵) を取りに行く配信元の URL (最後に見たもの)。ストアを読むので、
    /// 画面のスレッドでは呼ばない。
    pub fn image_fetch_url(&self, source_id: &str, key: &str) -> Option<String> {
        self.with_store(|store| store.image_fetch_url(source_id, key))
            .inspect_err(|err| tracing::warn!("画像の取得 URL を読めません: {err:#}"))
            .ok()
            .flatten()
    }

    pub fn settings(&self) -> AppSettings {
        self.0.shared.read().settings.clone()
    }

    /// 使うソース (カタログと手元の定義を購読で決めたもの)。off のものも含む。
    pub fn sources(&self) -> Vec<ResolvedSource> {
        self.0.shared.read().resolved.clone()
    }

    /// 使わない成人向けのソース (同意していない・版の組が決まりに合わない)。記事を開く・通知する・
    /// 書き出すときにも隠す。
    pub fn hidden_sources(&self) -> BTreeSet<String> {
        self.0.shared.read().hidden.clone()
    }

    pub fn catalog(&self) -> Arc<Catalog> {
        self.0.shared.read().catalog.clone()
    }

    pub fn catalog_status(&self) -> CatalogStatus {
        self.0.shared.read().catalog_status.clone()
    }

    pub fn subscriptions(&self) -> Subscriptions {
        self.0.shared.read().subscriptions.clone()
    }

    /// 手元の定義のファイル。読めないものも含む。
    pub fn local_files(&self) -> Vec<LocalSourceFile> {
        self.0.shared.read().local.clone()
    }

    pub fn running(&self) -> HashSet<String> {
        self.0.running.lock().clone()
    }

    pub fn save_settings(&self, settings: AppSettings) -> Result<()> {
        self.0.config.save_settings(&settings)?;
        let adult_changed = {
            let mut shared = self.0.shared.write();
            let changed = shared.settings.adult_content() != settings.adult_content();
            shared.settings = settings;
            // 成人向けの版を使うかで、使うソースが変わる。
            if changed {
                shared.resolve();
            }
            changed
        };
        if adult_changed {
            self.sources_changed();
        } else {
            self.0.wake.notify_one();
        }
        Ok(())
    }

    /// 成人向けのソースを使うか (同意した時刻。`None` で使わない) を変える。
    ///
    /// 入れるときは、設定を保存できてから使い始める。切るときは、保存より先に使うのをやめ
    /// (取得中のものも取り消す)、保存に失敗したら誤りを返す (そのときは次の起動で前の設定に戻る)。
    pub fn set_adult_consent(&self, consented_at: Option<DateTime<Utc>>) -> Result<()> {
        let mut settings = self.settings();
        settings.adult_consented_at = consented_at;
        if consented_at.is_some() {
            return self.save_settings(settings);
        }
        {
            let mut shared = self.0.shared.write();
            shared.settings.adult_consented_at = None;
            shared.resolve();
        }
        self.sources_changed();
        self.0.config.save_settings(&settings)
    }

    /// 購読を書き換えて保存し、使うソースを決め直す。
    pub fn update_subscriptions(&self, f: impl FnOnce(&mut Subscriptions)) -> Result<()> {
        {
            let mut shared = self.0.shared.write();
            shared.subscriptions = self.0.config.update_subscriptions(f)?;
            shared.resolve();
        }
        self.sources_changed();
        Ok(())
    }

    /// 手元の定義を保存する (新規・上書き・カタログの写し)。`text` は YAML の全文。
    pub fn save_local_source(&self, id: &str, text: &str, enable: bool) -> Result<()> {
        self.change_local_source(id, Some(text), enable)
    }

    /// 手元の定義を消す。カタログを上書きしていたなら、カタログの定義に戻る。
    /// 手元だけのソースなら購読も消す。記事を消すかは呼び出し側が決める。
    pub fn delete_local_source(&self, id: &str) -> Result<()> {
        self.change_local_source(id, None, false)
    }

    fn change_local_source(&self, id: &str, text: Option<&str>, enable: bool) -> Result<()> {
        {
            let mut shared = self.0.shared.write();
            let remove = text.is_none() && shared.catalog.get(id).is_none();
            let (local, subscriptions) =
                self.0
                    .config
                    .update_local_source(id, text, |subscriptions| {
                        if enable {
                            subscriptions.set_enabled(id, true);
                        } else if remove {
                            subscriptions.remove(id);
                        }
                    })?;
            shared.local = local;
            shared.subscriptions = subscriptions;
            shared.resolve();
        }
        self.sources_changed();
        Ok(())
    }

    fn sources_changed(&self) {
        self.0.sources_version.send_modify(|version| *version += 1);
        let _ = self.0.events.send(ServiceEvent::SourcesChanged);
        self.0.wake.notify_one();
        // 本文の地域時刻 (`schedule`) が変わったソースや、on にしたソースの記事を読み直す。
        self.wake_analysis();
    }

    /// 常駐の定期取得・カタログの取り込み・予定の読み取り・画像の取り直しを始める。
    pub fn spawn_scheduler(&self) {
        let services = self.clone();
        self.spawn(async move { services.scheduler_loop().await });
        let services = self.clone();
        self.spawn(async move { services.analysis_loop().await });
        let services = self.clone();
        self.spawn(async move { services.image_recovery_loop().await });
    }

    /// カタログを今すぐ取り込む。
    pub fn refresh_catalog(&self) {
        let services = self.clone();
        self.spawn(async move {
            services.refresh_catalog_inner().await;
        });
    }

    async fn refresh_catalog_inner(&self) {
        // 終わる途中なら、ほかの取り込みが終わるのも待たない。
        let Some(_guard) = self.unless_stopped(self.0.catalog_lock.lock()).await else {
            return;
        };
        let (etag, previous) = {
            let mut shared = self.0.shared.write();
            shared.catalog_status.checking = true;
            (shared.catalog_etag.clone(), shared.catalog.clone())
        };
        let _ = self.0.events.send(ServiceEvent::SourcesChanged);
        let fetched = self
            .unless_stopped(async {
                #[cfg(test)]
                if self
                    .0
                    .catalog_offline
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    return Err(anyhow::anyhow!("テスト用のカタログ取得エラー"));
                }
                gnn_fetch::fetch_catalog(self.0.engine.http(), etag.as_deref()).await
            })
            .await;
        // 取り込んだカタログを反映する前にも合図を見る。
        let Some(result) = fetched.filter(|_| !self.stopping()) else {
            // 終わる途中。取り込みを取り消し、控えも購読も前のまま残す (取り込みの中の読み込みは
            // 読むだけなので、取り消したあと残っても待たない)。
            self.0.shared.write().catalog_status.checking = false;
            return;
        };
        let now = Utc::now();
        let outcome: Result<()> = match result {
            Ok(CatalogFetch::NotModified) if etag.is_none() => Err(anyhow::anyhow!(
                "初回取得に対してカタログが未変更と返りました"
            )),
            Ok(CatalogFetch::NotModified) => {
                let files = previous
                    .files()
                    .into_iter()
                    .map(|(path, text)| CachedFile { path, text })
                    .collect();
                let revision = self.0.shared.read().catalog_status.revision.clone();
                self.0.config.save_catalog_cache(&CatalogCache {
                    location: CATALOG_URL.into(),
                    etag: etag.clone(),
                    revision,
                    app_version: Some(gnn_core::source::APP_VERSION.into()),
                    reader_version: Some(CATALOG_READER_VERSION),
                    forced_adult: previous.forced_adult_ids(),
                    fetched_at: now,
                    files,
                })
            }
            Ok(CatalogFetch::Updated(download)) => self.apply_catalog(download, &previous, now),
            Err(err) => Err(err),
        };
        {
            let mut shared = self.0.shared.write();
            shared.catalog_status.checking = false;
            match outcome {
                Ok(()) => {
                    shared.catalog_status.checked_at = Some(now);
                    shared.catalog_status.error = None;
                }
                Err(err) => {
                    tracing::warn!("カタログを取り込めません: {err:#}");
                    shared.catalog_status.error = Some(format!("{err:#}"));
                }
            }
        }
        // 新しい組で、一般向けの版がこれまで成人向けの版の取得先から取得していた記事を移す。
        let catalog = self.catalog();
        let moved = self
            .blocking(move |store| Ok(inherit_editions(store, &catalog)))
            .await
            .unwrap_or(false);
        self.sources_changed();
        if moved {
            let _ = self.0.events.send(ServiceEvent::EntriesChanged);
        }
    }

    fn apply_catalog(
        &self,
        download: CatalogFiles,
        previous: &Catalog,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let catalog = Catalog::from_files(download.files, Some(previous));
        for problem in catalog.problems() {
            tracing::warn!("カタログ: {problem}");
        }
        if catalog.is_empty() && catalog.unavailable().is_empty() {
            bail!("取り込んだカタログにソースがありません");
        }
        self.0.config.save_catalog_cache(&CatalogCache {
            location: CATALOG_URL.into(),
            etag: download.etag.clone(),
            revision: download.revision.clone(),
            app_version: Some(gnn_core::source::APP_VERSION.into()),
            reader_version: Some(CATALOG_READER_VERSION),
            forced_adult: catalog.forced_adult_ids(),
            fetched_at: now,
            files: catalog
                .files()
                .into_iter()
                .map(|(path, text)| CachedFile { path, text })
                .collect(),
        })?;
        let mut shared = self.0.shared.write();
        let setup = self
            .0
            .config
            .initialize_subscriptions(&catalog, &shared.settings)?;
        if let Some(migrated) = setup.migrated {
            tracing::info!(
                "旧形式の sources.toml を移しました (購読 {} 件・手元の定義 {} 件)",
                migrated.subscriptions,
                migrated.local_sources.len()
            );
            shared.local = self.0.config.load_local_sources()?;
        }
        log_adopted(&setup.adopted);
        shared.subscriptions = setup.subscriptions;
        shared.catalog = Arc::new(catalog);
        shared.catalog_etag = download.etag;
        shared.catalog_status.revision = download.revision;
        shared.resolve();
        Ok(())
    }

    /// 指定したソース (省略時は on のすべて) を今すぐ取得する。
    pub fn fetch_now(&self, source_ids: Option<Vec<String>>) {
        let sources: Vec<ResolvedSource> = self
            .sources()
            .into_iter()
            .filter(|source| match &source_ids {
                Some(ids) => ids.iter().any(|id| id == source.id()),
                None => source.enabled,
            })
            .collect();
        let services = self.clone();
        self.spawn(async move {
            services
                .run_cycle(sources.into_iter().map(FetchJob::from).collect())
                .await;
        });
    }

    /// 保存せずに取得だけ試す。ソース画面の「テスト取得」に使う。
    ///
    /// `template` は取得先の制限を決めるためのソース (同じ ID の今の設定)。新しく作る
    /// ソースなら `None` で、手元の定義と同じ扱い (公開のネットワークだけ) にする。
    pub fn test_fetch(
        &self,
        source: SourceConfig,
        from_catalog: bool,
        limit: usize,
    ) -> oneshot::Receiver<RunOutput> {
        let (sender, receiver) = oneshot::channel();
        let services = self.clone();
        let settings = self.settings();
        // 成人向けのソースは、同意していなければ試さない (カタログが成人向けなら、手元の上書きで
        // 外していても成人向け)。
        let adult = source.adult
            || self
                .catalog()
                .get(&source.id)
                .is_some_and(|entry| entry.source.adult);
        if adult && !settings.adult_content() {
            let _ = sender.send(RunOutput::failed(
                anyhow::anyhow!(
                    "成人向けのソース (adult: true) は、設定で「成人向けのソースを使う」を有効にしてから試せます"
                ),
                Vec::new(),
            ));
            return receiver;
        }
        let allow_private = !from_catalog
            && self
                .sources()
                .iter()
                .any(|resolved| resolved.id() == source.id && resolved.allow_private_network);
        self.spawn(async move {
            // クライアントを作るのは画面のスレッドの外で行う。
            let engine = services.isolated_engine();
            let known = HashMap::new();
            let run = engine.run(RunInput {
                max_age_days: settings.max_age_for(&source),
                source: &source,
                known: &known,
                now: Utc::now(),
                recheck: Duration::hours(RECHECK_HOURS),
                recheck_ids: HashSet::new(),
                limit: Some(limit),
                network: if allow_private {
                    NetworkPolicy::Any
                } else {
                    NetworkPolicy::PublicOnly
                },
                allow_secrets: !from_catalog,
                trace: true,
            });
            // 終わる途中なら取り消す。送り手を落とすので、画面は待つのをやめる。
            if let Some(output) = services.unless_stopped(run).await {
                let _ = sender.send(output);
            }
        });
        receiver
    }

    /// 画面なしで、on のソースを 1 度ずつ取得する。
    pub fn fetch_once_blocking(&self) -> Vec<FetchSummary> {
        let services = self.clone();
        self.0.runtime.block_on(async move {
            // 画面なしでも、取得の前にカタログを取り込む。
            services.refresh_catalog_inner().await;
            let sources: Vec<ResolvedSource> = services
                .sources()
                .into_iter()
                .filter(|source| source.enabled)
                .collect();
            let (outcomes, _) = services
                .run_cycle_inner(
                    sources
                        .into_iter()
                        .map(|source| FetchJob {
                            prefetch: PrefetchMode::Wait,
                            ..FetchJob::from(source)
                        })
                        .collect(),
                )
                .await;
            // 画面なしでも、取得した記事の予定を読んでおく (次に画面を開いたときにすぐ出せるように)。
            services.drain_analysis().await;
            outcomes
                .into_iter()
                .map(|outcome| outcome.summary)
                .collect()
        })
    }

    /// 終わる。止める合図を立てて新しい処理を始めず、取得の通信を取り消し、動いている処理が抜けるのを
    /// 待つ。始まっているストアへの書き込みは途中で切らず、画面からの書き込み (既読など) もロックを
    /// 持っていれば済むのを待ってから、ストアを閉じる。閉じたあとの [`Services::with_store`] は誤りを返す。
    ///
    /// 待つのは、ストアを閉じる (WAL を書き戻す) のも含めて `timeout` まで。すべて済めば `true`。
    /// 過ぎたら待つのをやめて `false` を返す。そのあとプロセスが終わって書き込みが切れても、SQLite は
    /// 確定していないトランザクションを巻き戻すだけでデータベースは壊れない (記事の保存と取得ログの記録は
    /// 別のトランザクションなので、記事だけが残ることはある。次の取得で取り直す)。終わる処理は 1 度だけ
    /// 行い、2 回目からは 1 回目の結果を返す。runtime の上の処理を待つので、runtime のスレッドからは呼ばない。
    pub fn shutdown(&self, timeout: StdDuration) -> bool {
        let mut outcome = self.0.shutdown.lock();
        if let Some(finished) = *outcome {
            return finished;
        }
        let started = Instant::now();
        let deadline = started + timeout;
        {
            // 受け付けと並べる。合図より前に受け付けた処理は待つ処理に入り、あとの処理は始まらない。
            let _admission = self.0.admission.lock();
            self.0.stop.cancel();
            self.0.tasks.close();
        }

        // 動いている処理が抜けるのを待つ。待つ係は runtime の上で動かし、待つ処理には数えない。
        let (done, finished) = flume::bounded(1);
        let tasks = self.0.tasks.clone();
        let images = self.0.images.clone();
        self.0.runtime.spawn(async move {
            tasks.wait().await;
            // 取得を取り消しても、既に始まった画像の置き換えは同じ期限内で待つ。
            images.shutdown_io().await;
            let _ = done.send(());
        });
        let tasks_finished = finished.recv_deadline(deadline).is_ok();
        let seconds = timeout.as_secs_f32();
        if !tasks_finished {
            tracing::warn!(
                "{seconds} 秒たっても取得・予定の読み取り・画像の処理が終わらないため、待たずに終わります"
            );
        }

        // ストアを取り出してロックを離し、閉じるのは別のスレッドで行う (WAL の書き戻しも期限で待つ)。
        let store = self
            .0
            .store
            .try_lock_until(deadline)
            .map(|mut store| store.take());
        let store_closed = match store {
            None => {
                tracing::warn!(
                    "{seconds} 秒たってもストアへの書き込みが終わらないため、ストアを閉じずに終わります"
                );
                false
            }
            Some(None) => true,
            Some(Some(store)) => {
                let (closed, result) = flume::bounded(1);
                #[cfg(test)]
                let services = self.clone();
                self.0.runtime.spawn_blocking(move || {
                    #[cfg(test)]
                    services.pause(Pause::Close);
                    let _ = closed.send(store.close());
                });
                match result.recv_deadline(deadline) {
                    Ok(Ok(())) => true,
                    Ok(Err(err)) => {
                        tracing::warn!("{err:#}");
                        false
                    }
                    Err(_) => {
                        tracing::warn!(
                            "{seconds} 秒たってもストアを閉じ終わらないため、待たずに終わります"
                        );
                        false
                    }
                }
            }
        };

        let finished = tasks_finished && store_closed;
        if finished {
            tracing::info!(
                "取得と予定の読み取りを止め、ストアを閉じました ({} ms)",
                started.elapsed().as_millis()
            );
        }
        *outcome = Some(finished);
        finished
    }

    async fn scheduler_loop(self) {
        let mut startup = true;
        let mut last_catalog_check: Option<DateTime<Utc>> = None;
        while !self.stopping() {
            let now = Utc::now();
            let catalog_interval = if self.catalog_status().checked_at.is_some() {
                Duration::hours(CATALOG_REFRESH_HOURS)
            } else {
                Duration::minutes(CATALOG_FIRST_RETRY_MINUTES)
            };
            if last_catalog_check.is_none_or(|last| now - last >= catalog_interval) {
                last_catalog_check = Some(now);
                self.refresh_catalog_inner().await;
            }

            let (settings, sources) = {
                let shared = self.0.shared.read();
                (shared.settings.clone(), shared.resolved.clone())
            };
            // 取得の状況を読めないときは、この回は取得しない。空とみなすと、すべてのソースを「一度も取得して
            // いない」として毎回取り直し、取得の記録も書けないまま間隔も延びない。
            match self.blocking(|store| store.source_states()).await {
                Ok(states) => {
                    let now = Utc::now();
                    let due: Vec<ResolvedSource> = sources
                        .into_iter()
                        .filter(|source| source.enabled)
                        .filter(|source| {
                            if startup && settings.fetch_on_startup {
                                return true;
                            }
                            next_fetch(
                                settings.interval_for(&source.config),
                                states.get(source.id()),
                            )
                            .is_none_or(|next| now >= next.at)
                        })
                        .collect();
                    startup = false;
                    if !due.is_empty() {
                        self.run_cycle(due.into_iter().map(FetchJob::from).collect())
                            .await;
                    }
                }
                Err(err) if is_stopped(&err) => {}
                Err(err) => {
                    tracing::warn!("取得の状況を読めないため、今回の取得を見送ります: {err:#}");
                }
            }
            tokio::select! {
                biased;
                () = self.0.stop.cancelled() => break,
                () = tokio::time::sleep(TICK) => {}
                () = self.0.wake.notified() => {}
            }
        }
    }

    /// 取得して、終わったことを画面に知らせる。取得したソースの結果を返す (取得中で飛ばしたソースと、
    /// 終わる途中で取り消した取得は含まない)。
    async fn run_cycle(&self, jobs: Vec<FetchJob>) -> Vec<FetchOutcome> {
        let (outcomes, pruned) = self.run_cycle_inner(jobs).await;
        // 終わる途中で取り消した巡回は、画面に知らせない (新着の通知も出さない)。
        if self.stopping() {
            return outcomes;
        }
        let added = outcomes
            .iter()
            .flat_map(|outcome| outcome.added.iter().cloned())
            .collect();
        let _ = self
            .0
            .events
            .send(ServiceEvent::CycleFinished { added, pruned });
        outcomes
    }

    /// 同時取得数の上限。設定が変わったら新しい上限で作り直す
    /// (取得中の分は古い上限のまま終わる)。
    fn permits(&self, concurrency: usize) -> Arc<Semaphore> {
        let concurrency = concurrency.max(1);
        let mut permits = self.0.permits.lock();
        if permits.0 != concurrency {
            *permits = (concurrency, Arc::new(Semaphore::new(concurrency)));
        }
        permits.1.clone()
    }

    /// 1 つのソースの取得に使うエンジン。Cookie をほかのソースと共有しない。
    /// 作れなければ (TLS の設定を読めないなど) 共有のエンジンを使う。
    fn isolated_engine(&self) -> Engine {
        match self.0.engine.isolated() {
            Ok(engine) => engine,
            Err(err) => {
                tracing::warn!(
                    "取得ごとのクライアントを作れないため、共有のものを使います: {err:#}"
                );
                self.0.engine.clone()
            }
        }
    }

    /// ソースが今も使われているか。
    fn has_source(&self, id: &str) -> bool {
        self.0
            .shared
            .read()
            .resolved
            .iter()
            .any(|source| source.id() == id)
    }

    /// `id` のソースが使うソースから外れたら終わる (成人向けのソースを使うのをやめた・ソースを消した
    /// など)。外れていれば、すぐに終わる。
    async fn source_removed(&self, id: &str) {
        let mut changes = self.0.sources_version.subscribe();
        while self.has_source(id) {
            if changes.changed().await.is_err() {
                // 送り手は Services と一緒にしか落ちない。
                std::future::pending::<()>().await;
            }
        }
    }

    /// 取得する。取得したソースの結果と、保存期間を過ぎて消した記事の数を返す。
    async fn run_cycle_inner(&self, jobs: Vec<FetchJob>) -> (Vec<FetchOutcome>, usize) {
        let settings = self.settings();
        let mut handles = Vec::new();
        for FetchJob {
            source,
            recheck,
            prefetch,
        } in jobs
        {
            if !self.0.running.lock().insert(source.id().to_string()) {
                continue;
            }
            let running = Running {
                services: self.clone(),
                id: source.id().to_string(),
            };
            let services = self.clone();
            let settings = settings.clone();
            let handle = self.spawn(async move {
                let _running = running;
                services
                    .fetch_source(&source, &settings, recheck, prefetch)
                    .await
            });
            handles.extend(handle);
        }
        if handles.is_empty() {
            // どれも取得中だった。片付けはその取得のあとで行う。
            return (Vec::new(), 0);
        }

        let mut outcomes = Vec::new();
        for handle in handles {
            if let Ok(Some(outcome)) = handle.await {
                outcomes.push(outcome);
            }
        }
        // 終わる途中なら、片付け (古い記事の削除・旧形式の書き出し・画像の掃除) は次の巡回に回す。
        let pruned = if self.stopping() {
            0
        } else {
            self.maintain(&settings).await
        };
        (outcomes, pruned)
    }

    /// 1 つのソースを取得して保存し、画像を先に取っておく。`extra_recheck` は、ほかに詳細を取り直す
    /// 記事の外部 ID (取得 URL で取れなかった本文の画像を持つ記事)。終わる途中で取り消したら `None`
    /// (保存も取得ログの記録もせず、前回の取得の時刻のままなので、次の取得 (起動時の取得か、間隔どおりの
    /// 取得) で取り直す)。
    async fn fetch_source(
        &self,
        resolved: &ResolvedSource,
        settings: &AppSettings,
        extra_recheck: HashSet<String>,
        prefetch: PrefetchMode,
    ) -> Option<FetchOutcome> {
        let semaphore = self.permits(settings.concurrency);
        let permit = self.unless_stopped(semaphore.acquire()).await?.ok()?;
        // 順番待ちを抜けたところで合図が来ていたら、始めない。
        if self.stopping() {
            return None;
        }
        let source = &resolved.config;
        let _ = self.0.events.send(ServiceEvent::FetchStarted {
            source_id: source.id.clone(),
        });
        let started_at = Utc::now();
        let source_id = source.id.clone();
        // 保存済みの記事を読めないときは、通信せずに取得の失敗にする (空とみなすと、すべての記事を新しい
        // 記事として詳細まで取り直す。失敗として記録できれば、次の取得までの間隔も延びる)。
        let known = match self
            .blocking(move |store| store.known_items(&source_id))
            .await
        {
            Ok(known) => Ok(known),
            Err(err) if is_stopped(&err) => {
                tracing::info!(source = %source.id, "終了するため、取得を取り消しました");
                return None;
            }
            Err(err) => Err(err),
        };
        let mut output = match &known {
            Ok(known) => {
                // 詳細ページから本文を取るソースは、予定の時間が近いメンテナンスの記事の本文を取り直す
                // (1 週間前の予告に当日足された完了・延長の追記を拾うため)。
                let recheck_ids = if source.detail.is_some() {
                    let mut ids = self.recheck_ids(&source.id, started_at).await;
                    ids.extend(extra_recheck);
                    ids
                } else {
                    HashSet::new()
                };
                let (network, allow_secrets) = fetch_permissions(resolved);
                let engine = self.isolated_engine();
                let run = engine.run(RunInput {
                    source,
                    known,
                    max_age_days: settings.max_age_for(source),
                    now: started_at,
                    recheck: Duration::hours(RECHECK_HOURS),
                    recheck_ids,
                    limit: None,
                    network,
                    allow_secrets,
                    trace: false,
                });
                // 取得中にソースが外れたら (成人向けのソースを使うのをやめたなど)、通信を取り消す。
                let run = async {
                    tokio::select! {
                        biased;
                        () = self.source_removed(&source.id) => None,
                        output = tokio::time::timeout(FETCH_TIMEOUT, run) => Some(output),
                    }
                };
                match self.unless_stopped(run).await {
                    None => {
                        tracing::info!(source = %source.id, "終了するため、取得を取り消しました");
                        return None;
                    }
                    Some(None) => {
                        tracing::info!(source = %source.id, "取得中にソースが外されたため、取得を取り消しました");
                        return None;
                    }
                    Some(Some(Ok(output))) => output,
                    Some(Some(Err(_))) => RunOutput::failed(
                        anyhow::anyhow!(
                            "{} 秒たっても終わらないため止めました",
                            FETCH_TIMEOUT.as_secs()
                        ),
                        Vec::new(),
                    ),
                }
            }
            Err(err) => RunOutput::failed(
                anyhow::anyhow!("保存済みの記事を読めないため、取得しませんでした: {err:#}"),
                Vec::new(),
            ),
        };

        for warning in &output.warnings {
            tracing::warn!(source = %source.id, "{warning}");
        }

        // 保存と取得ログの記録を、ストアのロックを取ったまま行う。その中でソースが
        // まだ使われているかを確かめる。ソースを消すときは使うソースから外してから
        // ロックを取って記事を消すので、消したあとに古い取得が記事や状態を作り直すことはない。
        // 止める合図のあとにロックを取ったときは保存しない (`blocking`)。合図の前に保存を始めたら、
        // 記事の保存と取得ログの記録を最後まで行う。
        let services = self.clone();
        let source_id = source.id.clone();
        let channel = source.channel;
        let images = ImageIdentity::of(source);
        let save_images = images.clone();
        // 保存に失敗しても、今回の署名付き URL で画像を先読みできるよう、本文を複製せず共有する。
        let recheck_misses = std::mem::take(&mut output.recheck_misses);
        let output = Arc::new(output);
        let save_output = Arc::clone(&output);
        let saved = self
            .blocking(move |store| {
                if !services.has_source(&source_id) {
                    return Ok(None);
                }
                let mut status = save_output.status;
                let mut message = save_output.message.clone();
                let mut report = gnn_core::ApplyReport::default();
                if status != RunStatus::Failed {
                    match store.apply_fetch(
                        &source_id,
                        channel,
                        &save_images,
                        &save_output.drafts,
                        None,
                        Utc::now(),
                    ) {
                        Ok(applied) => report = applied,
                        Err(err) => {
                            status = RunStatus::Failed;
                            message = Some(format!("保存に失敗しました: {err:#}"));
                        }
                    }
                }
                store.record_run(&FetchRun {
                    source_id: source_id.clone(),
                    started_at,
                    finished_at: Utc::now(),
                    status,
                    listed: save_output.listed,
                    added: report.added.len(),
                    updated: report.updated,
                    message: message.clone(),
                })?;
                Ok(Some((status, message, report)))
            })
            .await;
        let (status, message, report) = match saved {
            Ok(Some(saved)) => saved,
            Ok(None) => {
                // 取り消した取得と同じく、画像も取りに行かず、画面に終わりを知らせない。
                tracing::info!(source = %source.id, "取得中にソースが外されたため、結果を捨てました");
                return None;
            }
            Err(err) if is_stopped(&err) => {
                tracing::info!(source = %source.id, "終了するため、取得の結果を保存せずに捨てました");
                return None;
            }
            Err(err) => {
                tracing::error!("取得結果を保存できません: {err:#}");
                (
                    RunStatus::Failed,
                    Some(format!("保存に失敗しました: {err:#}")),
                    gnn_core::ApplyReport::default(),
                )
            }
        };
        if status == RunStatus::Failed {
            tracing::warn!(source = %source.id, "取得に失敗: {}", message.as_deref().unwrap_or(""));
        }
        // 増えた・変わった記事の予定を読む。読み取りに失敗しても、記事の保存は成功のまま。
        if !report.added.is_empty() || report.updated > 0 || report.removed > 0 {
            self.wake_analysis();
        }

        let summary = FetchSummary {
            source_id: source.id.clone(),
            status,
            message,
            listed: output.listed,
            added: report.added.len(),
            updated: report.updated,
            removed: report.removed,
        };
        let _ = self
            .0
            .events
            .send(ServiceEvent::FetchFinished(summary.clone()));
        // 保存した記事を表示し、次のソースも取得できるようにしてから画像を調べる。
        drop(permit);
        if known.is_ok() && !self.stopping() {
            let targets = prefetch_targets(&images, &output.drafts);
            self.schedule_prefetch(source, targets, prefetch).await;
        }
        // 新着の通知に使う。初めて取得したソース (保存済みの記事がない) の記事は知らせない
        // (on にしたばかりのゲームや、成人向けの版に切り替えたばかりの版の記事を、まとめて知らせない)。
        let first_fetch = !known.as_ref().is_ok_and(|known| !known.is_empty());
        let added = if first_fetch {
            Vec::new()
        } else {
            report
                .added
                .into_iter()
                .map(|NewEntry { id, title }| AddedEntry {
                    entry_id: id,
                    source_id: source.id.clone(),
                    source_name: source.name.clone(),
                    channel: source.channel,
                    title,
                })
                .collect()
        };
        Some(FetchOutcome {
            summary,
            added,
            recheck_misses,
        })
    }

    /// ゲームのアイコンを 1 日 1 回確かめ、本文の画像を先に取っておく。
    ///
    /// 取得の定義の `url_identity.images` に合う画像は、保存した本文と同じ参照の鍵でキャッシュに入れる
    /// (取得には今回の配信元の URL を使う)。参照なら、同じ画像を署名が変わるたびに取り直さない。
    /// キャッシュにある画像も、確かめてから [`IMAGE_REVALIDATE_AFTER`] たてば今回の URL で条件付きに取り、
    /// 配信元で差し替わっていれば入れ直す (参照は鍵が変わらず、URL が同じまま中身を差し替える配信元もある)。
    /// キャッシュにない画像を先に取り、確かめ直しはそのあとで、上限は [`select_prefetch`] が決める。
    /// 取れなかった画像は [`ImageFailure`] に残し、確かめ直しを待たせる。
    async fn schedule_prefetch(
        &self,
        source: &SourceConfig,
        targets: Vec<(String, String)>,
        mode: PrefetchMode,
    ) {
        if targets.is_empty() && source.icon.is_none() {
            return;
        }
        let services = self.clone();
        let icon = source.icon.clone();
        let failures: HashMap<String, ImageFailure> = {
            let failures = self.0.image_failures.lock();
            targets
                .iter()
                .filter_map(|(key, _)| Some((key.clone(), *failures.get(key)?)))
                .collect()
        };
        // キャッシュのファイルの時刻と大きさを読むだけだが、ほかの処理と同じく終わるときに待つ処理に数える。
        let Ok((plan, reservation)) = self
            .0
            .tasks
            .spawn_blocking_on(
                move || {
                    let now = SystemTime::now();
                    let mut plan =
                        select_prefetch(services.images(), targets, now, &failures, Instant::now());
                    let mut reservation = PrefetchReservation::new(&services);
                    let background = mode == PrefetchMode::Background;
                    // アイコンの分を先に確保する。満杯なら今日の確認に数えない。
                    let icon_key = icon.as_deref().map(|url| ImageCache::normalize(url.trim()));
                    let admitted_icon = icon_key
                        .as_ref()
                        .filter(|key| !background || reservation.reserve(key));
                    if let Some(key) = admitted_icon {
                        services.plan_icon(
                            &mut plan,
                            key,
                            DateTime::<Local>::from(now).date_naive(),
                        );
                    }
                    if background {
                        // 未取得を優先し、入り切らない分は次の巡回で調べ直す。
                        let mut admit = |(key, _): &(String, String)| {
                            admitted_icon == Some(key) || reservation.reserve(key)
                        };
                        plan.missing.retain(&mut admit);
                        plan.stale.retain(admit);
                    }
                    (plan, reservation)
                },
                self.0.runtime.handle(),
            )
            .await
        else {
            return;
        };
        if plan.missing.is_empty() && plan.stale.is_empty() {
            return;
        }
        // 待ち行列に残すのは鍵と取得 URL だけ。終了とソースの削除は、通信枠の待機中にも受け付ける。
        let services = self.clone();
        let source_id = source.id.clone();
        let work = async move {
            let _reservation = reservation;
            let prefetched = tokio::select! {
                biased;
                () = services.0.stop.cancelled() => return,
                () = services.source_removed(&source_id) => return,
                report = services.prefetch_images(&source_id, plan, mode) => report,
            };
            if !prefetched.available.is_empty() || !prefetched.changed.is_empty() {
                let _ = services.0.events.send(ServiceEvent::ImagesCached {
                    available: prefetched.available,
                    changed: prefetched.changed,
                });
            }
        };
        match mode {
            PrefetchMode::Background => {
                self.spawn(work);
            }
            PrefetchMode::Wait => work.await,
        }
    }

    async fn prefetch_images(
        &self,
        source_id: &str,
        plan: PrefetchPlan,
        mode: PrefetchMode,
    ) -> PrefetchReport {
        let mut report = PrefetchReport::default();
        let (missing, stale) = (plan.missing.len(), plan.stale.len());
        let mut failed = 0;
        for (batch, only_missing) in [(plan.missing, true), (plan.stale, false)] {
            if batch.is_empty() {
                continue;
            }
            let results = self.download_images(batch, only_missing, mode).await;
            let now = Instant::now();
            let mut failures = self.0.image_failures.lock();
            for (key, url, result) in results {
                match result {
                    Ok(refreshed) => {
                        failures.remove(&key);
                        match refreshed {
                            Refreshed::Added => report.available.push(key),
                            Refreshed::Changed => report.changed.push(key),
                            Refreshed::Unchanged => {}
                        }
                    }
                    Err(err) => {
                        failed += 1;
                        tracing::debug!(source = source_id, "画像を取れません: {url}: {err:#}");
                        let failure = ImageFailure::after(failures.get(&key), &err, now);
                        failures.insert(key, failure);
                    }
                }
            }
        }
        if missing + stale > 0 {
            tracing::debug!(
                source = source_id,
                "画像: キャッシュになかった {missing} 枚と確かめ直す {stale} 枚を取り、入れた {} 枚・差し替わっていた {} 枚・取れなかった {failed} 枚",
                report.available.len(),
                report.changed.len()
            );
        }
        report
    }

    /// アイコンは本文の枚数・容量の上限とは別に、端末の日付が変わったら確かめる。
    /// 画面の初回表示や手動の再取得で今日すでに取ったものは、再起動後もキャッシュの時刻で分かる。
    fn plan_icon(&self, plan: &mut PrefetchPlan, icon: &str, today: NaiveDate) {
        let icon = icon.trim();
        if !(icon.starts_with("https://") || icon.starts_with("http://"))
            || ImageCache::is_internal(icon)
        {
            return;
        }
        let url = ImageCache::normalize(icon);
        // 本文にも同じ画像があるときは、アイコンとしてだけ取る。
        plan.missing
            .retain(|(key, _)| ImageCache::normalize(key) != url);
        plan.stale
            .retain(|(key, _)| ImageCache::normalize(key) != url);
        if self
            .0
            .image_failures
            .lock()
            .get(&url)
            .and_then(|failure| failure.not_before)
            .is_some_and(|until| until > Instant::now())
            || !self.0.icon_checks.lock().reserve(&url, today)
        {
            return;
        }
        match self.images().checked_at(&url) {
            Some(at) if DateTime::<Local>::from(at).date_naive() == today => {}
            Some(_) => plan.stale.insert(0, (url.clone(), url)),
            None => plan.missing.insert(0, (url.clone(), url)),
        }
    }

    /// 画像をまとめて取る (同時に [`IMAGE_PREFETCH_CONCURRENCY`] 枚まで)。
    async fn download_images(
        &self,
        targets: Vec<(String, String)>,
        only_missing: bool,
        mode: PrefetchMode,
    ) -> Vec<(String, String, Result<Refreshed, ImageFetchError>)> {
        let client = self.http_client();
        let images = self.0.images.clone();
        futures::stream::iter(targets)
            .map(|(key, url)| {
                let client = client.clone();
                let images = images.clone();
                async move {
                    // 復旧と --fetch-once は、先読みと重なっても飛ばさずに完了を確かめる。
                    // 通信枠を取ってから待つと、先読みのほうがその枠を取れなくなる。
                    let _reservation = if mode == PrefetchMode::Wait {
                        Some(PrefetchReservation::wait(self, &key).await)
                    } else {
                        None
                    };
                    let _permit = self
                        .0
                        .image_permits
                        .acquire()
                        .await
                        .expect("画像の通信枠は閉じない");
                    // 待っている間に画面から取得済みなら、同じ画像をもう一度取りに行かない。
                    let _missing = if only_missing {
                        match images.reserve_missing(&key).await {
                            Ok(Some(guard)) => Some(guard),
                            Ok(None) => return (key, url, Ok(Refreshed::Unchanged)),
                            Err(err) => return (key, url, Err(ImageFetchError::Cache(err))),
                        }
                    } else {
                        None
                    };
                    #[cfg(test)]
                    {
                        let probe = self.0.prefetch_probe.read().clone();
                        if let Some((started, release)) = probe {
                            let _ = started.send(key.clone());
                            let _ = release.recv_async().await;
                        }
                    }
                    let result = download_image(&client, &images, &url, &key).await;
                    (key, url, result)
                }
            })
            .buffer_unordered(IMAGE_PREFETCH_CONCURRENCY)
            .collect()
            .await
    }

    /// 巡回のあとの片付け。保存期間を過ぎた記事を消し、旧形式を書き出す。消した記事の数を返す。
    /// 止める合図のあとにロックを取った片付けは行わない (`blocking`)。
    async fn maintain(&self, settings: &AppSettings) -> usize {
        let mut pruned = 0;
        // 日時の範囲を超えるほど長い保存期間 (設定ファイルを手で書いたときなど) は、消さない。
        if settings.retention_days > 0
            && let Some(cutoff) =
                Utc::now().checked_sub_signed(Duration::days(settings.retention_days.into()))
        {
            match self.blocking(move |store| store.prune(cutoff)).await {
                Ok(count) => pruned = count,
                Err(err) if is_stopped(&err) => {}
                Err(err) => tracing::error!("古い記事を消せません: {err:#}"),
            }
            if pruned > 0 {
                // 消した記事の報告で決まっていた結果があれば、突き合わせを作り直す。
                self.wake_analysis();
            }
        }
        // カタログを未取得のときは、保存済みの記事の公開区分を確認できない。
        if let Some(dir) = settings.legacy_export_dir.clone()
            && self.catalog_status().checked_at.is_some()
            && let Err(err) = self.export_legacy(dir).await
            && !is_stopped(&err)
        {
            tracing::error!("旧形式を書き出せません: {err:#}");
        }

        let now = SystemTime::now();
        let due = self.0.last_image_prune.lock().is_none_or(|last| {
            now.duration_since(last).unwrap_or_default() > StdDuration::from_secs(24 * 3600)
        });
        if due && !self.stopping() {
            *self.0.last_image_prune.lock() = Some(now);
            let images = self.0.images.clone();
            let older_than = now - StdDuration::from_secs(IMAGE_CACHE_DAYS * 24 * 3600);
            // ファイルを消すだけなので、終わるときに待つ処理には数えない (消しかけで終わっても害がない)。
            let prune =
                tokio::task::spawn_blocking(move || images.prune(older_than, IMAGE_CACHE_BYTES));
            let _ = self.unless_stopped(prune).await;
        }
        pruned
    }

    /// 書き出しだけを直列にする。画像のコピーやファイルの置き換え中も共有ストアを使える。
    async fn export_legacy(&self, dir: std::path::PathBuf) -> Result<()> {
        let services = self.clone();
        let work = move || {
            let _export = services.0.legacy_export.lock();
            if services.stopping() {
                return Err(Stopped.into());
            }
            let store = Store::open_legacy_reader(&services.paths().database_file())?;
            #[cfg(test)]
            services.pause(Pause::LegacyExport);
            write_legacy(&store, &dir, &services.hidden_sources(), services.images())
        };
        self.0
            .tasks
            .spawn_blocking_on(work, self.0.runtime.handle())
            .await
            .context("旧形式の書き出しが中断されました")?
    }

    /// サービスの処理からストアを使う。tokio のブロッキング用スレッドで動かし、終わるときに待つ処理として
    /// 数える (待っている側が取り消されても、始まった書き込みは終わるまで待つ)。
    ///
    /// ロックを取ったあとで止める合図を確かめ、合図のあとなら `f` を呼ばずに [`Stopped`] の誤りを返す
    /// (終わる途中で書き込みを始めない。ストアを閉じたあとも、合図のあとなので同じ)。合図の前に
    /// ロックを取った `f` は、合図が来ても最後まで行う。
    async fn blocking<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let services = self.clone();
        let work = move || {
            #[cfg(test)]
            services.pause(Pause::StoreLock);
            let mut store = services.0.store.lock();
            if services.stopping() {
                return Err(Stopped.into());
            }
            f(store.as_mut().context(STORE_CLOSED)?)
        };
        self.0
            .tasks
            .spawn_blocking_on(work, self.0.runtime.handle())
            .await
            .context("ストアの処理が中断されました")?
    }
}

// ---- 取得 URL で取れなかった画像の取り直し ----

impl Services {
    /// 記録した取得 URL (`failed_url`) で取れなかった (署名の期限が切れたかもしれない) 画像の参照の取り直しを
    /// 頼む。待たない。頼みのまとめ方と上限は [`RecoveryQueue`] が決める。
    pub fn request_image_recovery(&self, source_id: &str, key: &str, failed_url: Option<&str>) {
        let accepted = self
            .0
            .recovery
            .lock()
            .request(source_id, key, failed_url, Instant::now());
        if accepted {
            tracing::debug!(source = source_id, "画像の取り直しを受けました: {key}");
            self.0.recovery_wake.notify_one();
        }
    }

    /// 画像の取り直しの待ち行列を回す。止める合図で抜ける (取り直しの途中なら取り消す。始まった
    /// ストアへの書き込みと取得は、それぞれが合図を見て終わる)。
    async fn image_recovery_loop(self) {
        while !self.stopping() {
            let busy = self.running();
            let next = self.0.recovery.lock().next_due(Instant::now(), &busy);
            let wait = async {
                match next {
                    Some(at) => {
                        tokio::select! {
                            () = tokio::time::sleep_until(tokio::time::Instant::from_std(at)) => {}
                            () = self.0.recovery_wake.notified() => {}
                        }
                    }
                    None => self.0.recovery_wake.notified().await,
                }
            };
            if self.unless_stopped(wait).await.is_none() {
                break;
            }
            let busy = self.running();
            let batches = self.0.recovery.lock().take_due(Instant::now(), &busy);
            for batch in batches {
                if self
                    .unless_stopped(self.recover_images(batch))
                    .await
                    .is_none()
                {
                    return;
                }
            }
        }
    }

    /// 1 つのソースの画像を取り直す。
    ///
    /// 画面が取れなかったあとで新しい取得 URL が記録されていれば、まずその URL で取る。取れなければソースを
    /// 取り直す。詳細のあるソースは、その画像を持つ記事の詳細を取り直す (`RunInput::recheck_ids`。本文の画像は
    /// 詳細を取らないと新しい取得 URL が記録されない)。詳細のないソースは、普通の取得で一覧から記録される。
    /// 取得のあとの先読みが画像をキャッシュに入れ、画面に知らせる ([`ServiceEvent::ImagesCached`])。
    async fn recover_images(&self, batch: RecoveryBatch) {
        let source_id = batch.source_id.clone();
        let Some(source) = self
            .sources()
            .into_iter()
            .find(|source| source.id() == source_id && source.enabled)
        else {
            return;
        };
        let reference = |key: &str| image_ref::reference_url(&source_id, key);
        // 定期の取得の先読みなどで、もう入った画像は、画面に読み直させるだけでよい。
        let (cached, missing): (Vec<RecoveryItem>, Vec<RecoveryItem>) = batch
            .items
            .into_iter()
            .partition(|item| self.0.images.contains(&reference(&item.key)));
        self.announce_cached(cached.iter().map(|item| reference(&item.key)).collect());
        if missing.is_empty() {
            return;
        }
        // 取得に失敗しているソースは、その待ち時間が明けるまで待つ (取り直しても取れず、待ち時間も延びる)。
        if let Some(wait) = self.failure_backoff(&source).await {
            tracing::debug!(source = %source_id, "取得の失敗の待ち時間が明けるまで、画像の取り直しを待ちます");
            let now = Instant::now();
            self.0
                .recovery
                .lock()
                .put_back(&source_id, missing, now, Some(now + wait));
            return;
        }
        // 画面が取れなかったあとで新しい取得 URL が記録されていれば (定期の取得など)、まずそれで取る。
        let missing = self.try_recorded_urls(&source_id, missing).await;
        if missing.is_empty() {
            return;
        }
        let keys: Vec<String> = missing.iter().map(|item| item.key.clone()).collect();
        let holders = match self.image_holders(&source_id, &keys).await {
            Ok(holders) => holders,
            Err(err) => {
                if !is_stopped(&err) {
                    tracing::warn!(source = %source_id, "画像を持つ記事を読めません: {err:#}");
                }
                return;
            }
        };
        let has_detail = source.config.detail.is_some();
        let plan = recovery_plan(has_detail, &keys, &holders);
        let (deferred, tried): (Vec<RecoveryItem>, Vec<RecoveryItem>) = missing
            .into_iter()
            .partition(|item| plan.deferred.contains(&item.key));
        if !deferred.is_empty() {
            // 1 回の取得で詳細を取り直せる記事の数を超えた画像は、次の取り直しに回す (試みには数えない)。
            self.0
                .recovery
                .lock()
                .put_back(&source_id, deferred, Instant::now(), None);
            self.0.recovery_wake.notify_one();
        }
        if tried.is_empty() {
            return;
        }
        tracing::info!(
            source = %source_id,
            "取得 URL で取れなかった画像 {} 件のため取り直します (詳細を取り直す記事 {} 件)",
            tried.len(),
            plan.recheck.len()
        );
        let outcomes = self
            .run_cycle(vec![FetchJob {
                source: source.clone(),
                prefetch: PrefetchMode::Wait,
                recheck: plan.recheck.clone(),
            }])
            .await;
        let Some(outcome) = outcomes.into_iter().next() else {
            // 取り出したあとで定期の取得などが始まっていた (か、終わる途中で取り消した)。それが終わって
            // から見直す (試みには数えない)。
            self.0
                .recovery
                .lock()
                .put_back(&source_id, tried, Instant::now(), None);
            self.0.recovery_wake.notify_one();
            return;
        };
        self.0.recovery.lock().finished(&source_id, Instant::now());

        let still: Vec<String> = tried
            .into_iter()
            .map(|item| item.key)
            .filter(|key| !self.0.images.contains(&reference(key)))
            .collect();
        if still.is_empty() {
            return;
        }
        let after = match self.image_holders(&source_id, &still).await {
            Ok(after) => after,
            Err(err) => {
                if !is_stopped(&err) {
                    tracing::warn!(source = %source_id, "画像を持つ記事を読めません: {err:#}");
                }
                return;
            }
        };
        let decisions: Vec<(String, RecoveryOutcome)> = {
            let failures = self.0.image_failures.lock();
            still
                .into_iter()
                .map(|key| {
                    let misses: Vec<RecheckMiss> = plan
                        .rechecked
                        .get(&key)
                        .into_iter()
                        .flatten()
                        .filter_map(|id| outcome.recheck_misses.get(id).copied())
                        .collect();
                    let decision = recovery_outcome(&RecoveryFacts {
                        renewed: latest_seen(&after, &key) > latest_seen(&holders, &key),
                        failure: failures.get(&reference(&key)).copied(),
                        status: outcome.summary.status,
                        has_detail,
                        misses: &misses,
                    });
                    (key, decision)
                })
                .collect()
        };
        let now = Instant::now();
        let mut retry = Vec::new();
        let mut not_before: Option<Instant> = None;
        let mut blocked = 0;
        let mut recovery = self.0.recovery.lock();
        for (key, decision) in decisions {
            match decision {
                RecoveryOutcome::Transient { not_before: wait } => {
                    not_before = not_before.max(wait);
                    retry.push(key);
                }
                RecoveryOutcome::Blocked => {
                    blocked += 1;
                    recovery.give_up(&source_id, &key);
                    tracing::info!(source = %source_id, "新しい取得 URL でも画像を取れません: {key}");
                }
                RecoveryOutcome::NotFound => {
                    recovery.give_up(&source_id, &key);
                    tracing::info!(
                        source = %source_id,
                        "画像の新しい取得 URL が見つかりません (記事が消えた・本文から画像が外れたなど): {key}"
                    );
                }
            }
        }
        if blocked >= RECOVERY_PAUSE_AFTER {
            // WAF などで、取り直しても取れないらしい。しばらく頼みを受けない。
            tracing::warn!(
                source = %source_id,
                "新しい取得 URL でも取れない画像が {blocked} 件あったため、画像の取り直しを休みます"
            );
            recovery.pause(&source_id, now + RECOVERY_PAUSE);
        } else if !retry.is_empty() {
            let retried = recovery.retry_later(&source_id, &retry, now, not_before);
            tracing::info!(
                source = %source_id,
                "時間をおけば取れそうな画像 {} 件のうち {retried} 件を、あとで取り直します",
                retry.len()
            );
        }
        drop(recovery);
        self.0.recovery_wake.notify_one();
    }

    /// 画像がキャッシュに入ったことを画面に知らせる (失敗を覚えている画像を読み直させる)。
    fn announce_cached(&self, available: Vec<String>) {
        if !available.is_empty() {
            let _ = self.0.events.send(ServiceEvent::ImagesCached {
                available,
                changed: Vec::new(),
            });
        }
    }

    /// 記録した取得 URL が、画面が取れなかった URL と違う画像 (失敗のあとで取得があった。予約し直した頼みは
    /// 記録した URL そのもの) を、ソースを取り直す前に、その URL で取ってみる。取れなかった画像を返す。
    async fn try_recorded_urls(
        &self,
        source_id: &str,
        items: Vec<RecoveryItem>,
    ) -> Vec<RecoveryItem> {
        let id = source_id.to_string();
        let keys: Vec<String> = items.iter().map(|item| item.key.clone()).collect();
        let recorded: HashMap<String, String> = self
            .blocking(move |store| {
                let mut recorded = HashMap::new();
                for key in keys {
                    if let Some(url) = store.image_fetch_url(&id, &key)? {
                        recorded.insert(key, url);
                    }
                }
                Ok(recorded)
            })
            .await
            .unwrap_or_default();
        let attempts: Vec<(String, String)> = items
            .iter()
            .filter_map(|item| {
                let url = recorded.get(&item.key)?;
                (item.failed_url.as_deref() != Some(url.as_str()))
                    .then(|| (image_ref::reference_url(source_id, &item.key), url.clone()))
            })
            .collect();
        if attempts.is_empty() {
            return items;
        }
        let results = tokio::select! {
            biased;
            () = self.source_removed(source_id) => return Vec::new(),
            results = self.download_images(attempts, true, PrefetchMode::Wait) => results,
        };
        let mut available = Vec::new();
        {
            let now = Instant::now();
            let mut failures = self.0.image_failures.lock();
            for (key, url, result) in results {
                match result {
                    Ok(_) => {
                        failures.remove(&key);
                        available.push(key);
                    }
                    Err(err) => {
                        tracing::debug!(
                            source = source_id,
                            "記録した取得 URL でも画像を取れません: {url}: {err:#}"
                        );
                        let failure = ImageFailure::after(failures.get(&key), &err, now);
                        failures.insert(key, failure);
                    }
                }
            }
        }
        let got: HashSet<String> = available.iter().cloned().collect();
        self.announce_cached(available);
        items
            .into_iter()
            .filter(|item| !got.contains(&image_ref::reference_url(source_id, &item.key)))
            .collect()
    }

    /// 取得に失敗しているソースの、次の定期の取得までの待ち時間 (失敗が続くと延ばした間隔)。
    async fn failure_backoff(&self, source: &ResolvedSource) -> Option<StdDuration> {
        let id = source.id().to_string();
        let state = self
            .blocking(move |store| Ok(store.source_states()?.remove(&id)))
            .await
            .ok()
            .flatten()?;
        if state.consecutive_failures == 0 {
            return None;
        }
        let next = next_fetch(self.settings().interval_for(&source.config), Some(&state))?;
        (next.at - Utc::now()).to_std().ok()
    }

    /// 画像の参照を持つ記事 (鍵ごと)。
    async fn image_holders(
        &self,
        source_id: &str,
        keys: &[String],
    ) -> Result<HashMap<String, Vec<ImageHolder>>> {
        let source_id = source_id.to_string();
        let keys = keys.to_vec();
        self.blocking(move |store| {
            keys.into_iter()
                .map(|key| {
                    let holders = store.image_holders(&source_id, &key)?;
                    Ok((key, holders))
                })
                .collect()
        })
        .await
    }
}

/// 画面の HTTP クライアントは、画像の参照の取得 URL をストアで引き、取れなければ取り直しを頼む。
impl crate::http_client::ReferenceImages for Services {
    fn fetch_url(&self, source_id: &str, key: &str) -> Option<String> {
        self.image_fetch_url(source_id, key)
    }

    fn request_recovery(&self, source_id: &str, key: &str, failed_url: Option<&str>) {
        self.request_image_recovery(source_id, key, failed_url);
    }
}

/// 取り直したあとも取れなかった画像の扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryOutcome {
    /// 時間をおけば取れそう (一覧・詳細・画像の通信の失敗・5xx・429)。回数の上限の中で、あとで試す
    /// (`not_before` は配信元が指定した待ち時間)。
    Transient { not_before: Option<Instant> },
    /// 新しい取得 URL でも取れない (403 など)。期限切れではないらしい (配信元の WAF・権限など)。諦める。
    Blocked,
    /// 新しい取得 URL が記録されなかった (記事が一覧からも詳細からも消えた・本文から画像が外れた)。諦める。
    NotFound,
}

/// 取り直しの結果を決める材料。
struct RecoveryFacts<'a> {
    /// 取り直しで、新しい取得 URL が記録されたか。
    renewed: bool,
    /// 先読みで取れなかった理由 (取り直しの取得のもの)。
    failure: Option<ImageFailure>,
    /// 取り直しの取得の結果。
    status: RunStatus,
    has_detail: bool,
    /// 詳細を取り直した記事のうち、取れなかったものの理由。
    misses: &'a [RecheckMiss],
}

fn recovery_outcome(facts: &RecoveryFacts<'_>) -> RecoveryOutcome {
    if facts.renewed {
        return match facts.failure {
            Some(failure) if failure.transient => RecoveryOutcome::Transient {
                not_before: failure.not_before,
            },
            _ => RecoveryOutcome::Blocked,
        };
    }
    // 新しい取得 URL が記録されなかった。一覧 (詳細のないソースでは一覧の一部) や詳細を取れなかったなら、
    // 時間をおけば記録されるかもしれない。
    let list_failed = facts.status == RunStatus::Failed
        || (!facts.has_detail && facts.status == RunStatus::Partial);
    if list_failed || facts.misses.contains(&RecheckMiss::Failed) {
        return RecoveryOutcome::Transient { not_before: None };
    }
    RecoveryOutcome::NotFound
}

/// 画像の参照の取得 URL を、どれかの記事で最後に記録した時刻。
fn latest_seen(holders: &HashMap<String, Vec<ImageHolder>>, key: &str) -> Option<DateTime<Utc>> {
    holders
        .get(key)
        .and_then(|held| held.iter().map(|holder| holder.seen_at).max())
}

/// 取り直しの取得で詳細を取り直す記事。
#[derive(Debug, Default, PartialEq, Eq)]
struct RecoveryPlan {
    /// 詳細を取り直す記事の外部 ID。
    recheck: HashSet<String>,
    /// 画像ごとの、詳細を取り直す記事。
    rechecked: HashMap<String, Vec<String>>,
    /// 1 回の取得で詳細を取り直せる記事の数を超えたため、次の取り直しに回す画像。
    deferred: HashSet<String>,
}

/// 詳細のあるソースでは、画像を持つ記事を、取得 URL を新しく記録した記事から画像ごとに
/// [`RECOVERY_HOLDERS_PER_IMAGE`] 件、合わせて [`RECOVERY_RECHECK_LIMIT`] 件まで詳細を取り直す。記事の `image_url`
/// にある画像でも詳細から取ったものかもしれず、一覧の取得だけで新しい取得 URL が記録されるとは限らないので、
/// 一覧の画像かどうかでは分けない (取り直しはまれで、詳細の取得は少ない)。詳細のないソースは、普通の取得で
/// 一覧から新しい取得 URL が記録される。
fn recovery_plan(
    has_detail: bool,
    keys: &[String],
    holders: &HashMap<String, Vec<ImageHolder>>,
) -> RecoveryPlan {
    let mut plan = RecoveryPlan::default();
    if !has_detail {
        return plan;
    }
    for key in keys {
        let chosen: Vec<String> = holders
            .get(key)
            .into_iter()
            .flatten()
            .take(RECOVERY_HOLDERS_PER_IMAGE)
            .map(|holder| holder.external_id.clone())
            .collect();
        let added = chosen
            .iter()
            .filter(|id| !plan.recheck.contains(*id))
            .count();
        if plan.recheck.len() + added > RECOVERY_RECHECK_LIMIT {
            plan.deferred.insert(key.clone());
            continue;
        }
        plan.recheck.extend(chosen.iter().cloned());
        plan.rechecked.insert(key.clone(), chosen);
    }
    plan
}

// ---- 予定の読み取り ----

impl Services {
    /// 予定の読み取りを促す。読み直しが要る記事がなければ何もしない。
    fn wake_analysis(&self) {
        self.0.analysis_wake.notify_one();
    }

    /// 予定の読み取りの待ち行列。起動時と、促されるたびに、読み直しが要る記事がなくなるまで読む。
    /// 止める合図で抜ける。
    async fn analysis_loop(self) {
        while !self.stopping() {
            self.drain_analysis().await;
            tokio::select! {
                biased;
                () = self.0.stop.cancelled() => break,
                () = self.0.analysis_wake.notified() => {}
            }
        }
    }

    /// 読み直しが要る記事がなくなるまで読む。止める合図のあとは次の回を読まない。
    async fn drain_analysis(&self) {
        let mut cursor = None;
        while !self.stopping() {
            match self.analyze_batch(&mut cursor).await {
                Ok(true) => {}
                Ok(false) => break,
                Err(err) if is_stopped(&err) => break,
                Err(err) => {
                    // 次に促されたときにやり直す。記事の保存には関わらない。
                    tracing::error!("予定を読み取れません: {err:#}");
                    break;
                }
            }
        }
    }

    /// 読み直しが要る記事を新しい順に [`ANALYSIS_BATCH`] 件ずつ読み、結果をまとめて保存する。
    /// 続きか、先頭からの再確認が必要なら `true`。位置はこの一巡の間だけ持つ。
    ///
    /// 読むあいだはストアのロックを外す。保存のときに記事の版を照合し、読んでいるあいだに中身が
    /// 変わった記事・消えた記事の結果は捨てる (変わった記事は次の一巡で読み直す)。
    ///
    /// 止める合図が立ったら、記事 1 件の切れ目で読むのをやめ、その回の結果は保存しない
    /// (保存されていないので、次の起動のときに読み直す)。
    async fn analyze_batch(&self, cursor: &mut Option<AnalysisCursor>) -> Result<bool> {
        let sources = self.0.sources_version.subscribe();
        let contexts = Arc::new(self.analysis_contexts());
        let fingerprints: Arc<[(String, String)]> = contexts
            .iter()
            .map(|(id, context)| (id.clone(), context.fingerprint.clone()))
            .collect();
        let extractor = gnn_schedule::extractor_id();
        // 最初の予定を待たせない。続きは本文をため込まず、解析結果だけをまとめる。
        let batches = if cursor.is_none() {
            1
        } else {
            ANALYSIS_BATCHES_PER_SAVE
        };
        let mut results = Vec::new();
        for _ in 0..batches {
            let after = *cursor;
            let fingerprints = fingerprints.clone();
            let ((inputs, next), stale) = {
                let extractor = extractor.clone();
                self.blocking(move |store| {
                    Ok((
                        store.pending_analyses_after(
                            &extractor,
                            &fingerprints,
                            ANALYSIS_BATCH,
                            after,
                        )?,
                        store.has_stale_schedules()?,
                    ))
                })
                .await?
            };
            // 末尾なら、ためた結果を保存してから先頭に戻る。巡回中の追加や変更も拾う。
            *cursor = next.filter(|_| inputs.len() == ANALYSIS_BATCH);
            if inputs.is_empty() {
                if results.is_empty() && !stale {
                    return Ok(after.is_some());
                }
                break;
            }
            let stop = self.0.stop.clone();
            let contexts = contexts.clone();
            let extractor = extractor.clone();
            let batch = self
                .0
                .tasks
                .spawn_blocking_on(
                    move || analyze(&inputs, &contexts, &extractor, &stop),
                    self.0.runtime.handle(),
                )
                .await
                .context("予定の読み取りが中断されました")?;
            results.extend(batch);
            // 記事の削除などで表が古くなっているときは次の解析を待たずに直す。
            if cursor.is_none() || stale || sources.has_changed()? {
                break;
            }
        }
        // 途中でやめた回の結果は、止める合図のあとなので保存されない (`blocking`)。
        let saved = self
            .blocking(move |store| {
                // 解析中に購読や文脈が変わっていたら、古い条件の結果を保存せず次の一巡で拾う。
                if sources.has_changed()? {
                    return Ok(None);
                }
                store
                    .save_analyses(&results, &mut reconcile_source)
                    .map(Some)
            })
            .await?;
        let Some(saved) = saved else {
            *cursor = None;
            return Ok(true);
        };
        if saved.saved + saved.discarded > 0 {
            tracing::debug!(
                "予定を {} 件読み取りました (中身が変わった・消えた記事 {} 件の結果は捨てました)",
                saved.saved,
                saved.discarded
            );
        }
        if !saved.rebuilt.is_empty() {
            let _ = self.0.events.send(ServiceEvent::ScheduleChanged {
                sources: saved.rebuilt,
            });
        }
        // 予定表を作り直すだけの回でも、読めない結果を消して未解析に戻すことがある。
        Ok(true)
    }

    /// 予定を読むソース (on のお知らせのソース) と、その文脈。
    fn analysis_contexts(&self) -> HashMap<String, AnalysisContext> {
        self.0
            .shared
            .read()
            .resolved
            .iter()
            .filter(|source| source.enabled && source.config.channel == Channel::News)
            .map(|source| (source.id().to_string(), AnalysisContext::of(&source.config)))
            .collect()
    }

    /// 本文を取り直して追記 (完了・延長・中止など) を確かめたいメンテナンスの記事の外部 ID。
    async fn recheck_ids(&self, source_id: &str, now: DateTime<Utc>) -> HashSet<String> {
        let source_id = source_id.to_string();
        // 細かい判断は `agenda::needs_recheck` が行う。ここでは表から範囲で候補を絞る。
        let from = now - agenda::LOAD_BEHIND;
        let to = now + agenda::RECHECK_AHEAD + Duration::days(1);
        let candidates = self
            .blocking(move |store| store.recheck_candidates(&source_id, from, to))
            .await;
        match candidates {
            Ok(candidates) => candidates
                .into_iter()
                .filter(|(_, item)| match &item.detail {
                    AgendaDetail::Maintenance(maintenance) => {
                        agenda::needs_recheck(maintenance, now)
                    }
                    AgendaDetail::Period(_) => false,
                })
                .map(|(external_id, _)| external_id)
                .collect(),
            Err(err) if is_stopped(&err) => HashSet::new(),
            Err(err) => {
                tracing::warn!("本文を取り直す記事を決められません: {err:#}");
                HashSet::new()
            }
        }
    }
}

/// 記事の予定を読む。スレッドごとに抽出器を 1 つ持つ (辞書はプロセスで共有される)。
///
/// 抽出器が止まった (panic) 記事は失敗として残し、その抽出器は作り直す。`stop` が立ったら、
/// 残りの記事は読まずに戻る (呼び出し側はその回の結果を保存しない)。
fn analyze(
    inputs: &[AnalysisInput],
    contexts: &HashMap<String, AnalysisContext>,
    extractor_id: &str,
    stop: &CancellationToken,
) -> Vec<AnalysisResult> {
    thread_local! {
        static EXTRACTOR: RefCell<Option<gnn_schedule::Extractor>> = const { RefCell::new(None) };
    }
    EXTRACTOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        inputs
            .iter()
            .take_while(|_| !stop.is_cancelled())
            .filter_map(|input| {
                let context = contexts.get(&input.source_id)?;
                let article = gnn_schedule::Article {
                    title: &input.title,
                    body_html: &input.body_html,
                    body_text: &input.body_text,
                    context: gnn_schedule::Context {
                        published: input.published,
                        first_seen_at: input.first_seen_at,
                        timezone: context.timezone,
                        server_timezone: context.server_timezone,
                    },
                };
                let extractor = slot.get_or_insert_with(gnn_schedule::Extractor::new);
                let outcome = match catch_unwind(AssertUnwindSafe(|| extractor.extract(&article))) {
                    Ok(schedule) => Ok(schedule),
                    Err(panic) => {
                        // 途中で止まった解析器の作業領域は使い回さない。
                        *slot = None;
                        let message = panic_message(panic.as_ref());
                        tracing::error!(
                            entry_id = input.entry_id,
                            "予定の読み取りに失敗しました: {message}"
                        );
                        Err(message)
                    }
                };
                Some(AnalysisResult {
                    entry_id: input.entry_id,
                    revision: input.revision,
                    extractor: extractor_id.to_string(),
                    context: context.fingerprint.clone(),
                    analyzed_at: Utc::now(),
                    outcome,
                })
            })
            .collect()
    })
}

/// 同じソースの記事を突き合わせる。突き合わせが止まったら (panic)、記事の記述のままにする。
fn reconcile_source(articles: &[SourceSchedule]) -> Vec<Resolution> {
    let input: Vec<gnn_schedule::SourceArticle<'_>> = articles
        .iter()
        .map(|article| gnn_schedule::SourceArticle {
            entry_id: article.entry_id,
            published: article.published,
            first_seen_at: article.first_seen_at,
            schedule: &article.schedule,
        })
        .collect();
    match catch_unwind(AssertUnwindSafe(|| gnn_schedule::reconcile(&input))) {
        Ok(resolved) => resolved
            .into_iter()
            .map(|resolved| Resolution {
                entry_id: resolved.entry_id,
                index: resolved.index,
                disposition: resolved.disposition,
                planned: resolved.planned,
                actual: resolved.actual,
                changes: resolved.changes,
                ongoing: resolved.ongoing,
                resolved_by: resolved.resolved_by,
                reports: resolved.reports,
            })
            .collect(),
        Err(panic) => {
            tracing::error!(
                "予定の突き合わせに失敗しました: {}",
                panic_message(panic.as_ref())
            );
            Vec::new()
        }
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|message| message.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "理由は分かりません".to_string())
}

/// 使わない成人向けのソースを除き、旧形式から取り込んだ画像だけをコピーする。
fn write_legacy(
    store: &Store,
    dir: &std::path::Path,
    hidden: &BTreeSet<String>,
    images: &ImageCache,
) -> Result<()> {
    store.export_legacy(
        &dir.join("game_info.jsonl"),
        hidden,
        Utc::now(),
        |body, legacy| export_legacy_images(body, images, dir, legacy),
    )
}

/// 旧形式を取り込んだ結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyImportSummary {
    pub total: usize,
    pub added: usize,
    pub skipped: usize,
    /// 画像キャッシュに入れた手元の画像の数。
    pub images: usize,
}

impl Services {
    /// `game_info.jsonl` の記事を取り込む。同期的に動くので画面のスレッドでは呼ばない。
    pub fn import_legacy(&self, path: &std::path::Path) -> Result<LegacyImportSummary> {
        let import = gnn_core::legacy::read_jsonl(path)?;
        let dir = path
            .parent()
            .context("旧形式ファイルの場所が分かりません")?;
        let mut images = 0;
        let rows: Vec<(String, EntryDraft)> = import
            .rows
            .into_iter()
            .map(|(source_id, mut draft)| {
                if let Some(body) = draft.body_html.as_mut() {
                    let (localized, count) = localize_legacy_images(body, &self.0.images, dir);
                    *body = localized;
                    images += count;
                }
                (source_id, draft)
            })
            .collect();
        let added = self.with_store(|store| store.import_legacy(&rows, Utc::now()))?;
        if added > 0 {
            // 取り込んだ本文から予定を読む (旧形式の `time_range` は使わない)。
            self.wake_analysis();
        }
        Ok(LegacyImportSummary {
            total: rows.len(),
            added,
            skipped: import.skipped.len(),
            images,
        })
    }

    /// 手元だけのソースの記事を消す。同期的に動くので画面のスレッドでは呼ばない。
    pub fn delete_entries_of(&self, id: &str) -> Result<usize> {
        if self.has_source(id) {
            bail!("使っているソースの記事は消せません");
        }
        self.with_store(|store| store.delete_source(id))
    }

    /// 整理の確認に出すソース ID と記事数。取得中・取得待ちのソースは対象から外す。
    pub fn article_cleanup_preview(&self) -> Result<Vec<(String, usize)>> {
        self.with_store(|store| {
            let counts = store.entry_counts(Channel::News)?;
            let shared = self.0.shared.read();
            let running = self.0.running.lock();
            Ok(counts
                .into_iter()
                .filter(|(id, _)| !running.contains(id) && shared.can_clean_articles(id))
                .collect())
        })
    }

    /// 確認に出したソースのうち、いまも整理できるものだけを消す。
    pub fn cleanup_articles(&self, preview: &[(String, usize)]) -> Result<usize> {
        let removed = self.with_store(|store| {
            if self.stopping() {
                return Err(Stopped.into());
            }
            // ストアを先に取り、削除が済むまで有効化や取得の開始と排他する。
            let shared = self.0.shared.read();
            let running = self.0.running.lock();
            let ids = preview.iter().filter_map(|(id, _)| {
                (!running.contains(id) && shared.can_clean_articles(id)).then_some(id.as_str())
            });
            store.delete_sources(ids)
        })?;
        if removed > 0 {
            tracing::info!(removed, "使っていないソースの記事を整理しました");
            self.wake_analysis();
            let _ = self.0.events.send(ServiceEvent::EntriesChanged);
        }
        Ok(removed)
    }
}

/// 旧形式から取り込んだ画像の URL (`https://legacy-image.invalid/<鍵>`) のホスト。手元のファイルから取り込んだ
/// もので、キャッシュから消えると取り直せない。
pub const LEGACY_IMAGE_HOST: &str = "legacy-image.invalid";

const MISSING_LEGACY_IMAGE: &str = "[画像を復元できません]";

static LEGACY_IMG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"(<img\b[^>]*?\ssrc=")([^"]+)("[^>]*>)"#).expect("regex")
});

fn legacy_image_extension(bytes: &[u8]) -> Option<&'static str> {
    use image::ImageFormat;
    match image::guess_format(bytes).ok()? {
        ImageFormat::Png => Some("png"),
        ImageFormat::Jpeg => Some("jpg"),
        ImageFormat::Gif => Some("gif"),
        ImageFormat::WebP => Some("webp"),
        ImageFormat::Bmp => Some("bmp"),
        ImageFormat::Ico => Some("ico"),
        _ => None,
    }
}

/// 本文の内部参照はキャッシュだけから取り出す。元ファイルの再読込や通信はしない。
fn export_legacy_images(
    body: &mut String,
    images: &ImageCache,
    dir: &std::path::Path,
    legacy: bool,
) -> Result<()> {
    let mut out = String::new();
    let mut last = 0;
    for caps in LEGACY_IMG.captures_iter(body) {
        let src = gnn_core::text::decode_entities(&caps[2]);
        let key = src.strip_prefix("https://legacy-image.invalid/");
        if key.is_none() && legacy_local_path(&src).is_none() {
            continue;
        }
        let tag = caps.get(0).expect("img");
        out.push_str(&body[last..tag.start()]);
        last = tag.end();

        if legacy
            && key.is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            && images
                .path_for(&src)
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file())
            && let Some(bytes) = images.read_checked(&src).state.bytes()
            && let Some(ext) = legacy_image_extension(bytes)
        {
            let name = gnn_core::legacy::write_image(dir, bytes, ext)?;
            out.push_str(&caps[1]);
            out.push_str(&name);
            out.push_str(&caps[3]);
        } else {
            out.push_str(MISSING_LEGACY_IMAGE);
        }
    }
    if last > 0 {
        out.push_str(&body[last..]);
        *body = out;
    }
    Ok(())
}

/// 旧形式の本文にある手元の画像 (`http://asset.localhost/C:/...` や `file:///C:/...`) を
/// 画像キャッシュに入れ、`src` をキャッシュの URL に置き換える。
///
/// gpui の画像は URL として読み込まれるため、手元のパスのままでは表示できない。
/// キャッシュの URL は `.invalid` ドメインなので、キャッシュになければ外へは取りに行かない。
fn localize_legacy_images(
    body: &str,
    images: &ImageCache,
    dir: &std::path::Path,
) -> (String, usize) {
    let mut count = 0;
    let localized = LEGACY_IMG.replace_all(body, |caps: &regex::Captures<'_>| {
        let src = gnn_core::text::decode_entities(&caps[2]);
        let file = if let Some(path) = legacy_local_path(&src) {
            std::fs::read(&path).ok().map(|bytes| (path, bytes))
        } else {
            gnn_core::legacy::read_image(dir, &src)
                .filter(|bytes| legacy_image_extension(bytes).is_some())
                .map(|bytes| (dir.join(&src), bytes))
        };
        let replaced = file.and_then(|(path, bytes)| {
            let digest = sha2::Digest::finalize(<sha2::Sha256 as sha2::Digest>::new_with_prefix(
                path.display().to_string().as_bytes(),
            ));
            let url = format!("https://{LEGACY_IMAGE_HOST}/{}", hex::encode(&digest[..16]));
            images.write(&url, &bytes).ok()?;
            Some(url)
        });
        match replaced {
            Some(url) => {
                count += 1;
                format!("{}{url}{}", &caps[1], &caps[3])
            }
            None if src.starts_with("https://legacy-image.invalid/")
                || src.starts_with(gnn_core::legacy::IMAGE_PREFIX) =>
            {
                MISSING_LEGACY_IMAGE.to_string()
            }
            None => caps[0].to_string(),
        }
    });
    (localized.into_owned(), count)
}

/// 旧形式の画像の場所を手元のパスにする。手元の画像でなければ `None`。
fn legacy_local_path(src: &str) -> Option<std::path::PathBuf> {
    let file_url = if let Some(rest) = src.strip_prefix("http://asset.localhost/") {
        format!("file:///{rest}")
    } else if src.starts_with("file:///") {
        src.to_string()
    } else if src.len() > 2 && src.as_bytes()[1] == b':' && src.as_bytes()[0].is_ascii_alphabetic()
    {
        return Some(std::path::PathBuf::from(src));
    } else {
        return None;
    };
    url::Url::parse(&file_url).ok()?.to_file_path().ok()
}

/// 本文 HTML の `<img src>` を集める。
pub fn image_sources(html: &str) -> Vec<String> {
    image_sources_iter(html).collect()
}

/// 本文に現れる順に画像の URL を返す。先頭の画像だけが必要なら残りは走査しない。
pub(crate) fn image_sources_iter(html: &str) -> impl Iterator<Item = String> + '_ {
    static SRC: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"<img\b[^>]*?\bsrc="([^"]+)""#).expect("regex")
    });
    SRC.captures_iter(html)
        .map(|caps| gnn_core::text::decode_entities(&caps[1]))
}

/// 下書きの画像のうち先読みするもの (キャッシュの鍵, 取りに行く URL)。鍵は、宣言
/// (`url_identity.images`) に合う画像なら保存する本文と同じ参照、ほかは URL そのもの。同じ鍵は 1 つにする。
pub fn prefetch_targets(identity: &ImageIdentity, drafts: &[EntryDraft]) -> Vec<(String, String)> {
    // 最初に現れた位置を鍵ごとに記録する。長い鍵を複製せず、最後に表から出力へ移す。
    let mut positions = HashMap::new();
    let mut targets = Vec::new();
    for draft in drafts {
        let urls = draft.image_url.iter().cloned().chain(
            draft
                .body_html
                .as_deref()
                .into_iter()
                .flat_map(image_sources_iter),
        );
        for url in urls {
            // 保存済みの参照 (詳細を取り直さなかった記事の画像) や旧形式の画像は、ここでは取れない。
            if !url.starts_with("http") || ImageCache::is_internal(&url) {
                continue;
            }
            let key = identity.identify(&url).into_owned();
            if let std::collections::hash_map::Entry::Vacant(slot) = positions.entry(key) {
                slot.insert(targets.len());
                targets.push((String::new(), url));
            }
        }
    }
    for (key, index) in positions {
        targets[index].0 = key;
    }
    targets
}

/// 通信を取り消したときも、待ち行列に持っている鍵をすべて返す。
struct PrefetchReservation {
    services: Services,
    keys: Vec<String>,
}

impl PrefetchReservation {
    fn new(services: &Services) -> Self {
        Self {
            services: services.clone(),
            keys: Vec::new(),
        }
    }

    fn reserve(&mut self, key: &str) -> bool {
        let key = ImageCache::normalize(key);
        let mut pending = self.services.0.prefetch_keys.lock();
        if pending.len() >= IMAGE_PREFETCH_LIMIT || !pending.insert(key.clone()) {
            return false;
        }
        self.keys.push(key);
        true
    }

    async fn wait(services: &Services, key: &str) -> Self {
        let mut reservation = Self::new(services);
        loop {
            // 空きを調べる前に合図を用意する。調べてから await するまでの解放も見落とさない。
            let released = services.0.prefetch_released.notified();
            if reservation.reserve(key) {
                return reservation;
            }
            released.await;
        }
    }
}

impl Drop for PrefetchReservation {
    fn drop(&mut self) {
        if self.keys.is_empty() {
            return;
        }
        let mut pending = self.services.0.prefetch_keys.lock();
        for key in &self.keys {
            pending.remove(key);
        }
        drop(pending);
        self.services.0.prefetch_released.notify_waiters();
    }
}

/// 先読みで入れた・入れ直した画像の鍵。
#[derive(Debug, Default)]
struct PrefetchReport {
    /// キャッシュになかった画像を入れた。
    available: Vec<String>,
    /// 配信元で差し替わっていたので入れ直した。
    changed: Vec<String>,
}

/// 先読みで取りに行く画像 (キャッシュの鍵, 取りに行く URL)。
#[derive(Debug, Default, PartialEq, Eq)]
struct PrefetchPlan {
    /// キャッシュにない画像。
    missing: Vec<(String, String)>,
    /// 確かめ直す画像。
    stale: Vec<(String, String)>,
}

/// 確かめた時刻が今より先 (時計を戻したなど) でも、この幅までは確かめ直さない。
const CLOCK_SKEW: StdDuration = StdDuration::from_secs(3600);

/// 先読みで取りに行く画像 (キャッシュの鍵, 取りに行く URL)。キャッシュにない画像と、確かめ直す画像を分けて返す。
///
/// 確かめ直すのは、確かめてから [`IMAGE_REVALIDATE_AFTER`] たった画像 (確かめた時刻が [`CLOCK_SKEW`] を超えて
/// 未来のものも、確かめて今に直す)。前に取れなかった画像 (`failures`) は、次に試してよい時刻 (`at` と比べる) まで
/// 除き、確かめた時刻の古いものから [`IMAGE_REVALIDATE_LIMIT`] 件・キャッシュの大きさで [`IMAGE_REVALIDATE_BYTES`]
/// まで。キャッシュにない画像は取得のたびに取りに行く (署名付きの URL は取得のたびに新しくなる) が、配信元が
/// 待ち時間 (Retry-After) を指定していれば、それが明けるまで待つ。
fn select_prefetch(
    images: &ImageCache,
    targets: Vec<(String, String)>,
    now: SystemTime,
    failures: &HashMap<String, ImageFailure>,
    at: Instant,
) -> PrefetchPlan {
    let mut missing = Vec::new();
    let mut stale = Vec::new();
    for (key, url) in targets {
        let failure = failures.get(&key);
        let Some(entry) = images.entry(&key) else {
            if failure
                .and_then(|failure| failure.not_before)
                .is_none_or(|not_before| not_before <= at)
            {
                missing.push((key, url));
            }
            continue;
        };
        let due = match now.duration_since(entry.checked_at) {
            Ok(age) => age >= IMAGE_REVALIDATE_AFTER,
            Err(ahead) => ahead.duration() > CLOCK_SKEW,
        };
        if due && failure.is_none_or(|failure| failure.retry_at <= at) {
            stale.push((entry, key, url));
        }
    }
    stale.sort_by_key(|(entry, _, _)| entry.checked_at);
    let mut bytes = 0u64;
    let mut picked = Vec::new();
    for (entry, key, url) in stale {
        if picked.len() >= IMAGE_REVALIDATE_LIMIT
            || (!picked.is_empty() && bytes + entry.size > IMAGE_REVALIDATE_BYTES)
        {
            break;
        }
        bytes += entry.size;
        picked.push((key, url));
    }
    PrefetchPlan {
        missing,
        stale: picked,
    }
}

/// `url` の画像を取り、キャッシュの `key` (画像の参照か、`url` そのもの) に入れる。キャッシュにあれば
/// 入れたときの検証子 (ETag・Last-Modified) で条件付きに取り、変わっていなければ書き直さない。
pub async fn download_image(
    client: &reqwest::Client,
    images: &ImageCache,
    url: &str,
    key: &str,
) -> Result<Refreshed, ImageFetchError> {
    // 本文の画像は第三者の HTML から来るので、手元のネットワークへは取りに行かない。
    // 名前のホストは名前解決のときに確かめ、IP アドレスで書かれたホストはここで確かめる。
    let parsed = url::Url::parse(url)
        .map_err(|_| ImageFetchError::Refused(format!("URL `{url}` を解釈できません")))?;
    gnn_core::net::check_public_url(&parsed).map_err(ImageFetchError::Refused)?;
    gnn_fetch::image_cache::fetch_image(client, images, url, key, MAX_IMAGE_BYTES).await
}

pub struct NextFetch {
    pub at: DateTime<Utc>,
    pub interval: Duration,
}

/// 次の定期取得の時刻と間隔。失敗のたびに間隔を倍にし、最大 8 倍まで延ばす。
/// まだ取得していないときは待たずに取得する (`None`)。
pub fn next_fetch(interval_minutes: u32, state: Option<&SourceState>) -> Option<NextFetch> {
    let state = state?;
    let last = state.last_attempt_at?;
    let interval =
        Duration::minutes(interval_minutes.into()) * (1i32 << state.consecutive_failures.min(3));
    Some(NextFetch {
        at: last
            .checked_add_signed(interval)
            .unwrap_or(DateTime::<Utc>::MAX_UTC),
        interval,
    })
}

/// 状態ごとの最終取得日時などを表示用にまとめる。
pub fn describe_last_attempt(at: Option<DateTime<Utc>>) -> String {
    match at {
        Some(at) => crate::format::relative_time(at, Utc::now()),
        None => "未取得".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_fetch_backs_off_until_success() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(next_fetch(60, None).is_none());

        let mut at = DateTime::UNIX_EPOCH + Duration::hours(9);
        for (status, hours) in [
            (RunStatus::Ok, 1),
            (RunStatus::Failed, 2),
            (RunStatus::Failed, 4),
            (RunStatus::Failed, 8),
            (RunStatus::Failed, 8),
            (RunStatus::Ok, 1),
        ] {
            store
                .record_run(&FetchRun {
                    source_id: "game".into(),
                    started_at: at,
                    finished_at: at,
                    status,
                    listed: 0,
                    added: 0,
                    updated: 0,
                    message: None,
                })
                .unwrap();
            let states = store.source_states().unwrap();
            let next = next_fetch(60, states.get("game")).unwrap();
            assert_eq!(next.interval, Duration::hours(hours));
            assert_eq!(next.at, at + Duration::hours(hours));
            // 10 時に初めて失敗した場合、11 時 15 分に「まもなく」とは表示しない。
            if hours == 2 {
                let now = at + Duration::minutes(75);
                assert_eq!(crate::format::until(next.at, now), "45 分後");
            }
            at = next.at;
        }
    }

    #[test]
    fn localizes_legacy_images_into_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("a b.png");
        std::fs::write(&image, b"png-bytes").unwrap();
        let cache = ImageCache::new(dir.path().join("cache"));
        let asset = format!(
            "http://asset.localhost/{}",
            image
                .display()
                .to_string()
                .replace('\\', "/")
                .replace(' ', "%20")
        );
        let body = format!(
            r#"<p><img src="{asset}"><img src="https://example.com/x.png"><img src="file:///Z:/missing.png"></p>"#
        );
        let (localized, count) = localize_legacy_images(&body, &cache, dir.path());
        assert_eq!(count, 1);
        assert!(!localized.contains("asset.localhost"), "{localized}");
        assert!(localized.contains("https://example.com/x.png"));
        assert!(localized.contains("file:///Z:/missing.png"));
        let url = image_sources(&localized).into_iter().next().unwrap();
        assert!(url.starts_with("https://legacy-image.invalid/"));
        assert_eq!(cache.read(&url).as_deref(), Some(&b"png-bytes"[..]));
    }

    #[test]
    fn legacy_export_does_not_block_the_store_and_shutdown_waits_for_it() {
        let (dir, services, _events) = offline_services();
        let out = dir.path().join("export");
        let (paused, resume) = pause_once(&services, Pause::LegacyExport);
        let worker = services.clone();
        let dest = out.clone();
        let export = services
            .spawn(async move { worker.export_legacy(dest).await })
            .unwrap();
        paused.recv_timeout(WATCHDOG).unwrap();

        // 別の巡回の書き出しは同時に進まず、終了の合図が来たら古い内容を上書きしない。
        assert!(services.0.legacy_export.try_lock().is_none());
        let worker = services.clone();
        let dest = out.clone();
        let queued = services
            .spawn(async move { worker.export_legacy(dest).await })
            .unwrap();

        // 書き出しを止めたまま一覧を開ける。待つ側を取り消しても、処理が済むまで終了しない。
        assert!(services.0.store.try_lock().is_some());
        services
            .with_store(|store| store.query(&gnn_core::EntryQuery::channel(Channel::News)))
            .unwrap();
        export.abort();
        assert!(
            services
                .runtime()
                .block_on(export)
                .unwrap_err()
                .is_cancelled()
        );
        let shutdown = spawn_shutdown(&services, LONG);
        wait_until(|| services.stopping());
        assert!(shutdown.recv_timeout(STILL_WAITING).is_err());
        resume.send(()).unwrap();
        assert!(shutdown.recv_timeout(WATCHDOG).unwrap());
        assert_eq!(std::fs::read(out.join("game_info.jsonl")).unwrap(), b"");
        let result = services.runtime().block_on(queued).unwrap();
        assert!(is_stopped(&result.unwrap_err()));
    }

    #[test]
    fn legacy_image_round_trip_between_independent_caches() {
        let (dir, first, _events) = offline_services();
        let png = include_bytes!("../assets/icons/tray.png");
        let original = dir.path().join("private image.png");
        std::fs::write(&original, png).unwrap();
        let url = url::Url::from_file_path(&original).unwrap();
        let input = dir.path().join("old.jsonl");
        let row = serde_json::json!({
            "game": "game", "time": 1770908400, "title": "告知",
            "body": format!(r#"<img alt="告知" src="{url}"><img src="https://example.org/next.png">"#),
        });
        std::fs::write(&input, row.to_string()).unwrap();
        assert_eq!(first.import_legacy(&input).unwrap().images, 1);
        std::fs::remove_file(&original).unwrap();

        let out = dir.path().join("export");
        let export = |hidden| {
            let reader = Store::open_legacy_reader(&first.paths().database_file())?;
            write_legacy(&reader, &out, &hidden, first.images())
        };
        let jsonl = out.join("game_info.jsonl");
        export(BTreeSet::from(["game".to_string()])).unwrap();
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
        assert_eq!(std::fs::read(&jsonl).unwrap().len(), 0);

        export(BTreeSet::new()).unwrap();
        let rows = gnn_core::legacy::read_jsonl(&jsonl).unwrap().rows;
        let body = rows[0].1.body_html.as_deref().unwrap();
        assert!(!body.contains(LEGACY_IMAGE_HOST) && !body.contains("private"));
        assert!(body.contains(r#"alt="告知""#));
        let sources = image_sources(body);
        assert_eq!(sources[1], "https://example.org/next.png");
        let image = out.join(&sources[0]);
        assert_eq!(std::fs::read(&image).unwrap(), png.as_slice());

        let (other, second, _events) = offline_services();
        let copy = other.path().join("game_info.jsonl");
        std::fs::copy(&jsonl, &copy).unwrap();
        std::fs::copy(&image, other.path().join(&sources[0])).unwrap();
        assert_eq!(second.import_legacy(&copy).unwrap().images, 1);
        let rows = second
            .with_store(|store| store.query(&gnn_core::EntryQuery::channel(Channel::News)))
            .unwrap();
        let article = second
            .with_store(|store| store.entry(rows[0].id))
            .unwrap()
            .unwrap();
        let url = &image_sources(&article.body_html)[0];
        assert!(url.starts_with("https://legacy-image.invalid/"));
        assert_eq!(second.images().read(url).as_deref(), Some(png.as_slice()));
        second.shutdown(SHUTDOWN_TIMEOUT);

        // 画像を書けないときは、前の JSONL と同名のファイルを両方残す。
        std::fs::write(&image, b"other").unwrap();
        std::fs::write(&jsonl, b"previous").unwrap();
        assert!(export(BTreeSet::new()).is_err());
        assert_eq!(std::fs::read(&image).unwrap(), b"other");
        assert_eq!(std::fs::read(&jsonl).unwrap(), b"previous");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 2);
        first.shutdown(SHUTDOWN_TIMEOUT);
    }

    #[test]
    fn legacy_export_does_not_resolve_missing_images_or_fetched_cache_urls() {
        let dir = tempfile::tempdir().unwrap();
        let images = ImageCache::new(dir.path().join("cache"));
        let url = format!("https://{LEGACY_IMAGE_HOST}/{}", "0".repeat(32));
        images
            .write(&url, include_bytes!("../assets/icons/tray.png"))
            .unwrap();
        let mut store = Store::open_in_memory().unwrap();
        // 旧形式の入力に書かれた内部 URL も、この環境で取り込んだ画像の鍵とみなさない。
        let html = format!(r#"<img src="{url}">"#);
        let (localized, count) = localize_legacy_images(&html, &images, dir.path());
        assert_eq!(count, 0);
        assert_eq!(localized, MISSING_LEGACY_IMAGE);

        let fetched = draft("legacy:fake", "取得", &html);
        store
            .apply_fetch(
                "game",
                Channel::News,
                &ImageIdentity::default(),
                &[fetched],
                None,
                Utc::now(),
            )
            .unwrap();
        let missing = format!("https://{LEGACY_IMAGE_HOST}/{}", "1".repeat(32));
        let old = draft(
            "legacy:old",
            "旧形式",
            &format!(r#"<img src="{missing}"><img src="file:///Z:/private.png">"#),
        );
        store
            .import_legacy(&[("game".into(), old)], Utc::now())
            .unwrap();
        let out = dir.path().join("export");
        write_legacy(&store, &out, &BTreeSet::new(), &images).unwrap();
        let json = std::fs::read_to_string(out.join("game_info.jsonl")).unwrap();
        assert_eq!(std::fs::read_dir(out).unwrap().count(), 1);
        assert_eq!(json.matches("画像を復元できません").count(), 3);
        assert!(!json.contains(LEGACY_IMAGE_HOST) && !json.contains("private"));
    }

    #[test]
    fn collects_image_sources() {
        let html = r#"<p><img src="https://a/x.png?a=1&amp;b=2" alt="x"></p><img alt="y" src="https://a/y.png">"#;
        assert_eq!(
            image_sources(html),
            vec!["https://a/x.png?a=1&b=2", "https://a/y.png"]
        );
    }

    /// `https://cdn.example.com/secure/` の画像の署名 (`s`) と期限 (`t`) を見ない決まり。
    fn signed_images() -> ImageIdentity {
        ImageIdentity::new(
            "gc",
            &gnn_core::source::UrlIdentity {
                images: vec![gnn_core::source::UrlIdentityRule {
                    origin: "https://cdn.example.com".into(),
                    path_prefix: Some("/secure/".into()),
                    ignore_query: vec!["s".into(), "t".into()],
                }],
            },
        )
    }

    #[test]
    fn prefetches_signed_images_under_their_references() {
        let identity = signed_images();
        let banner = "https://cdn.example.com/secure/banner.png?s=A&t=1";
        let mut first = draft(
            "1",
            "告知",
            &format!(
                r#"<p><img src="{}"></p><p><img src="https://other.example.com/x.png?v=2"><img src="https://legacy-image.invalid/0123456789abcdef"></p>"#,
                gnn_core::text::escape_html(banner)
            ),
        );
        first.image_url = Some(banner.into());
        // 詳細を取り直さなかった記事は、保存済みの参照を持つ (ここでは取れない)。
        let mut skipped = draft("2", "告知 2", "");
        skipped.body_html = None;
        skipped.image_url = identity.reference("https://cdn.example.com/secure/b.png?s=B&t=1");
        let mut second = draft("3", "告知 3", "");
        second.body_html = None;
        second.image_url = Some("https://cdn.example.com/secure/banner.png?s=C&t=2".into());

        // 同じ画像 (同じ参照) は 1 度だけ、配信元の URL (署名付き) で取りに行く。宣言の外の画像は
        // URL そのものが鍵。
        assert_eq!(
            prefetch_targets(&identity, &[first, skipped, second]),
            vec![
                (identity.reference(banner).unwrap(), banner.to_string()),
                (
                    "https://other.example.com/x.png?v=2".to_string(),
                    "https://other.example.com/x.png?v=2".to_string()
                ),
            ]
        );
    }

    #[test]
    fn prefetch_keeps_first_url_and_order_across_articles() {
        let identity = signed_images();
        let mut inputs = Vec::new();
        let mut expected = Vec::new();
        for i in (0..128).rev() {
            let url = format!("https://cdn.example.com/secure/{i}.png?s=first");
            let mut article = draft(
                &i.to_string(),
                "告知",
                &format!(r#"<img src="https://cdn.example.com/secure/{i}.png?s=second">"#),
            );
            article.image_url = Some(url.clone());
            expected.push((identity.reference(&url).unwrap(), url));
            inputs.push(article);
        }
        // 既出の画像が後の記事に別の署名で現れても、最初に見た順と取得先を保つ。
        inputs.push(draft(
            "again",
            "追記",
            r#"<img src="https://cdn.example.com/secure/127.png?s=third">"#,
        ));
        assert_eq!(prefetch_targets(&identity, &inputs), expected);
    }

    #[test]
    #[ignore = "画像の先読み候補を集める時間を比較する"]
    fn benchmark_prefetch_targets() {
        let identity = ImageIdentity::default();
        for count in [10, 1_000, 4_000] {
            for distinct in [count, count / 10] {
                let html: String = (0..count)
                    .map(|i| {
                        format!(
                            r#"<img src="https://example.com/image/{:05}.jpg">"#,
                            i % distinct
                        )
                    })
                    .collect();
                let inputs = [draft("1", "告知", &html)];
                // 変更前はすべての既出キーを順に調べていた。入力は本文画像のみ。
                let linear = || {
                    let mut targets = Vec::new();
                    for url in image_sources(&html) {
                        if !url.starts_with("http") || ImageCache::is_internal(&url) {
                            continue;
                        }
                        let key = identity.identify(&url).into_owned();
                        if !targets.iter().any(|(known, _)| *known == key) {
                            targets.push((key, url));
                        }
                    }
                    targets
                };
                let indexed = || prefetch_targets(&identity, &inputs);
                assert_eq!(linear(), indexed());
                let median = |run: &dyn Fn() -> Vec<(String, String)>| {
                    let mut times = [StdDuration::ZERO; 7];
                    for elapsed in &mut times {
                        let start = Instant::now();
                        let targets = run();
                        *elapsed = start.elapsed();
                        assert_eq!(targets.len(), distinct);
                    }
                    times.sort_unstable();
                    times[3]
                };
                eprintln!(
                    "{count} 枚、{distinct} 種類　線形探索 {:?}、ハッシュ表 {:?}",
                    median(&linear),
                    median(&indexed)
                );
            }
        }
    }

    #[test]
    fn checks_icons_once_per_local_day_even_without_new_articles() {
        let (_dir, services, _events) = offline_services();
        let url = "https://example.com/icon.png?v=1";
        let target = (url.to_owned(), url.to_owned());
        // 起動前や手動の再取得で確認済みなら、その日の自動取得では取り直さない。
        services.images().write(url, b"old").unwrap();
        let checked = services.images().checked_at(url).unwrap();
        let today = DateTime::<Local>::from(checked).date_naive();
        let tomorrow = today.succ_opt().unwrap();
        let mut plan = PrefetchPlan::default();
        services.plan_icon(&mut plan, url, today);
        assert_eq!(plan, PrefetchPlan::default());

        // 日付が変われば、本文の先読みが空でも確認する。
        services.plan_icon(&mut plan, &format!(" {url}#large "), tomorrow);
        assert_eq!(plan.stale, std::slice::from_ref(&target));
        // ほかのソースが同じ画像を使っていても、通信中や失敗後に重ねて取りに行かない。
        let mut second = PrefetchPlan::default();
        services.plan_icon(&mut second, url, tomorrow);
        assert_eq!(second, PrefetchPlan::default());
        services.plan_icon(&mut second, url, tomorrow.succ_opt().unwrap());
        assert_eq!(second.stale, [target]);
    }

    #[test]
    fn prefetches_only_remote_icons_and_deduplicates_article_images() {
        let (_dir, services, _events) = offline_services();
        let today = Local::now().date_naive();
        let mut plan = PrefetchPlan::default();
        for icon in [
            r"C:\icons\game.png",
            "file:///icons/game.png",
            "https://legacy-image.invalid/game.png",
            "https://source-image.invalid/game/123",
        ] {
            services.plan_icon(&mut plan, icon, today);
        }
        assert_eq!(plan, PrefetchPlan::default());

        let url = "https://example.com/icon.png";
        let target = (url.to_owned(), url.to_owned());
        plan.missing.push(target.clone());
        services.plan_icon(&mut plan, url, today);
        assert_eq!(plan.missing, [target]);
        // URL の版が変われば、同じ日に新しい画像を取る。
        let next = format!("{url}?v=2");
        let mut plan = PrefetchPlan::default();
        services.plan_icon(&mut plan, &next, today);
        assert_eq!(plan.missing, [(next.clone(), next)]);
    }

    /// 通信の枠を取ったところで、テストからの合図まで応答を保留する。
    fn hold_prefetch(services: &Services) -> (flume::Receiver<String>, flume::Sender<()>) {
        let (sent, started) = flume::unbounded();
        let (release, wait) = flume::unbounded();
        *services.0.prefetch_probe.write() = Some((sent, wait));
        (started, release)
    }

    fn two_feeds(services: &Services) -> flume::Receiver<Instant> {
        use std::io::{Read as _, Write as _};

        services.0.shared.write().settings.concurrency = 1;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        add_local_feed(services, "first", port);
        let mut source = news_source(services).config;
        source.icon = Some("http://127.0.0.1/icon.png".into());
        services
            .save_local_source("first", &source.to_yaml().unwrap(), true)
            .unwrap();
        add_local_feed(services, "second", port);
        let (requested, requests) = flume::unbounded();
        std::thread::spawn(move || {
            for index in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0; 4096]).unwrap();
                let _ = requested.send(Instant::now());
                let body = if index == 0 {
                    (0..6)
                        .map(|i| format!(r#"<img src="http://127.0.0.1/{i}.png">"#))
                        .collect::<String>()
                } else {
                    String::new()
                };
                let feed = format!(
                    r#"<rss version="2.0"><channel><title>Game</title>
                    <item><title>News</title><guid>1</guid>
                    <description><![CDATA[{body}]]></description></item></channel></rss>"#
                );
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{feed}", feed.len()).unwrap();
            }
        });
        requests
    }

    fn wait_for_fetch(events: &flume::Receiver<ServiceEvent>, id: &str, notify: bool) -> Instant {
        let deadline = Instant::now() + WATCHDOG;
        let mut saved = None;
        loop {
            match events.recv_deadline(deadline).unwrap() {
                ServiceEvent::FetchFinished(summary) => {
                    assert_eq!(summary.source_id, id);
                    assert_eq!(summary.status, RunStatus::Ok);
                    assert_eq!(summary.added, 1);
                    saved = Some(Instant::now());
                }
                ServiceEvent::CycleFinished { added, .. } => {
                    if notify {
                        assert_eq!(added.len(), 1);
                        assert_eq!(added[0].source_id, id);
                        assert_eq!(added[0].title, "News");
                    } else {
                        assert!(added.is_empty(), "初回は通知しない");
                    }
                    return saved.expect("巡回完了の前に一覧を更新する");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn prefetch_does_not_hold_articles_or_delay_the_next_fetch() {
        let (_dir, services, events) = offline_services();
        let requests = two_feeds(&services);
        let (started, _release) = hold_prefetch(&services);
        // 先に記事のあるソースだけ、画像の完了前にも新着を知らせる。
        services
            .with_store(|store| {
                store.import_legacy(
                    &[("first".into(), draft("old", "以前", "本文"))],
                    Utc::now(),
                )
            })
            .unwrap();
        services.fetch_now(Some(vec!["first".into()]));
        requests.recv_timeout(WATCHDOG).unwrap();
        let keys: HashSet<_> = (0..IMAGE_PREFETCH_CONCURRENCY)
            .map(|_| started.recv_timeout(WATCHDOG).unwrap())
            .collect();
        assert!(keys.contains("http://127.0.0.1/icon.png"));
        assert_eq!(keys.len(), IMAGE_PREFETCH_CONCURRENCY);
        wait_for_fetch(&events, "first", true);
        assert_eq!(
            services
                .with_store(|store| store.entry_counts(Channel::News))
                .unwrap()["first"],
            2
        );
        // 先読みがまだ応答していないまま、唯一の取得枠で次のソースに要求する。
        services.fetch_now(Some(vec!["second".into()]));
        requests.recv_timeout(WATCHDOG).unwrap();
        wait_for_fetch(&events, "second", false);
        assert!(services.shutdown(LONG));
        assert!(services.0.tasks.is_empty());
        assert_eq!(
            services.0.image_permits.available_permits(),
            IMAGE_PREFETCH_CONCURRENCY
        );
    }

    /// 同じ 2 ソースと 200 ms の画像待ちを使い、旧処理の待ち合わせを模した場合とも比較する。
    /// 旧処理のバイナリを動かすものではない。開始・終了の順序は別のテストで合図を使って確かめる。
    #[test]
    #[ignore = "画像待ちによる一覧反映と次の要求の遅れを測る"]
    fn measure_prefetch_latency() {
        for wait in [true, false] {
            let (_dir, services, events) = offline_services();
            let requests = two_feeds(&services);
            let (started, release) = hold_prefetch(&services);
            services.fetch_now(Some(vec!["first".into()]));
            let first = requests.recv_timeout(WATCHDOG).unwrap();
            for _ in 0..IMAGE_PREFETCH_CONCURRENCY {
                started.recv_timeout(WATCHDOG).unwrap();
            }
            let active = IMAGE_PREFETCH_CONCURRENCY - services.0.image_permits.available_permits();
            let pending = services.0.prefetch_keys.lock().len() - active;
            let answer = std::thread::spawn(move || {
                std::thread::sleep(StdDuration::from_millis(200));
                drop(release);
            });
            if wait {
                wait_until(|| services.0.prefetch_keys.lock().is_empty());
            }
            let visible = wait_for_fetch(&events, "first", false) - first;
            let cycle = first.elapsed();
            services.fetch_now(Some(vec!["second".into()]));
            let next = requests.recv_timeout(WATCHDOG).unwrap() - first;
            wait_for_fetch(&events, "second", false);
            answer.join().unwrap();
            eprintln!(
                "画像完了まで保留={wait} 一覧反映={visible:?} 巡回完了={cycle:?} 次の要求={next:?} 同時通信={active} 待機={pending}"
            );
            assert!(services.shutdown(LONG));
        }
    }

    #[test]
    fn fetch_once_waits_for_prefetch_after_both_articles_are_saved() {
        let (_dir, services, events) = offline_services();
        let requests = two_feeds(&services);
        let (started, release) = hold_prefetch(&services);
        let (finished, done) = flume::bounded(1);
        let worker = services.clone();
        let handle = std::thread::spawn(move || {
            finished.send(worker.fetch_once_blocking()).unwrap();
        });
        for _ in 0..2 {
            requests.recv_timeout(WATCHDOG).unwrap();
        }
        started.recv_timeout(WATCHDOG).unwrap();
        let deadline = Instant::now() + WATCHDOG;
        let mut saved = HashSet::new();
        while saved.len() < 2 {
            if let ServiceEvent::FetchFinished(summary) = events.recv_deadline(deadline).unwrap() {
                assert_eq!(summary.status, RunStatus::Ok);
                saved.insert(summary.source_id);
            }
        }
        assert!(matches!(done.try_recv(), Err(flume::TryRecvError::Empty)));
        drop(release);
        assert_eq!(done.recv_timeout(WATCHDOG).unwrap().len(), 2);
        handle.join().unwrap();
        assert!(services.0.prefetch_keys.lock().is_empty());
        assert_eq!(
            services.0.image_permits.available_permits(),
            IMAGE_PREFETCH_CONCURRENCY
        );
        assert!(services.shutdown(LONG));
    }

    fn test_images(start: usize, count: usize) -> Vec<(String, String)> {
        (start..start + count)
            .map(|i| {
                let url = format!("http://127.0.0.1/{i}.png");
                (url.clone(), url)
            })
            .collect()
    }

    #[test]
    fn prefetch_waits_for_existing_request_and_skips_images_cached_while_queued() {
        let (_dir, services, _events) = offline_services();
        let (started, _release) = hold_prefetch(&services);
        let key = "http://127.0.0.1/0.png";
        services.runtime().block_on(async {
            let mut held = PrefetchReservation::new(&services);
            assert!(held.reserve(&format!("{key}#article")));
            let mut recovery = std::pin::pin!(services.download_images(
                test_images(0, 1),
                true,
                PrefetchMode::Wait,
            ));
            assert!(futures::poll!(recovery.as_mut()).is_pending());
            assert_eq!(
                services.0.image_permits.available_permits(),
                IMAGE_PREFETCH_CONCURRENCY
            );
            services.images().write(key, b"cached").unwrap();
            drop(held);
            let results = tokio::time::timeout(WATCHDOG, recovery).await.unwrap();
            assert!(matches!(results[0].2, Ok(Refreshed::Unchanged)));
        });
        assert!(started.try_recv().is_err());
        assert!(services.0.prefetch_keys.lock().is_empty());
        assert!(services.shutdown(LONG));
    }

    #[test]
    fn prefetch_is_bounded_across_sources_and_cancelled_when_removed() {
        let (_dir, services, _events) = offline_services();
        add_local_feed(&services, "first", 1);
        add_local_feed(&services, "second", 1);
        let (started, _release) = hold_prefetch(&services);
        let first = news_source(&services);
        let second = services
            .sources()
            .into_iter()
            .find(|source| source.id() == "second")
            .unwrap();
        services.runtime().block_on(async {
            services
                .schedule_prefetch(&first.config, test_images(0, 2), PrefetchMode::Background)
                .await;
            services
                .schedule_prefetch(
                    &second.config,
                    test_images(0, IMAGE_PREFETCH_LIMIT + 1),
                    PrefetchMode::Background,
                )
                .await;
        });
        let mut keys = HashSet::new();
        for _ in 0..IMAGE_PREFETCH_CONCURRENCY {
            assert!(keys.insert(started.recv_timeout(WATCHDOG).unwrap()));
        }
        assert_eq!(services.0.prefetch_keys.lock().len(), IMAGE_PREFETCH_LIMIT);
        assert_eq!(services.0.image_permits.available_permits(), 0);
        assert!(started.try_recv().is_err());
        services.0.shared.write().resolved.clear();
        services
            .0
            .sources_version
            .send_modify(|version| *version += 1);
        wait_until(|| services.0.prefetch_keys.lock().is_empty());
        assert_eq!(
            services.0.image_permits.available_permits(),
            IMAGE_PREFETCH_CONCURRENCY
        );
        assert!(services.shutdown(LONG));
    }

    #[test]
    fn failed_icon_refresh_keeps_cached_icon_and_successful_fetch() {
        use std::io::{Read as _, Write as _};

        let (_dir, services, events) = offline_services();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        add_local_feed(&services, "game", port);
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            let feed = r#"<rss version="2.0"><channel><title>Game</title>
                <item><title>News</title><guid>1</guid></item></channel></rss>"#;
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{feed}", feed.len()).unwrap();
        });

        // 手元のネットワークを許可したソースでも、アイコンは公開 URL に限るので失敗する。
        let icon = "http://127.0.0.1/icon.png";
        let mut source = news_source(&services).config;
        source.icon = Some(icon.into());
        services
            .save_local_source("game", &source.to_yaml().unwrap(), true)
            .unwrap();
        services.images().write(icon, b"old").unwrap();
        std::fs::File::options()
            .write(true)
            .open(services.images().path_for(icon))
            .unwrap()
            .set_modified(SystemTime::now() - StdDuration::from_secs(2 * 86400))
            .unwrap();
        let checked = services.images().checked_at(icon);

        let summaries = services.fetch_once_blocking();
        assert_eq!(summaries[0].status, RunStatus::Ok);
        assert_eq!(summaries[0].added, 1);
        assert_eq!(services.0.image_failures.lock()[icon].count, 1);
        assert_eq!(services.images().read(icon).unwrap(), b"old");
        assert_eq!(services.images().checked_at(icon), checked);
        assert!(
            !events
                .try_iter()
                .any(|event| matches!(event, ServiceEvent::ImagesCached { .. }))
        );
    }

    #[test]
    fn failed_save_still_prefetches_the_signed_image_from_the_drafts() {
        use std::io::{Read as _, Write as _};

        let (_dir, services, _events) = offline_services();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        add_local_feed(&services, "game", listener.local_addr().unwrap().port());
        let image = "http://127.0.0.1/banner.png?s=A";
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            let feed = format!(
                r#"<rss version="2.0"><channel><title>Game</title>
                <item><title>News</title><guid>1</guid><description><![CDATA[<img src="{image}">]]></description></item></channel></rss>"#
            );
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{feed}", feed.len()).unwrap();
        });
        let mut source = news_source(&services).config;
        source
            .url_identity
            .images
            .push(gnn_core::source::UrlIdentityRule {
                origin: "http://127.0.0.1".into(),
                path_prefix: None,
                ignore_query: vec!["s".into()],
            });
        let key = ImageIdentity::of(&source).reference(image).unwrap();
        services
            .save_local_source("game", &source.to_yaml().unwrap(), true)
            .unwrap();
        let db = rusqlite::Connection::open(services.paths().database_file()).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject_article BEFORE INSERT ON entries
            BEGIN SELECT RAISE(ABORT, 'reject article'); END;",
        )
        .unwrap();

        let summaries = services.fetch_once_blocking();
        assert_eq!(summaries[0].status, RunStatus::Failed);
        assert!(
            summaries[0]
                .message
                .as_deref()
                .unwrap()
                .contains("reject article")
        );
        // 画像は公開 URL に限るため、保存が失敗しても先読みを試せば参照の鍵に失敗が記録される。
        assert_eq!(services.0.image_failures.lock()[&key].count, 1);
    }

    #[test]
    fn selects_missing_images_first_and_stale_ones_within_limits() {
        let dir = tempfile::tempdir().unwrap();
        let images = ImageCache::new(dir.path().join("images"));
        let now = SystemTime::now();
        let at = Instant::now();
        let hours = |hours: u64| StdDuration::from_secs(hours * 3600);
        let put = |url: &str, size: usize, checked_at: SystemTime| {
            images.write(url, &vec![0u8; size]).unwrap();
            std::fs::File::options()
                .write(true)
                .open(images.path_for(url))
                .unwrap()
                .set_modified(checked_at)
                .unwrap();
        };
        let reference = |name: &str| image_ref::reference_url("gc", &format!("{name:0>32}"));
        put(&reference("1"), 10, now - hours(1));
        put(&reference("2"), 10, now - hours(30));
        put(&reference("3"), 10, now - hours(50));
        put("https://cdn.example.com/plain.png", 10, now - hours(40));
        put(&reference("4"), 10, now - hours(60));
        put(&reference("7"), 10, now - hours(70));
        // 時計を戻して、確かめた時刻が今より先になった画像。
        put(&reference("5"), 10, now + hours(5));
        put(&reference("6"), 10, now + StdDuration::from_secs(60));
        let target = |key: String| (key.clone(), format!("https://cdn.example.com/{key}"));
        let targets: Vec<(String, String)> = [
            reference("1"),
            reference("2"),
            reference("3"),
            "https://cdn.example.com/plain.png".to_string(),
            reference("4"),
            reference("7"),
            reference("5"),
            reference("6"),
            reference("missing"),
            reference("busy"),
            reference("failed"),
        ]
        .into_iter()
        .map(target)
        .collect();
        let failure = |retry_at: Instant, not_before: Option<Instant>| ImageFailure {
            transient: true,
            count: 1,
            retry_at,
            not_before,
        };
        let failures = HashMap::from([
            // 確かめ直しに失敗して、次に試す時刻を待っている。
            (reference("4"), failure(at + hours(1), None)),
            // 待つ時刻を過ぎた。
            (reference("7"), failure(at - hours(1), None)),
            // キャッシュにない画像でも、配信元が指定した待ち時間 (Retry-After) が明けるまでは取りに行かない。
            (
                reference("busy"),
                failure(at + hours(1), Some(at + hours(1))),
            ),
            // キャッシュにない画像は、失敗していても取得のたびに取りに行く (署名付きの URL は新しくなる)。
            (reference("failed"), failure(at + hours(1), None)),
        ]);
        let plan = select_prefetch(&images, targets.clone(), now, &failures, at);
        assert_eq!(
            plan.missing,
            vec![target(reference("missing")), target(reference("failed"))]
        );
        // 確かめた時刻の古いものから (普通の URL も確かめ直す)。少し先の時刻は時計のずれとして待つ。
        assert_eq!(
            plan.stale,
            vec![
                target(reference("7")),
                target(reference("3")),
                target("https://cdn.example.com/plain.png".to_string()),
                target(reference("2")),
                target(reference("5")),
            ]
        );
    }

    #[test]
    fn revalidations_stop_at_the_count_and_size_limits() {
        let dir = tempfile::tempdir().unwrap();
        let images = ImageCache::new(dir.path().join("images"));
        let now = SystemTime::now();
        let old = now - IMAGE_REVALIDATE_AFTER * 2;
        let mut targets = Vec::new();
        for index in 0..IMAGE_REVALIDATE_LIMIT + 5 {
            let url = format!("https://cdn.example.com/{index}.png");
            images.write(&url, b"x").unwrap();
            std::fs::File::options()
                .write(true)
                .open(images.path_for(&url))
                .unwrap()
                .set_modified(old)
                .unwrap();
            targets.push((url.clone(), url));
        }
        let plan = select_prefetch(&images, targets, now, &HashMap::new(), Instant::now());
        assert_eq!(plan.stale.len(), IMAGE_REVALIDATE_LIMIT);

        // 大きさの上限を超える分は次の取得に回す (1 枚目は上限より大きくても確かめる)。
        let big = "https://cdn.example.com/big.png";
        let half = "https://cdn.example.com/half.png";
        let rest = "https://cdn.example.com/rest.png";
        for (url, size, age) in [
            (big, IMAGE_REVALIDATE_BYTES + 1, 3),
            (half, IMAGE_REVALIDATE_BYTES / 2, 2),
            (rest, IMAGE_REVALIDATE_BYTES / 2, 1),
        ] {
            images.write(url, &vec![0u8; size as usize]).unwrap();
            std::fs::File::options()
                .write(true)
                .open(images.path_for(url))
                .unwrap()
                .set_modified(old - StdDuration::from_secs(age))
                .unwrap();
        }
        let targets = [big, half, rest]
            .iter()
            .map(|url| (url.to_string(), url.to_string()))
            .collect();
        let plan = select_prefetch(&images, targets, now, &HashMap::new(), Instant::now());
        assert_eq!(plan.stale, vec![(big.to_string(), big.to_string())]);
    }

    #[test]
    fn failed_downloads_wait_longer_each_time() {
        let now = Instant::now();
        let status = |code: u16, retry_after: Option<u64>| ImageFetchError::Status {
            status: reqwest::StatusCode::from_u16(code).unwrap(),
            retry_after: retry_after.map(StdDuration::from_secs),
        };
        let first = ImageFailure::after(None, &status(403, None), now);
        assert!(!first.transient);
        assert_eq!(first.retry_at, now + IMAGE_RETRY_BASE);
        assert_eq!(first.not_before, None);
        let second = ImageFailure::after(Some(&first), &status(503, None), now);
        assert!(second.transient);
        assert_eq!(second.retry_at, now + IMAGE_RETRY_BASE * 2);
        // Retry-After が長ければそれまで待つ (キャッシュにない画像も)。続けて失敗しても 1 日まで。
        let third = ImageFailure::after(Some(&second), &status(429, Some(4 * 3600)), now);
        assert_eq!(third.retry_at, now + StdDuration::from_secs(4 * 3600));
        assert_eq!(
            third.not_before,
            Some(now + StdDuration::from_secs(4 * 3600))
        );
        let mut failure = third;
        for _ in 0..20 {
            failure = ImageFailure::after(Some(&failure), &status(503, None), now);
        }
        assert_eq!(failure.retry_at, now + IMAGE_RETRY_MAX);
        assert_eq!(failure.not_before, None);
    }

    #[test]
    fn plans_detail_rechecks_for_entries_holding_images() {
        let at = |minutes: i64| Utc::now() - Duration::minutes(minutes);
        let holder = |id: &str, is_image_url: bool, minutes: i64| ImageHolder {
            external_id: id.into(),
            is_image_url,
            seen_at: at(minutes),
        };
        let holders = HashMap::from([
            // 多くの記事で使われる画像は、取得 URL を新しく記録した記事から 3 件まで。
            (
                "shared".to_string(),
                vec![
                    holder("1", false, 1),
                    holder("2", false, 2),
                    holder("3", false, 3),
                    holder("4", false, 4),
                ],
            ),
            // 記事の image_url の画像も、詳細から取ったものかもしれないので詳細を取り直す。
            (
                "banner".to_string(),
                vec![holder("1", true, 1), holder("9", true, 9)],
            ),
            ("gone".to_string(), Vec::new()),
        ]);
        let keys: Vec<String> = ["shared", "banner", "gone"].map(String::from).to_vec();
        let plan = recovery_plan(true, &keys, &holders);
        let mut recheck: Vec<&String> = plan.recheck.iter().collect();
        recheck.sort();
        assert_eq!(recheck, ["1", "2", "3", "9"]);
        assert_eq!(plan.rechecked["shared"], ["1", "2", "3"]);
        assert_eq!(plan.rechecked["banner"], ["1", "9"]);
        assert!(plan.rechecked["gone"].is_empty());
        assert!(plan.deferred.is_empty());
        // 詳細のないソースは、普通の取得で一覧から新しい取得 URL が記録される。
        assert_eq!(
            recovery_plan(false, &keys, &holders),
            RecoveryPlan::default()
        );

        // 1 回の取り直しで詳細を取り直す記事は 10 件まで。残りの画像は次の取り直しに回す。
        let many: HashMap<String, Vec<ImageHolder>> = (0..12)
            .map(|index| {
                (
                    format!("k{index:02}"),
                    vec![holder(&format!("e{index}"), false, 1)],
                )
            })
            .collect();
        let mut keys: Vec<String> = many.keys().cloned().collect();
        keys.sort();
        let plan = recovery_plan(true, &keys, &many);
        assert_eq!(plan.recheck.len(), RECOVERY_RECHECK_LIMIT);
        let mut deferred: Vec<&String> = plan.deferred.iter().collect();
        deferred.sort();
        assert_eq!(deferred, ["k10", "k11"]);
    }

    #[test]
    fn image_recovery_retries_when_the_list_needed_for_details_failed() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let (_dir, services, _events) = offline_services();
        let listener = services
            .runtime()
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = services.runtime().spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 4096];
                let size = stream.read(&mut buffer).await.unwrap();
                let (status, body) = if buffer[..size].starts_with(b"GET /offline ") {
                    ("503 Service Unavailable", "")
                } else {
                    ("200 OK", r#"{"items":[]}"#)
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nRetry-After: 0\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let retry = RecoveryOutcome::Transient { not_before: None };
        for (first, second, status, expected) in [
            ("ok", "offline", RunStatus::Partial, retry),
            ("offline", "offline", RunStatus::Failed, retry),
            ("ok", "ok", RunStatus::Ok, RecoveryOutcome::NotFound),
        ] {
            let yaml = r#"
schema: 2
id: game
name: Test
lists:
  - kind: json
    request: { url: '{base}/{first}' }
    items: /items
    fields: { id: /id, title: /title }
  - kind: json
    request: { url: '{base}/{second}' }
    items: /items
    fields: { id: /id, title: /title }
detail:
  kind: json
  request: { url: '{base}/detail/{{/slug}}' }
  fields: { body: /body }
"#
            .replace("{base}", &base)
            .replace("{first}", first)
            .replace("{second}", second);
            services.save_local_source("game", &yaml, true).unwrap();
            services
                .update_subscriptions(|subscriptions| {
                    subscriptions.entry("game").allow_private_network = true;
                })
                .unwrap();
            let source = news_source(&services);
            let mut entry = draft("9", "お知らせ", "本文");
            entry.url = Some(format!("{base}/news/9"));
            services
                .with_store(|store| {
                    store.apply_fetch(
                        source.id(),
                        Channel::News,
                        &ImageIdentity::default(),
                        &[entry],
                        None,
                        Utc::now(),
                    )
                })
                .unwrap();
            let outcome = services
                .runtime()
                .block_on(services.fetch_source(
                    &source,
                    &services.settings(),
                    HashSet::from(["9".into()]),
                    PrefetchMode::Wait,
                ))
                .unwrap();
            assert_eq!(
                outcome.summary.status, status,
                "{:?}",
                outcome.summary.message
            );
            let misses = outcome.recheck_misses.get("9").copied();
            assert_eq!(
                recovery_outcome(&RecoveryFacts {
                    renewed: false,
                    failure: None,
                    status: outcome.summary.status,
                    has_detail: source.config.detail.is_some(),
                    misses: misses.as_slice(),
                }),
                expected,
                "{status:?}"
            );
        }
        server.abort();
    }

    #[test]
    fn decides_what_to_do_with_images_still_missing_after_a_recovery() {
        let failure = |transient, not_before| ImageFailure {
            transient,
            count: 1,
            retry_at: Instant::now(),
            not_before,
        };
        let facts = |renewed, failure, status, has_detail, misses: &'static [RecheckMiss]| {
            recovery_outcome(&RecoveryFacts {
                renewed,
                failure,
                status,
                has_detail,
                misses,
            })
        };
        let wait = Some(Instant::now() + StdDuration::from_secs(600));
        // 新しい取得 URL でも 403 など: 期限切れではないらしい。
        assert_eq!(
            facts(true, Some(failure(false, None)), RunStatus::Ok, true, &[]),
            RecoveryOutcome::Blocked
        );
        assert_eq!(
            facts(true, None, RunStatus::Ok, true, &[]),
            RecoveryOutcome::Blocked
        );
        // 新しい取得 URL で、通信の失敗・5xx・429: あとで試す (配信元が指定した待ち時間は守る)。
        assert_eq!(
            facts(true, Some(failure(true, wait)), RunStatus::Ok, true, &[]),
            RecoveryOutcome::Transient { not_before: wait }
        );
        // 新しい取得 URL が記録されなかった: 詳細が消えた・本文から画像が外れたなら諦める。
        assert_eq!(
            facts(false, None, RunStatus::Ok, true, &[RecheckMiss::Gone]),
            RecoveryOutcome::NotFound
        );
        assert_eq!(
            facts(false, None, RunStatus::Partial, true, &[RecheckMiss::Gone]),
            RecoveryOutcome::NotFound
        );
        assert_eq!(
            facts(false, None, RunStatus::Ok, true, &[]),
            RecoveryOutcome::NotFound
        );
        assert_eq!(
            facts(false, None, RunStatus::Partial, false, &[]),
            RecoveryOutcome::Transient { not_before: None }
        );
        // 詳細や一覧を取れなかっただけなら、あとで試す (一覧にある記事も一覧にない記事も)。
        assert_eq!(
            facts(
                false,
                None,
                RunStatus::Partial,
                true,
                &[RecheckMiss::Failed, RecheckMiss::Gone]
            ),
            RecoveryOutcome::Transient { not_before: None }
        );
        assert_eq!(
            facts(false, None, RunStatus::Ok, true, &[RecheckMiss::Failed]),
            RecoveryOutcome::Transient { not_before: None }
        );
        assert_eq!(
            facts(false, None, RunStatus::Failed, true, &[]),
            RecoveryOutcome::Transient { not_before: None }
        );
    }

    /// 作業用ディレクトリでサービスを立ち上げる (通信はしない)。
    fn start_services() -> (tempfile::TempDir, Services, flume::Receiver<ServiceEvent>) {
        let dir = tempfile::tempdir().unwrap();
        let (sender, receiver) = flume::unbounded();
        let (services, _) =
            Services::start(AppPaths::under(dir.path().to_path_buf()), sender).unwrap();
        services
            .apply_catalog(sample_download(), &Catalog::default(), Utc::now())
            .unwrap();
        (dir, services, receiver)
    }

    #[test]
    fn local_source_changes_are_atomic_when_subscriptions_are_locked() {
        let (_dir, services, events) = offline_services();
        let paths = services.paths().clone();
        let text = gnn_core::templates::blank(gnn_core::ListKind::Feed, "mine".into())
            .to_yaml()
            .unwrap();
        let yaml = paths.local_source_file("mine");
        let lock = std::fs::File::options()
            .read(true)
            .write(true)
            .open(paths.config_dir().join("subscriptions.lock"))
            .unwrap();
        for adding in [true, false] {
            let change = || {
                if adding {
                    services.save_local_source("mine", &text, true)
                } else {
                    services.delete_local_source("mine")
                }
            };
            let local = services.local_files();
            let subscriptions = services.subscriptions();
            let saved = std::fs::read(paths.subscriptions_file()).unwrap();
            let _ = events.try_iter().count();
            lock.try_lock().unwrap();
            assert!(change().is_err());
            lock.unlock().unwrap();
            assert_eq!(yaml.exists(), !adding);
            assert_eq!(std::fs::read(paths.subscriptions_file()).unwrap(), saved);
            assert_eq!(services.local_files(), local);
            assert_eq!(services.subscriptions(), subscriptions);
            assert_eq!(services.sources().len(), usize::from(!adding));
            assert!(
                !events
                    .try_iter()
                    .any(|e| matches!(e, ServiceEvent::SourcesChanged))
            );

            let restart = || {
                let (sender, _events) = flume::unbounded();
                let (other, _) = Services::start(paths.clone(), sender).unwrap();
                assert_eq!(other.local_files(), services.local_files());
                assert_eq!(other.subscriptions(), services.subscriptions());
                assert_eq!(other.sources().len(), services.sources().len());
                other.shutdown(SHUTDOWN_TIMEOUT);
            };
            restart();
            change().unwrap();
            assert_eq!(yaml.exists(), adding);
            assert_eq!(services.sources().len(), usize::from(adding));
            assert_eq!(
                services.subscriptions().get("mine").map(|s| s.enabled),
                adding.then_some(true)
            );
            assert!(
                events
                    .try_iter()
                    .any(|e| matches!(e, ServiceEvent::SourcesChanged))
            );
            restart();
        }
        services.shutdown(SHUTDOWN_TIMEOUT);
    }

    #[test]
    fn services_keep_subscription_changes_from_another_instance() {
        let (_dir, first, _events) = start_services();
        let paths = first.paths().clone();
        let (sender, _receiver) = flume::unbounded();
        let (second, _) = Services::start(paths.clone(), sender).unwrap();

        first
            .update_subscriptions(|subscriptions| {
                let item = subscriptions.entry("genshin_impact");
                item.enabled = false;
                item.interval_minutes = Some(37);
                item.icon = Some("custom.png".into());
            })
            .unwrap();
        second
            .update_subscriptions(|subscriptions| {
                subscriptions.set_enabled("honkai_star_rail", false);
            })
            .unwrap();
        let saved = ConfigStore::new(paths)
            .load_subscriptions()
            .unwrap()
            .unwrap();
        assert_eq!(saved, second.subscriptions());
        let item = saved.get("genshin_impact").unwrap();
        assert!(!item.enabled);
        assert_eq!(item.interval_minutes, Some(37));
        assert_eq!(item.icon.as_deref(), Some("custom.png"));
        assert!(!saved.get("honkai_star_rail").unwrap().enabled);
        first.shutdown(SHUTDOWN_TIMEOUT);
        second.shutdown(SHUTDOWN_TIMEOUT);
    }

    fn news_source(services: &Services) -> ResolvedSource {
        services
            .sources()
            .into_iter()
            .find(|source| source.enabled && source.config.channel == Channel::News)
            .expect("テスト用のお知らせのソース")
    }

    fn draft(id: &str, title: &str, body: &str) -> EntryDraft {
        EntryDraft {
            external_id: id.into(),
            title: title.into(),
            url: None,
            published: Some(gnn_core::Published::datetime(Utc::now())),
            body_html: Some(body.into()),
            image_url: None,
            note: None,
            list_signature: String::new(),
        }
    }

    /// 予定の読み直しを待っている記事。
    fn pending(services: &Services) -> Vec<AnalysisInput> {
        let contexts: Vec<(String, String)> = services
            .analysis_contexts()
            .into_iter()
            .map(|(id, context)| (id, context.fingerprint))
            .collect();
        services
            .with_store(|store| {
                store.pending_analyses(&gnn_schedule::extractor_id(), &contexts, 100)
            })
            .unwrap()
    }

    // ---- 終わるとき ----

    fn sample_download() -> CatalogFiles {
        CatalogFiles {
            files: [
                ("groups.yaml", "groups:\n  - id: games\n    name: Games\n    default: true\n"),
                (
                    "sources/games/sample_game.yaml",
                    "schema: 2\nmin_app_version: '26.11.6'\nid: sample_game\nname: Sample Game\nicon: 'https://example.com/icon.png'\nlists:\n  - kind: feed\n    request:\n      url: 'https://example.com/feed.xml'\n",
                ),
            ]
            .map(|(path, text)| (path.to_owned(), text.to_owned()))
            .to_vec(),
            etag: Some("cached-etag".into()),
            revision: Some("cached-revision".into()),
        }
    }

    #[test]
    fn startup_ignores_caches_from_other_catalogs() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home"));
        paths.ensure().unwrap();
        ConfigStore::new(paths.clone())
            .save_catalog_cache(&CatalogCache {
                location: "https://example.com/catalog.tar.gz".into(),
                etag: Some("foreign-etag".into()),
                revision: Some("foreign-revision".into()),
                app_version: Some(gnn_core::source::APP_VERSION.into()),
                reader_version: Some(CATALOG_READER_VERSION),
                forced_adult: Vec::new(),
                fetched_at: Utc::now(),
                files: sample_download()
                    .files
                    .into_iter()
                    .map(|(path, text)| CachedFile { path, text })
                    .collect(),
            })
            .unwrap();
        let (sender, _) = flume::unbounded();
        let (services, _) = Services::start(paths, sender).unwrap();
        assert!(services.catalog().is_empty());
        assert_eq!(services.catalog_status(), CatalogStatus::default());
        assert!(services.0.shared.read().catalog_etag.is_none());
    }

    #[test]
    fn startup_uses_only_caches_of_the_current_reader_and_keeps_forced_adult_sources() {
        let cache = |reader_version: Option<u32>, forced_adult: Vec<String>| CatalogCache {
            location: CATALOG_URL.into(),
            etag: Some("cached-etag".into()),
            revision: Some("cached-revision".into()),
            app_version: Some(gnn_core::source::APP_VERSION.into()),
            reader_version,
            forced_adult,
            fetched_at: Utc::now(),
            files: sample_download()
                .files
                .into_iter()
                .map(|(path, text)| CachedFile { path, text })
                .collect(),
        };
        let start = |cache: CatalogCache| {
            let dir = tempfile::tempdir().unwrap();
            let paths = AppPaths::under(dir.path().join("home"));
            paths.ensure().unwrap();
            ConfigStore::new(paths.clone())
                .save_catalog_cache(&cache)
                .unwrap();
            let (sender, _) = flume::unbounded();
            let (services, _) = Services::start(paths, sender).unwrap();
            (dir, services)
        };
        // 前の読み方で書いた控えは使わず、ETag なしで取り直す。
        let (_dir, services) = start(cache(None, Vec::new()));
        assert!(services.catalog().is_empty());
        assert!(services.0.shared.read().catalog_etag.is_none());
        // 今の読み方の控えは使い、成人向けとして扱う印も戻す (同意していないので使わない)。
        let (_dir, services) = start(cache(
            Some(CATALOG_READER_VERSION),
            vec!["sample_game".to_owned()],
        ));
        assert_eq!(services.catalog().entries().len(), 1);
        assert!(services.catalog().entries()[0].source.adult);
        assert!(services.sources().is_empty());
        assert_eq!(
            services.0.shared.read().catalog_etag.as_deref(),
            Some("cached-etag")
        );
    }

    #[test]
    fn first_catalog_comes_from_download_and_preserves_existing_subscriptions() {
        let (_dir, services, _events) = offline_services();
        assert!(services.catalog().is_empty());
        assert!(services.sources().is_empty());

        let empty_download = CatalogFiles {
            files: Vec::new(),
            etag: None,
            revision: None,
        };
        assert!(
            services
                .apply_catalog(empty_download, &services.catalog(), Utc::now())
                .is_err()
        );
        assert!(services.0.config.load_catalog_cache().unwrap().is_none());

        services
            .update_subscriptions(|subscriptions| subscriptions.set_enabled("sample_game", false))
            .unwrap();
        let mut download = sample_download();
        let extra = download.files[1].1.replace("id: sample_game", "id: extra");
        download
            .files
            .push(("sources/games/extra.yaml".to_owned(), extra));
        services
            .apply_catalog(download, &services.catalog(), Utc::now())
            .unwrap();
        assert_eq!(services.catalog().entries().len(), 2);
        assert!(
            !services
                .sources()
                .iter()
                .find(|source| source.id() == "sample_game")
                .unwrap()
                .enabled
        );
        assert!(
            services
                .sources()
                .iter()
                .find(|source| source.id() == "extra")
                .unwrap()
                .enabled
        );
        assert_eq!(
            services
                .0
                .config
                .load_catalog_cache()
                .unwrap()
                .unwrap()
                .location,
            CATALOG_URL,
        );
    }

    #[test]
    fn games_added_to_the_catalog_later_stay_off_unless_auto_add_is_on() {
        let (_dir, services, _events) = start_services();
        let enabled = |id: &str| {
            services
                .sources()
                .iter()
                .find(|source| source.id() == id)
                .unwrap_or_else(|| panic!("{id} がソースにありません"))
                .enabled
        };
        // 既定のグループに `ids` のゲームが加わったカタログ。
        let catalog_with = |ids: &[&str]| {
            let mut download = sample_download();
            for id in ids {
                let text = download.files[1]
                    .1
                    .replace("id: sample_game", &format!("id: {id}"));
                download
                    .files
                    .push((format!("sources/games/{id}.yaml"), text));
            }
            download
        };
        // 初めての取り込みでは、既定のグループのゲームを on にする。
        assert!(enabled("sample_game"));
        assert!(!services.settings().auto_add_new_games);

        // あとから加わったゲームは、既定では off のまま足す (ソース画面には出る)。使っているゲームは変えない。
        services
            .apply_catalog(catalog_with(&["later"]), &services.catalog(), Utc::now())
            .unwrap();
        assert!(!enabled("later"));
        assert!(enabled("sample_game"));

        // 「新しいゲームを自動で追加する」を入れたあとに加わったゲームは on にする。入れる前に加わった
        // ゲームは、もう見たゲームなので off のまま。
        services
            .save_settings(AppSettings {
                auto_add_new_games: true,
                ..services.settings()
            })
            .unwrap();
        services
            .apply_catalog(
                catalog_with(&["later", "latest"]),
                &services.catalog(),
                Utc::now(),
            )
            .unwrap();
        assert!(enabled("latest"));
        assert!(!enabled("later"));
        services.shutdown(SHUTDOWN_TIMEOUT);
    }

    /// 通信しないサービス。カタログの取得は通信せずに失敗させる。
    fn offline_services() -> (tempfile::TempDir, Services, flume::Receiver<ServiceEvent>) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().join("home"));
        paths.ensure().unwrap();
        ConfigStore::new(paths.clone())
            .save_settings(&AppSettings {
                fetch_on_startup: false,
                ..AppSettings::default()
            })
            .unwrap();
        let (sender, receiver) = flume::unbounded();
        let (services, _) = Services::start(paths, sender).unwrap();
        services
            .0
            .catalog_offline
            .store(true, std::sync::atomic::Ordering::Relaxed);
        (dir, services, receiver)
    }

    #[test]
    fn app_updates_ignore_legacy_opt_out_and_notify_once_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::under(dir.path().to_owned());
        paths.ensure().unwrap();
        let old_settings = "notify_new_entries = false\nnotify_app_updates = false\n";
        std::fs::write(paths.settings_file(), old_settings).unwrap();
        let (sender, _events) = flume::unbounded();
        let start = || Services::start(paths.clone(), sender.clone()).unwrap().0;
        let services = start();
        assert!(services.mark_app_update_notified("26.9.999"));
        assert_eq!(
            std::fs::read_to_string(paths.settings_file()).unwrap(),
            old_settings
        );
        drop(services);

        let services = start();
        assert!(!services.mark_app_update_notified("26.9.999"));
        assert!(!services.mark_app_update_notified("26.9.100"));
        assert!(!services.settings().notify_new_entries);
        assert!(services.mark_app_update_notified("26.10.100"));
        services.save_settings(services.settings()).unwrap();
        assert!(
            !std::fs::read_to_string(paths.settings_file())
                .unwrap()
                .contains("notify_app_updates")
        );
    }

    #[test]
    fn article_cleanup_preserves_reenabled_and_busy_sources() {
        let (_dir, services, _events) = offline_services();
        let now = Utc::now();
        services
            .with_store(|store| {
                for id in ["sample_game", "disabled", "busy", "retired"] {
                    store.apply_fetch(
                        id,
                        Channel::News,
                        &ImageIdentity::default(),
                        &[draft("1", "お知らせ", "<p>本文</p>")],
                        None,
                        now,
                    )?;
                }
                Ok(())
            })
            .unwrap();
        assert!(services.article_cleanup_preview().unwrap().is_empty());

        let mut download = sample_download();
        let source_yaml = download.files[1].1.clone();
        for id in ["disabled", "busy"] {
            download.files.push((
                format!("sources/games/{id}.yaml"),
                source_yaml.replace("id: sample_game", &format!("id: {id}")),
            ));
        }
        services
            .apply_catalog(download, &services.catalog(), now)
            .unwrap();
        services.0.shared.write().catalog_status.checked_at = Some(now);
        services
            .update_subscriptions(|subscriptions| {
                for id in ["sample_game", "disabled", "busy"] {
                    subscriptions.set_enabled(id, false);
                }
            })
            .unwrap();
        let mut preview = services.article_cleanup_preview().unwrap();
        preview.sort_unstable();
        assert_eq!(
            preview,
            ["busy", "disabled", "retired", "sample_game"].map(|id| (id.into(), 1))
        );

        services
            .update_subscriptions(|subscriptions| subscriptions.set_enabled("sample_game", true))
            .unwrap();
        services.0.running.lock().insert("busy".into());
        assert_eq!(services.cleanup_articles(&preview).unwrap(), 2);
        assert_eq!(services.cleanup_articles(&preview).unwrap(), 0);
        assert_eq!(
            services
                .with_store(|store| store.entry_counts(Channel::News))
                .unwrap(),
            HashMap::from([("busy".into(), 1), ("sample_game".into(), 1)])
        );
    }

    /// 手元の定義のお知らせのソース (RSS) を足して on にし、localhost への取得を許す。
    fn add_local_feed(services: &Services, id: &str, port: u16) {
        use gnn_core::source::{ListKind, ListSpec};
        let mut source = gnn_core::templates::blank(ListKind::Feed, id.into());
        source.lists = vec![ListSpec::empty(
            ListKind::Feed,
            format!("http://127.0.0.1:{port}/feed.xml"),
        )];
        services
            .save_local_source(id, &source.to_yaml().unwrap(), true)
            .unwrap();
        services
            .update_subscriptions(|subscriptions| {
                subscriptions.entry(id).allow_private_network = true;
            })
            .unwrap();
    }

    /// `condition` が成り立つまで待つ (10 秒まで)。
    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + StdDuration::from_secs(10);
        while !condition() {
            assert!(Instant::now() < deadline, "10 秒待っても成り立ちません");
            std::thread::sleep(StdDuration::from_millis(10));
        }
    }

    /// 閉じたあとのデータベースを開き直して、記事の数を数える。
    fn saved_entries(services: &Services) -> usize {
        Store::open(&services.paths().database_file())
            .unwrap()
            .query(&gnn_core::EntryQuery::channel(Channel::News))
            .unwrap()
            .len()
    }

    /// 合っている実装なら止まったままのところで、戻ってこないことを確かめる時間。誤った実装はこの間に
    /// 戻ってしまう (合っている実装は、どれだけ待っても戻らないので、遅い CI でも誤って落ちない)。
    const STILL_WAITING: StdDuration = StdDuration::from_millis(200);
    /// 期限に引っかからないよう、テストで長めに渡す `shutdown` の期限。
    const LONG: StdDuration = StdDuration::from_secs(30);
    /// 誤った実装が待ち続けても、テストが止まらないための外の期限。
    const WATCHDOG: StdDuration = StdDuration::from_secs(10);

    /// 画面からの書き込みの代わり。ストアのロックを取って知らせ、`release` に知らされるまでロックを
    /// 持ったまま待ってから、記事を 1 件書き込む。ロックを取ったら戻る。
    fn hold_store(services: &Services) -> (flume::Sender<()>, std::thread::JoinHandle<Result<()>>) {
        let (locked, is_locked) = flume::bounded(1);
        let (release, released) = flume::bounded::<()>(1);
        let holder = {
            let services = services.clone();
            std::thread::spawn(move || {
                services.with_store(|store| {
                    locked.send(()).unwrap();
                    released.recv().unwrap();
                    store
                        .apply_fetch(
                            "game",
                            Channel::News,
                            &ImageIdentity::default(),
                            &[draft("1", "お知らせ", "<p>本文</p>")],
                            None,
                            Utc::now(),
                        )
                        .map(|_| ())
                })
            })
        };
        is_locked.recv().unwrap();
        (release, holder)
    }

    /// 別のスレッドで `shutdown` を呼ぶ。結果はチャネルで受け取る。
    fn spawn_shutdown(services: &Services, timeout: StdDuration) -> flume::Receiver<bool> {
        let (sender, receiver) = flume::bounded(1);
        let services = services.clone();
        std::thread::spawn(move || {
            let _ = sender.send(services.shutdown(timeout));
        });
        receiver
    }

    /// `at` で 1 度だけ止める。止まったら 1 つ目に知らせ、2 つ目に知らされるまで待つ。
    fn pause_once(services: &Services, at: Pause) -> (flume::Receiver<()>, flume::Sender<()>) {
        let (paused, is_paused) = flume::bounded(1);
        let (resume, resumed) = flume::bounded::<()>(1);
        let armed = Mutex::new(Some((paused, resumed)));
        *services.0.pause.write() = Some(Arc::new(move |point| {
            if point != at {
                return;
            }
            let Some((paused, resumed)) = armed.lock().take() else {
                return;
            };
            let _ = paused.send(());
            let _ = resumed.recv();
        }));
        (is_paused, resume)
    }

    /// サービスからのストアの処理で、記事を 1 件書き込む。
    fn write_one(services: &Services) -> tokio::task::JoinHandle<Result<gnn_core::ApplyReport>> {
        let worker = services.clone();
        services
            .spawn(async move {
                worker
                    .blocking(|store| {
                        store.apply_fetch(
                            "game",
                            Channel::News,
                            &ImageIdentity::default(),
                            &[draft("1", "お知らせ", "<p>本文</p>")],
                            None,
                            Utc::now(),
                        )
                    })
                    .await
            })
            .expect("合図の前なので受け付ける")
    }

    #[test]
    fn shutdown_stops_the_loops_and_starts_nothing_afterwards() {
        let (_dir, services, events) = offline_services();
        services.spawn_scheduler();
        // 起動時のカタログの取り込み (テスト用のエラー) が済むまで待つ。
        wait_until(|| services.catalog_status().error.is_some());
        assert!(
            services.0.tasks.len() >= 2,
            "定期取得と予定の読み取りのループ"
        );

        // ループは合図ですぐ抜ける。ストアを閉じるのはテストを並べると遅れることがあるので、期限は長めにする。
        assert!(services.shutdown(LONG));
        assert!(services.0.tasks.is_empty(), "ループは抜けた");
        // ストアは閉じている。サービスの処理からは、合図のあとなので記録しない誤りになる。
        let closed = services.with_store(|store| store.source_states());
        assert!(closed.is_err());
        let refused = services
            .runtime()
            .block_on(services.blocking(|store| store.source_states()));
        assert!(is_stopped(&refused.unwrap_err()));

        // 合図の前の知らせは読み捨て、合図のあとに何も始まらないことを確かめる。
        while events.try_recv().is_ok() {}
        assert!(services.spawn(async {}).is_none());
        services.fetch_now(None);
        services.refresh_catalog();
        services.wake_analysis();
        services.0.wake.notify_one();
        let source = gnn_core::templates::blank(gnn_core::ListKind::Feed, "sample_game".into());
        let test = services.test_fetch(source, true, 5);
        assert!(
            services.runtime().block_on(test).is_err(),
            "テスト取得は取得せずに送り手を落とす"
        );
        assert!(services.0.tasks.is_empty());
        assert!(events.recv_timeout(STILL_WAITING).is_err());
        // 2 回目は 1 回目の結果を返す。
        assert!(services.shutdown(LONG));
    }

    #[test]
    fn shutdown_waits_for_image_io_after_the_fetch_was_cancelled() {
        let (_dir, services, _events) = offline_services();
        let images = services.images().clone();
        let (started, ready) = flume::bounded(1);
        let (release, wait) = flume::bounded(1);
        let task = services.0.runtime.spawn(async move {
            images
                .blocking(
                    &tokio::runtime::Handle::current(),
                    "key",
                    move |cache, key| {
                        started.send(()).unwrap();
                        wait.recv().unwrap();
                        cache.write(key, b"saved")
                    },
                )
                .await
        });
        ready.recv_timeout(WATCHDOG).unwrap();
        task.abort();
        let shutdown = spawn_shutdown(&services, LONG);
        wait_until(|| services.stopping());
        assert!(shutdown.recv_timeout(STILL_WAITING).is_err());
        release.send(()).unwrap();
        assert!(shutdown.recv_timeout(WATCHDOG).unwrap());
        assert_eq!(
            services.images().read("key").as_deref(),
            Some(&b"saved"[..])
        );
    }

    #[test]
    fn shutdown_waits_for_a_store_write_in_progress() {
        let (_dir, services, _events) = offline_services();
        // 画面からの書き込み (gpui の background で with_store を呼ぶのと同じ) が、ロックを持ったまま
        // 書き込みの途中にいる。
        let (release, holder) = hold_store(&services);
        let shutdown = spawn_shutdown(&services, LONG);
        wait_until(|| services.stopping());
        assert!(
            shutdown.recv_timeout(STILL_WAITING).is_err(),
            "書き込みの途中でストアを閉じない"
        );
        release.send(()).unwrap();
        holder.join().unwrap().unwrap();
        assert!(shutdown.recv_timeout(WATCHDOG).unwrap());
        assert_eq!(
            saved_entries(&services),
            1,
            "閉じる前に書き込みが済んでいる"
        );
    }

    #[test]
    fn service_writes_started_before_the_stop_are_finished() {
        let (_dir, services, _events) = offline_services();
        let (locked, is_locked) = flume::bounded(1);
        let (release, released) = flume::bounded::<()>(1);
        let worker = services.clone();
        let write = services
            .spawn(async move {
                worker
                    .blocking(move |store| {
                        locked.send(()).unwrap();
                        released.recv().unwrap();
                        store.apply_fetch(
                            "game",
                            Channel::News,
                            &ImageIdentity::default(),
                            &[draft("1", "お知らせ", "<p>本文</p>")],
                            None,
                            Utc::now(),
                        )
                    })
                    .await
            })
            .unwrap();
        // 書き込みは合図の前にロックを取り、合図を確かめ終えている。
        is_locked.recv().unwrap();
        let shutdown = spawn_shutdown(&services, LONG);
        wait_until(|| services.stopping());
        assert!(
            shutdown.recv_timeout(STILL_WAITING).is_err(),
            "書き込みの途中で戻らない"
        );
        release.send(()).unwrap();
        assert!(shutdown.recv_timeout(WATCHDOG).unwrap());
        assert!(
            services.runtime().block_on(write).unwrap().is_ok(),
            "合図が来ても最後まで書き込む"
        );
        assert_eq!(saved_entries(&services), 1);
    }

    #[test]
    fn service_store_work_is_waited_for_and_dropped_after_the_stop() {
        let (_dir, services, _events) = offline_services();
        // サービスの書き込みが、合図の前にストアのロックを取りに行く手前で止まっている。
        let (paused, resume) = pause_once(&services, Pause::StoreLock);
        let caller = write_one(&services);
        paused.recv_timeout(WATCHDOG).unwrap();
        // 待つ側を取り消しても、ストアの処理は待つ処理として数えたまま残る。
        caller.abort();
        assert!(
            services
                .runtime()
                .block_on(caller)
                .unwrap_err()
                .is_cancelled()
        );
        let shutdown = spawn_shutdown(&services, LONG);
        wait_until(|| services.stopping());
        assert!(
            shutdown.recv_timeout(STILL_WAITING).is_err(),
            "数えているストアの処理が済むまで戻らない"
        );
        resume.send(()).unwrap();
        assert!(shutdown.recv_timeout(WATCHDOG).unwrap());
        assert_eq!(
            saved_entries(&services),
            0,
            "合図のあとにロックを取ったので書き込まない"
        );
    }

    #[test]
    fn shutdown_gives_up_at_the_deadline() {
        let (_dir, services, _events) = offline_services();
        let (release, holder) = hold_store(&services);
        let started = Instant::now();
        let first = spawn_shutdown(&services, StdDuration::from_millis(300));
        assert!(!first.recv_timeout(WATCHDOG).expect("期限で戻る"));
        assert!(
            started.elapsed() >= StdDuration::from_millis(250),
            "期限までは待つ"
        );
        // 2 回目は待たずに 1 回目の結果を返す (待つなら、書き込みが続くあいだ戻らない)。
        let again = spawn_shutdown(&services, LONG);
        assert!(!again.recv_timeout(WATCHDOG).expect("すぐ戻る"));
        release.send(()).unwrap();
        holder.join().unwrap().unwrap();
        // 書き込みが続いていたのでストアは閉じず、書き込みは済んでいる。
        assert!(services.with_store(|store| store.source_states()).is_ok());
    }

    #[test]
    fn shutdown_does_not_wait_past_the_deadline_for_a_slow_close() {
        let (_dir, services, _events) = offline_services();
        // ストアを閉じる係 (WAL の書き戻し) が止まっている。
        let (paused, resume) = pause_once(&services, Pause::Close);
        let shutdown = spawn_shutdown(&services, StdDuration::from_millis(300));
        paused.recv_timeout(WATCHDOG).unwrap();
        let finished = shutdown.recv_timeout(WATCHDOG);
        resume.send(()).unwrap();
        assert!(
            !finished.expect("閉じ終わるのを期限より長く待たない"),
            "閉じ終わっていない"
        );
        // ストアは取り出したので、閉じ終わっていなくても、もう使えない。2 回目も同じ結果を返す。
        assert!(services.with_store(|store| store.source_states()).is_err());
        assert!(!services.shutdown(LONG));
    }

    #[test]
    fn shutdown_cancels_a_fetch_in_progress() {
        let (_dir, services, events) = offline_services();
        // 接続を受けたら知らせ、何も返さない HTTP サーバー。
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted, is_accepted) = flume::unbounded();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
                let _ = accepted.send(());
            }
        });
        add_local_feed(&services, "stalled", port);
        services.fetch_now(Some(vec!["stalled".into()]));
        is_accepted
            .recv_timeout(StdDuration::from_secs(10))
            .expect("取得が通信を始める");
        assert!(services.running().contains("stalled"));

        // HTTP の期限 (30 秒) を待たずに取り消す (取り消さなければ、この期限で false になる)。
        assert!(services.shutdown(WATCHDOG));
        assert!(services.running().is_empty());
        // 取り消した取得は、保存も取得ログの記録もせず (次の取得で取り直す)、画面に終わりを知らせない。
        let store = Store::open(&services.paths().database_file()).unwrap();
        assert!(!store.source_states().unwrap().contains_key("stalled"));
        assert!(!events.try_iter().any(|event| matches!(
            event,
            ServiceEvent::FetchFinished(_) | ServiceEvent::CycleFinished { .. }
        )));
    }

    #[test]
    fn unreadable_saved_entries_skip_the_network_and_count_as_a_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (_dir, services, events) = offline_services();
        // 取りに来たら数えるだけのサーバー。
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        {
            let hits = hits.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    hits.fetch_add(1, Ordering::SeqCst);
                    drop(stream);
                }
            });
        }
        add_local_feed(&services, "broken", port);
        // 保存済みの記事を読めない状態にする (取得の記録は書ける)。
        rusqlite::Connection::open(services.paths().database_file())
            .unwrap()
            .execute_batch("ALTER TABLE entries RENAME TO entries_gone")
            .unwrap();

        services.fetch_now(Some(vec!["broken".into()]));
        wait_until(|| {
            events
                .try_iter()
                .any(|event| matches!(event, ServiceEvent::CycleFinished { .. }))
        });
        // 空とみなして全件を取り直さない (通信しない)。失敗として記録し、次の取得までの間隔を延ばす。
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        let state = services
            .with_store(|store| store.source_states())
            .unwrap()
            .remove("broken")
            .expect("取得の記録");
        assert_eq!(state.last_status, Some(RunStatus::Failed));
        assert_eq!(state.consecutive_failures, 1);
        assert!(
            state
                .last_message
                .as_deref()
                .is_some_and(|message| message.contains("保存済みの記事を読めない")),
            "{:?}",
            state.last_message
        );
    }

    #[test]
    fn work_accepted_before_the_stop_is_waited_for() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (_dir, services, _events) = offline_services();
        // 受け付けが合図を確かめ終え、まだ処理を数えていないところで止める。
        let (paused, resume) = pause_once(&services, Pause::Register);
        let finished = Arc::new(AtomicBool::new(false));
        let spawner = {
            let services = services.clone();
            let finished = finished.clone();
            std::thread::spawn(move || {
                services
                    .spawn(async move { finished.store(true, Ordering::SeqCst) })
                    .is_some()
            })
        };
        paused.recv_timeout(WATCHDOG).unwrap();
        // 合図は受け付けが済むまで立たない (受け付けの途中で立つと、受け付けた処理を待ちそこねる)。
        let shutdown = spawn_shutdown(&services, LONG);
        assert!(shutdown.recv_timeout(STILL_WAITING).is_err());
        assert!(!services.stopping());
        resume.send(()).unwrap();
        assert!(spawner.join().unwrap(), "合図の前に受け付けた");
        assert!(shutdown.recv_timeout(WATCHDOG).unwrap());
        assert!(
            finished.load(Ordering::SeqCst),
            "受け付けた処理が済んでから戻る"
        );
    }

    #[test]
    fn analysis_stops_at_the_stop_signal_without_saving() {
        let (_dir, services, _events) = start_services();
        let id = news_source(&services).id().to_string();
        services
            .with_store(|store| {
                store.apply_fetch(
                    &id,
                    Channel::News,
                    &ImageIdentity::default(),
                    &[
                        draft(
                            "1",
                            "定期メンテナンスのお知らせ",
                            "<p>メンテナンスを実施します。</p>",
                        ),
                        draft("2", "新キャラクター登場", "<p>新しい仲間が加わります。</p>"),
                    ],
                    None,
                    Utc::now(),
                )
            })
            .unwrap();
        let inputs = pending(&services);
        assert_eq!(inputs.len(), 2);
        // 合図が立っていれば、残りの記事は読まずに戻る。
        let stop = CancellationToken::new();
        stop.cancel();
        let contexts = services.analysis_contexts();
        assert!(analyze(&inputs, &contexts, &gnn_schedule::extractor_id(), &stop).is_empty());

        // 合図のあとは、待ち行列も読まずに抜け、サービスからのストアの処理は始めない。
        services.0.stop.cancel();
        services.runtime().block_on(services.drain_analysis());
        assert_eq!(pending(&services).len(), 2);
        let refused = services
            .runtime()
            .block_on(services.blocking(|store| store.prune(Utc::now())));
        assert!(is_stopped(&refused.unwrap_err()));
        assert_eq!(pending(&services).len(), 2, "古い記事として消していない");
    }

    #[test]
    fn fetch_once_reads_every_schedule_and_then_closes_the_store() {
        let (_dir, services, _events) = offline_services();
        // 取得先は閉じたポートなので、取得はすぐ失敗する (外へは通信しない)。
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        add_local_feed(&services, "local_news", port);
        services
            .with_store(|store| {
                store.apply_fetch(
                    "local_news",
                    Channel::News,
                    &ImageIdentity::default(),
                    &[draft(
                        "1",
                        "定期メンテナンスのお知らせ",
                        "<p>2026年11月12日(木) 14:00～17:00 にメンテナンスを実施いたします。</p>",
                    )],
                    None,
                    Utc::now(),
                )
            })
            .unwrap();
        assert_eq!(pending(&services).len(), 1);

        let summaries = services.fetch_once_blocking();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].status, RunStatus::Failed);
        // 取得に失敗しても、保存済みの記事の予定は読み終えている (止める合図は立てない)。
        assert!(pending(&services).is_empty());
        assert!(
            services.0.tasks.is_empty(),
            "取得と予定の読み取りは済んでいる"
        );
        // ストアを閉じる (WAL の書き戻し) のは、テストを並べて動かすと 1 秒ほどかかることがあるので、
        // 期限は長めにする。
        assert!(services.shutdown(LONG));
        assert!(services.with_store(|store| store.source_states()).is_err());
    }

    #[test]
    fn analysis_shows_the_first_batch_then_publishes_later_batches_together() {
        let (_dir, services, events) = start_services();
        let id = news_source(&services).id().to_string();
        let drafts: Vec<_> = (0..ANALYSIS_BATCH * 3)
            .map(|n| {
                draft(
                    &n.to_string(),
                    "定期メンテナンスのお知らせ",
                    "<p>2026年11月12日(木) 14:00～17:00 にメンテナンスを実施いたします。</p>",
                )
            })
            .collect();
        services
            .with_store(|store| {
                store.apply_fetch(
                    &id,
                    Channel::News,
                    &ImageIdentity::default(),
                    &drafts,
                    None,
                    Utc::now(),
                )
            })
            .unwrap();
        let notifications = || {
            events
                .try_iter()
                .filter_map(|event| match event {
                    ServiceEvent::ScheduleChanged { sources } => Some(sources),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let mut cursor = None;
        services.runtime().block_on(async {
            assert!(services.analyze_batch(&mut cursor).await.unwrap());
            assert_eq!(pending(&services).len(), ANALYSIS_BATCH * 2);
            assert_eq!(notifications(), vec![vec![id.clone()]]);

            assert!(services.analyze_batch(&mut cursor).await.unwrap());
            assert!(pending(&services).is_empty());
            assert_eq!(notifications(), vec![vec![id]]);
            assert!(!services.analyze_batch(&mut cursor).await.unwrap());
            assert!(notifications().is_empty());
        });
    }

    #[test]
    fn analysis_queue_discards_disabled_sources_and_retries_unreadable_results() {
        let (_dir, services, _events) = start_services();
        let id = news_source(&services).id().to_string();
        let entry = services
            .with_store(|store| {
                store.apply_fetch(
                    &id,
                    Channel::News,
                    &ImageIdentity::default(),
                    &[draft("1", "お知らせ", "本文")],
                    None,
                    Utc::now(),
                )
            })
            .unwrap()
            .added[0]
            .id;
        // 文脈を決めてから最初の読み取りを始めるまでにソースが外れた。
        let (paused, resume) = pause_once(&services, Pause::StoreLock);
        let worker = services.clone();
        let task = services
            .spawn(async move { worker.drain_analysis().await })
            .unwrap();
        paused.recv_timeout(WATCHDOG).unwrap();
        services
            .update_subscriptions(|subs| subs.set_enabled(&id, false))
            .unwrap();
        resume.send(()).unwrap();
        services.runtime().block_on(task).unwrap();
        assert!(
            services
                .with_store(|store| store.entry_schedule(entry))
                .unwrap()
                .is_none()
        );

        services
            .update_subscriptions(|subs| subs.set_enabled(&id, true))
            .unwrap();
        services.runtime().block_on(services.drain_analysis());
        assert!(pending(&services).is_empty());

        // 再構築だけが必要なとき、その途中で読めない結果を消したら、同じ巡回で読み直す。
        let conn = rusqlite::Connection::open(services.paths().database_file()).unwrap();
        conn.execute(
            "UPDATE schedule_analysis SET status = 'found', result = 'broken' WHERE entry_id = ?1",
            [entry],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO schedule_stale_sources (source_id) VALUES (?1)",
            [&id],
        )
        .unwrap();
        services.runtime().block_on(services.drain_analysis());
        assert!(pending(&services).is_empty());
        assert!(
            !services
                .with_store(|store| store.has_stale_schedules())
                .unwrap()
        );
    }

    #[test]
    fn analysis_queue_reads_every_entry_and_rereads_when_context_changes() {
        let (_dir, services, _events) = start_services();
        let source = news_source(&services);
        let id = source.id().to_string();
        services
            .with_store(|store| {
                store.apply_fetch(
                    &id,
                    Channel::News, &ImageIdentity::default(),
                    &[
                        draft(
                            "1",
                            "定期メンテナンスのお知らせ",
                            "<p>2026年11月12日(木) 14:00～17:00 にメンテナンスを実施いたします。</p>",
                        ),
                        draft("2", "新キャラクター登場", "<p>新しい仲間が加わります。</p>"),
                    ],
                    None,
                    Utc::now(),
                )
            })
            .unwrap();
        assert_eq!(pending(&services).len(), 2);

        services.runtime().block_on(services.drain_analysis());
        assert!(pending(&services).is_empty());
        let entries = services
            .with_store(|store| store.query(&gnn_core::EntryQuery::channel(Channel::News)))
            .unwrap();
        // 何を読み取るかは抽出器が決める。ここではすべての記事に今の中身の結果があることだけを見る。
        for entry in &entries {
            let schedule = services
                .with_store(|store| store.entry_schedule(entry.id))
                .unwrap()
                .expect("読み取った結果");
            assert!(schedule.current);
        }

        // 本文の地域時刻を変えたら、保存済みの記事を読み直す (取り直しはしない)。
        let mut changed = source.config.clone();
        changed.schedule.timezone = Some("Asia/Shanghai".into());
        services
            .save_local_source(&id, &changed.to_yaml().unwrap(), false)
            .unwrap();
        assert_eq!(pending(&services).len(), 2);
        services.runtime().block_on(services.drain_analysis());
        assert!(pending(&services).is_empty());
    }

    #[test]
    fn rechecks_entries_with_upcoming_or_running_maintenance() {
        use gnn_core::schedule::{
            Certainty, Disposition, Maintenance, Schedule, Scope, Slot, TimeValue, When, Window,
            Zone,
        };
        let (_dir, services, _events) = start_services();
        let id = news_source(&services).id().to_string();
        let now = Utc::now();
        let at = |offset: Duration| {
            Slot::Value(TimeValue {
                when: When::Instant {
                    at: now + offset,
                    zone: Zone::Named("Asia/Tokyo".into()),
                },
                certainty: Certainty::Explicit,
                evidence: Vec::new(),
            })
        };
        let schedule = |start: Duration, end: Duration, disposition| Schedule {
            maintenance: vec![Maintenance {
                scope: Scope::Unknown,
                planned: Window {
                    start: at(start),
                    end: at(end),
                },
                actual: Window::default(),
                disposition,
                ongoing: None,
                changes: Vec::new(),
                evidence: Vec::new(),
            }],
            ..Schedule::default()
        };
        // 突き合わせで結び付かないよう、時間帯はすべて違えておく。
        let outcomes = [
            (
                "soon",
                schedule(
                    Duration::days(2),
                    Duration::days(2) + Duration::hours(3),
                    Disposition::Scheduled,
                ),
            ),
            (
                "running",
                schedule(
                    -Duration::hours(1),
                    Duration::hours(2),
                    Disposition::Scheduled,
                ),
            ),
            (
                "done",
                schedule(
                    -Duration::hours(6),
                    -Duration::hours(4),
                    Disposition::Completed,
                ),
            ),
            (
                "long_ago",
                schedule(
                    -Duration::days(2),
                    -Duration::days(2) + Duration::hours(3),
                    Disposition::Scheduled,
                ),
            ),
        ];
        services
            .with_store(|store| -> Result<()> {
                let drafts: Vec<EntryDraft> = outcomes
                    .iter()
                    .map(|(external_id, _)| draft(external_id, external_id, "<p>メンテナンス</p>"))
                    .collect();
                store.apply_fetch(
                    &id,
                    Channel::News,
                    &ImageIdentity::default(),
                    &drafts,
                    None,
                    now,
                )?;
                let inputs = store.pending_analyses("test", &[(id.clone(), "ctx".into())], 10)?;
                let results: Vec<AnalysisResult> = inputs
                    .iter()
                    .map(|input| AnalysisResult {
                        entry_id: input.entry_id,
                        revision: input.revision,
                        extractor: "test".into(),
                        context: "ctx".into(),
                        analyzed_at: now,
                        outcome: Ok(outcomes
                            .iter()
                            .find(|(external_id, _)| *external_id == input.title)
                            .unwrap()
                            .1
                            .clone()),
                    })
                    .collect();
                store.save_analyses(&results, &mut reconcile_source)?;
                Ok(())
            })
            .unwrap();
        let mut ids: Vec<String> = services
            .runtime()
            .block_on(services.recheck_ids(&id, now))
            .into_iter()
            .collect();
        ids.sort();
        assert_eq!(ids, vec!["running", "soon"]);
    }

    #[test]
    fn context_fingerprint_names_both_timezones() {
        let mut source = gnn_core::templates::blank(gnn_core::ListKind::Feed, "test".into());
        source.timezone = Some("Asia/Shanghai".into());
        source.schedule = Default::default();
        assert_eq!(
            AnalysisContext::of(&source).fingerprint,
            "timezone=Asia/Shanghai;server_timezone=-"
        );
        source.schedule.timezone = Some("Asia/Tokyo".into());
        source.schedule.server_timezone = Some("Asia/Shanghai".into());
        let context = AnalysisContext::of(&source);
        assert_eq!(context.timezone, chrono_tz::Asia::Tokyo);
        assert_eq!(context.server_timezone, Some(chrono_tz::Asia::Shanghai));
        assert_eq!(
            context.fingerprint,
            "timezone=Asia/Tokyo;server_timezone=Asia/Shanghai"
        );
    }

    #[test]
    fn catalog_sources_are_public_only_without_secrets() {
        let catalog = Catalog::from_files(sample_download().files, None);
        let id = "sample_game".to_owned();
        let local = gnn_core::templates::blank(gnn_core::ListKind::Feed, "mine".into());
        let subscriptions = Subscriptions {
            items: vec![
                gnn_core::Subscription {
                    allow_private_network: true,
                    ..gnn_core::Subscription::new(id.clone())
                },
                gnn_core::Subscription {
                    allow_private_network: true,
                    ..gnn_core::Subscription::new("mine")
                },
            ],
            ..Subscriptions::default()
        };
        let resolved = resolve(&catalog, &subscriptions, &[local], false);
        let catalog_source = resolved.iter().find(|source| source.id() == id).unwrap();
        assert_eq!(
            fetch_permissions(catalog_source),
            (NetworkPolicy::PublicOnly, false)
        );
        let mine = resolved
            .iter()
            .find(|source| source.id() == "mine")
            .unwrap();
        assert_eq!(fetch_permissions(mine), (NetworkPolicy::Any, true));
    }
}
