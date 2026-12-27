//! アプリ設定・購読・手元の取得定義・秘密情報のファイルと保存場所。
//!
//! ```text
//! config/
//!   settings.toml        アプリ設定
//!   subscriptions.toml   ソースの on/off と手元だけの上書き
//!   secrets.toml         ヘッダの {{secret:名前}} に入れる値 (共有しない)
//!   sources/<id>.yaml    手元の取得定義 (カタログと同じ形式。同じ ID ならカタログを置き換える)
//! data/
//!   catalog.json         取り込んだカタログの控え
//!   notified-version     最後に更新を通知したアプリの版
//! ```
//!
//! 書き出すファイル (ここのファイルと旧形式の `game_info.jsonl`) は `write_atomic` で書く。書き込みごとに
//! 別の一時ファイルに書いてから置き換えるので、書き込みの途中で落ちても元のファイルは壊れず、読み手は
//! 書きかけを見ない。落ちたときに残った一時ファイルは、同じファイルを次に書いたときに消す。

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::agenda::{Day, ScheduleFilter};
use crate::catalog::{Adopted, Adoption, Catalog};
use crate::source::{Channel, MIN_INTERVAL_MINUTES, SourceConfig};
use crate::source_v1;
use crate::subscription::{Subscription, Subscriptions};

/// 手元の定義に書く、エディタの補完用の JSON Schema の場所。
pub const SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/owayo/game-news-nexus-config/main/schema/source.schema.json";

/// アプリが使うディレクトリ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    config_dir: PathBuf,
    data_dir: PathBuf,
    cache_dir: PathBuf,
}

impl AppPaths {
    /// 環境変数 `GNN_HOME` があればその下、なければ OS 標準の場所を使う。
    pub fn resolve() -> Result<Self> {
        if let Some(home) = std::env::var_os("GNN_HOME") {
            return Ok(Self::under(PathBuf::from(home)));
        }
        let dirs = directories::ProjectDirs::from("", "", "game-news-nexus")
            .context("ホームディレクトリを特定できません")?;
        Ok(Self {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_dir().to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
        })
    }

    /// 1 つのディレクトリの下にまとめる。持ち運び用とテスト用。
    pub fn under(root: PathBuf) -> Self {
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        }
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.local_sources_dir(),
            &self.images_dir(),
            &self.icons_dir(),
            &self.logs_dir(),
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("{} を作成できません", dir.display()))?;
        }
        Ok(())
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    pub fn subscriptions_file(&self) -> PathBuf {
        self.config_dir.join("subscriptions.toml")
    }

    /// 手元の取得定義 (`<id>.yaml`) を置くディレクトリ。
    pub fn local_sources_dir(&self) -> PathBuf {
        self.config_dir.join("sources")
    }

    pub fn local_source_file(&self, id: &str) -> PathBuf {
        self.local_sources_dir().join(format!("{id}.yaml"))
    }

    /// 書式 1 の取得定義。移行のためだけに読む。
    pub fn legacy_sources_file(&self) -> PathBuf {
        self.config_dir.join("sources.toml")
    }

    pub fn secrets_file(&self) -> PathBuf {
        self.config_dir.join("secrets.toml")
    }

    pub fn database_file(&self) -> PathBuf {
        self.data_dir.join("nexus.db")
    }

    /// 取り込んだカタログの控え。
    pub fn catalog_cache_file(&self) -> PathBuf {
        self.data_dir.join("catalog.json")
    }

    pub fn images_dir(&self) -> PathBuf {
        self.cache_dir.join("images")
    }

    /// 利用者が登録したゲームのアイコン。
    pub fn icons_dir(&self) -> PathBuf {
        self.data_dir.join("icons")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// 二重起動を防ぐロック。起動中のアプリが持ち続ける。
    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join("instance.lock")
    }

    /// 起動中のアプリが、後から起動したアプリからの依頼を待ち受けるポート。
    pub fn instance_port_file(&self) -> PathBuf {
        self.data_dir.join("instance.port")
    }
}

/// トップに取り上げる予定の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickupTopic {
    StartsToday,
    EndsToday,
    StartsTomorrow,
    EndsTomorrow,
}

impl PickupTopic {
    pub const ALL: [Self; 4] = [
        Self::StartsToday,
        Self::EndsToday,
        Self::StartsTomorrow,
        Self::EndsTomorrow,
    ];

    pub fn filter(self) -> ScheduleFilter {
        match self {
            Self::StartsToday => ScheduleFilter::Starts(Day::Today),
            Self::EndsToday => ScheduleFilter::Ends(Day::Today),
            Self::StartsTomorrow => ScheduleFilter::Starts(Day::Tomorrow),
            Self::EndsTomorrow => ScheduleFilter::Ends(Day::Tomorrow),
        }
    }
}

/// 「すべてのお知らせ」のピックアップ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PickupSettings {
    /// 空なら表示しない。
    pub topics: Vec<PickupTopic>,
    pub interval_seconds: u32,
}

impl Default for PickupSettings {
    fn default() -> Self {
        Self {
            topics: PickupTopic::ALL.to_vec(),
            interval_seconds: 8,
        }
    }
}

impl PickupSettings {
    pub const INTERVAL_RANGE: std::ops::RangeInclusive<u32> = 1..=300;

    fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs(
            self.interval_seconds
                .clamp(*Self::INTERVAL_RANGE.start(), *Self::INTERVAL_RANGE.end())
                .into(),
        )
    }
}

/// アプリ設定 (`settings.toml`)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppSettings {
    /// 取得間隔の既定値 (分)。
    pub interval_minutes: u32,
    /// これより古い記事は取り込まない (日)。
    pub max_age_days: u32,
    /// 記事を残す日数。0 なら消さない。
    pub retention_days: u32,
    /// 起動したらすぐ取得する。
    pub fetch_on_startup: bool,
    /// カタログにあとから加わったゲームを自動で追加する (既定で on のグループに加わったゲームを、初めて
    /// 取り込んだときに on にする)。既定は切ってあり、加わったゲームは off のまま購読に足す (ソース画面で
    /// on にするまで、表示も取得もしない)。初めてカタログを取り込むとき (使い始め) は、この設定によらず
    /// 既定のグループを on にする ([`ConfigStore::initialize_subscriptions`])。
    ///
    /// 切っているあいだは設定ファイルに書かない (この項目を知らない前の版のアプリでも読めるままにする)。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_add_new_games: bool,
    /// 起動時にウィンドウを出さず、トレイに入れる。
    pub start_in_tray: bool,
    /// ウィンドウを閉じてもトレイに残り、定期取得を続ける。
    pub close_to_tray: bool,
    /// 新着記事を OS の通知で知らせる。
    pub notify_new_entries: bool,
    /// 今日・明日の日付が本文にある記事を一覧の上に出す。
    pub prioritize_today: bool,
    #[serde(skip_serializing_if = "PickupSettings::is_default")]
    pub pickup: PickupSettings,
    pub theme: ThemePreference,
    /// 同時に取得するソースの数。
    pub concurrency: usize,
    /// 既定の User-Agent。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    /// 指定すると、取得のたびに旧形式の `game_info.jsonl` をこのディレクトリに書き出す。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy_export_dir: Option<PathBuf>,
    /// 成人向けの版 (FANZA GAMES など、取得の定義の `adult: true`) を使うことに同意した時刻。
    /// `None` なら使わない。画面で入れるときは、毎回 18 歳以上であることを確かめてから今の時刻を
    /// 入れる。切るときは消す (同意を残さない)。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adult_consented_at: Option<DateTime<Utc>>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            interval_minutes: MIN_INTERVAL_MINUTES,
            max_age_days: 60,
            retention_days: 365,
            fetch_on_startup: true,
            auto_add_new_games: false,
            start_in_tray: false,
            close_to_tray: true,
            notify_new_entries: true,
            prioritize_today: true,
            pickup: PickupSettings::default(),
            theme: ThemePreference::System,
            concurrency: 4,
            user_agent: None,
            legacy_export_dir: None,
            adult_consented_at: None,
        }
    }
}

impl AppSettings {
    /// 成人向けの版を使うか (18 歳以上であることと、成人向けの内容を出すことに同意している)。
    pub fn adult_content(&self) -> bool {
        self.adult_consented_at.is_some()
    }

    pub fn interval_for(&self, source: &SourceConfig) -> u32 {
        source
            .interval_minutes
            .unwrap_or(self.interval_minutes)
            .max(MIN_INTERVAL_MINUTES)
    }

    /// 取得する期間 (日)。0 なら期間で絞らない。
    ///
    /// お知らせの記事は保存期間 (`retention_days`) を過ぎると消える (`Store::prune`)。消した記事を
    /// 次の取得で新着として入れ直して通知しないよう、取得する期間は保存期間までにする。
    pub fn max_age_for(&self, source: &SourceConfig) -> u32 {
        let days = source.max_age_days.unwrap_or(self.max_age_days);
        match source.channel {
            Channel::News => match (days, self.retention_days) {
                // 消さない設定 (保存期間 0) なら、取得する期間のまま。
                (days, 0) => days,
                // 期間で絞らない設定 (取得する期間 0) でも、消す期限より古い記事は取りに行かない。
                (0, retention) => retention,
                (days, retention) => days.min(retention),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

/// `secrets.toml`。ヘッダの `{{secret:名前}}` に入れる値。共有しない前提のファイル。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Secrets {
    pub values: BTreeMap<String, String>,
}

impl Secrets {
    /// `{{secret:名前}}` に入れる値。
    ///
    /// 置き換えるのは、取得の定義のテンプレートに書いた `{{secret:名前}}` の部分だけにする
    /// (`gnn-fetch` のテンプレートの展開が呼ぶ)。展開したあとの文字列から `{{secret:` を探して置き換えると、
    /// 取得先の応答から差し込んだ値 (変数・記事の URL など) に書かれた `{{secret:名前}}` まで秘密の値になり、
    /// 取得先へ送ってしまう。
    pub fn get(&self, name: &str) -> Result<&str> {
        let name = name.trim();
        self.values
            .get(name)
            .map(String::as_str)
            .with_context(|| format!("secrets.toml に `{name}` がありません"))
    }
}

/// 手元の取得定義のファイル。
#[derive(Debug, Clone, PartialEq)]
pub struct LocalSourceFile {
    pub path: PathBuf,
    /// ファイル名から決まる ID。
    pub id: String,
    pub text: String,
    /// 読めた定義。読めなければ理由。
    pub source: Result<SourceConfig, String>,
}

/// 取り込んだカタログの控え (`catalog.json`)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogCache {
    /// 取り込んだ取得先。固定のカタログと一致する控えだけを使う。
    pub location: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// 取り込んだ版 (コミットの SHA など)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// 取り込んだアプリの版。アプリを新しくしたら ETag を使わずに取り直し、前のアプリでは
    /// 読めなかった (新しいアプリが必要だった) ファイルを読み直す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// 書いたアプリのカタログの読み方の版 ([`crate::catalog::CATALOG_READER_VERSION`])。
    /// 今の版と違う控えは使わず、ETag なしで取り直す。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader_version: Option<u32>,
    /// 新しい版が成人向けなので、前の版を成人向けとして使っているソースの ID
    /// ([`Catalog::forced_adult_ids`])。控えの `files` は前の版の中身なので、読み直したら戻す。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forced_adult: Vec<String>,
    pub fetched_at: DateTime<Utc>,
    pub files: Vec<CachedFile>,
}

impl CatalogCache {
    /// このアプリの読み方で書いた控えか。
    pub fn is_current(&self) -> bool {
        self.reader_version == Some(crate::catalog::CATALOG_READER_VERSION)
    }

    /// 控えのファイルからカタログを作る。
    pub fn catalog(&self) -> Catalog {
        let files = self
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.text.as_str()));
        let mut catalog = Catalog::from_cached_files(files);
        catalog.force_adult(&self.forced_adult);
        catalog
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CachedFile {
    pub path: String,
    pub text: String,
}

/// 書式 1 の `sources.toml` から移した結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyMigration {
    /// 購読にしたソースの数。
    pub subscriptions: usize,
    /// 手元の定義として書き出したソースの ID。
    pub local_sources: Vec<String>,
    /// 元のファイルを移した先。
    pub backup: PathBuf,
}

/// 設定ファイルの読み書き。
#[derive(Debug, Clone)]
pub struct ConfigStore {
    paths: AppPaths,
}

struct SubscriptionLock {
    file: File,
}

impl Drop for SubscriptionLock {
    fn drop(&mut self) {
        // 子プロセスなどに複製されたハンドルが残っても、ここで排他区間を終える。
        let _ = self.file.unlock();
    }
}

/// 起動時に読み込んだ購読と、移行・カタログ追加の結果。
#[derive(Debug)]
pub struct SubscriptionSetup {
    pub subscriptions: Subscriptions,
    pub migrated: Option<LegacyMigration>,
    /// 購読に足したカタログのソース (on にしたものと、設定に従って off のまま足したもの)。
    pub adopted: Adopted,
}

impl ConfigStore {
    pub fn new(paths: AppPaths) -> Self {
        Self { paths }
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn load_settings(&self) -> Result<AppSettings> {
        let path = self.paths.settings_file();
        let Some(mut values) = load_toml::<toml::Table>(&path)? else {
            return Ok(AppSettings::default());
        };
        // 保存済みの取得先は読み飛ばす。カタログの取得先はアプリで固定する。
        values.remove("catalog");
        // 以前の版の設定。アプリ本体の更新は常に確認する。
        values.remove("notify_app_updates");
        let mut settings: AppSettings = values
            .try_into()
            .with_context(|| format!("{} の書式が誤っています", path.display()))?;
        settings.interval_minutes = settings.interval_minutes.max(MIN_INTERVAL_MINUTES);
        Ok(settings)
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        if settings.interval_minutes < MIN_INTERVAL_MINUTES {
            bail!("取得間隔は {MIN_INTERVAL_MINUTES} 分以上にしてください");
        }
        write_toml(&self.paths.settings_file(), settings, SETTINGS_HEADER)
    }

    fn notified_version_file(&self) -> PathBuf {
        self.paths.data_dir().join("notified-version")
    }

    pub fn load_notified_version(&self) -> Result<Option<String>> {
        let path = self.notified_version_file();
        match fs::read_to_string(&path) {
            Ok(version) => Ok(Some(version)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("{} を読めません", path.display())),
        }
    }

    pub fn save_notified_version(&self, version: &str) -> Result<()> {
        write_atomic(&self.notified_version_file(), version.as_bytes())
    }

    /// 購読を読む。ファイルがなければ `None` (初めての起動)。
    pub fn load_subscriptions(&self) -> Result<Option<Subscriptions>> {
        let _lock = self.lock_subscriptions()?;
        load_toml(&self.paths.subscriptions_file())
    }

    pub fn save_subscriptions(&self, subscriptions: &Subscriptions) -> Result<()> {
        let _lock = self.lock_subscriptions()?;
        self.write_subscriptions(subscriptions)
    }

    /// 最新の保存内容を読み直して変更する。別プロセスの変更を古い控えで上書きしない。
    pub fn update_subscriptions(
        &self,
        update: impl FnOnce(&mut Subscriptions),
    ) -> Result<Subscriptions> {
        let _lock = self.lock_subscriptions()?;
        let before = self.subscriptions_locked()?;
        self.update_subscriptions_locked(before, update)
    }

    fn subscriptions_locked(&self) -> Result<Subscriptions> {
        load_toml(&self.paths.subscriptions_file())?.context("購読が初期化されていません")
    }

    fn update_subscriptions_locked(
        &self,
        before: Subscriptions,
        update: impl FnOnce(&mut Subscriptions),
    ) -> Result<Subscriptions> {
        let mut subscriptions = before.clone();
        update(&mut subscriptions);
        if subscriptions != before {
            self.write_subscriptions(&subscriptions)?;
        }
        Ok(subscriptions)
    }

    fn write_subscriptions(&self, subscriptions: &Subscriptions) -> Result<()> {
        write_toml(
            &self.paths.subscriptions_file(),
            subscriptions,
            SUBSCRIPTIONS_HEADER,
        )
    }

    /// 購読がなければ移行または初期化し、新しいカタログ項目を補う。読み取りから保存まで同じロックで守る。
    ///
    /// カタログのソースの足し方:
    /// - 初めてカタログを取り込むとき (使い始め) は、`default: true` のグループのソースを on にする。
    ///   済ませたことは購読の `catalog_initialized` に残す。ソースがない (まだ取り込めていない・どれも
    ///   このアプリでは使えない) カタログでは済ませたことにしない。印を書くのは、このアプリが作った購読と
    ///   書式 1 から移した購読だけ (印のない前の版の購読は、空でなければ済ませたものとして扱い、印は足さない)。
    /// - そのあとカタログに加わったソースは、off のまま足す (既定)。設定の `auto_add_new_games` を
    ///   入れていれば、`default: true` のグループのソースを on にする。
    /// - グループ (`groups.yaml`) を読めていないあいだは、既定で on にするソースを決められないので、
    ///   on にするかを決める足し方はしない (次に取り込んだときに足す。足していないソースは off)。
    /// - 書式 1 から移した購読は、もう使うソースを選んでいるので、取り込みを済ませたものとして扱う。
    pub fn initialize_subscriptions(
        &self,
        catalog: &Catalog,
        settings: &AppSettings,
    ) -> Result<SubscriptionSetup> {
        let _lock = self.lock_subscriptions()?;
        let mut migrated = None;
        let mut created = false;
        let mut subscriptions: Subscriptions = match load_toml(&self.paths.subscriptions_file())? {
            Some(subscriptions) => subscriptions,
            // 旧形式と配信カタログを照合してから、購読と手元の定義に分ける。
            None if catalog.is_empty() && self.paths.legacy_sources_file().exists() => {
                return Ok(SubscriptionSetup {
                    subscriptions: Subscriptions::default(),
                    migrated: None,
                    adopted: Adopted::default(),
                });
            }
            None => {
                migrated = self.migrate_legacy_sources_locked(catalog, settings)?;
                match load_toml(&self.paths.subscriptions_file())? {
                    Some(subscriptions) => subscriptions,
                    None => {
                        created = true;
                        Subscriptions {
                            catalog_initialized: Some(false),
                            ..Subscriptions::default()
                        }
                    }
                }
            }
        };
        let before = subscriptions.clone();
        let initialized = migrated.is_some() || subscriptions.catalog_adopted();
        let adoption = if initialized && !settings.auto_add_new_games {
            Some(Adoption::KeepOff)
        } else {
            catalog.has_groups().then_some(Adoption::GroupDefaults)
        };
        let adopted = match adoption {
            Some(adoption) => catalog.adopt_new_entries(&mut subscriptions, adoption),
            None => Adopted::default(),
        };
        subscriptions.catalog_initialized = match before.catalog_initialized {
            // 印のない前の版の購読には、印を足さない (足すと、前の版のアプリがこの購読を読めなくなる)。
            // 取り込めば購読が空でなくなり、印がなくても取り込み済みと決まる
            // ([`Subscriptions::catalog_adopted`])。
            None if migrated.is_none() => None,
            _ => Some(
                initialized || (adoption == Some(Adoption::GroupDefaults) && !catalog.is_empty()),
            ),
        };
        if created || subscriptions != before {
            self.write_subscriptions(&subscriptions)?;
        }
        Ok(SubscriptionSetup {
            subscriptions,
            migrated,
            adopted,
        })
    }

    /// 置き換えない別ファイルで、スレッド・プロセスをまたいで購読の読み書きを排他する。
    /// ロック中は待ち続けず誤りを返す。ファイルは消さず、ガードの破棄時に明示的にロックを外す。
    fn lock_subscriptions(&self) -> Result<SubscriptionLock> {
        let dir = self.paths.config_dir();
        fs::create_dir_all(dir).with_context(|| format!("{} を作成できません", dir.display()))?;
        let path = dir.join("subscriptions.lock");
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("{} を開けません", path.display()))?;
        file.try_lock().context(
            "購読をロックできません。ほかの処理が使用中なら、少し待ってからやり直してください",
        )?;
        Ok(SubscriptionLock { file })
    }

    pub fn load_secrets(&self) -> Result<Secrets> {
        load_toml(&self.paths.secrets_file()).map(Option::unwrap_or_default)
    }

    /// 手元の取得定義をすべて読む。読めないファイルも理由と一緒に返す。
    pub fn load_local_sources(&self) -> Result<Vec<LocalSourceFile>> {
        let dir = self.paths.local_sources_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err).with_context(|| format!("{} を読めません", dir.display())),
        };
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("yaml") {
                continue;
            }
            let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            // 1 つのファイルを読めなくても (UTF-8 でない・同じ名前のフォルダなど)、理由を残してほかの定義は
            // 読む (ここで誤りを返すと、アプリが起動しなくなる)。
            let text = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) => {
                    let reason = if err.kind() == std::io::ErrorKind::InvalidData {
                        "UTF-8 の文字として読めません。UTF-8 で保存してください".to_string()
                    } else {
                        format!("ファイルを読めません: {err}")
                    };
                    files.push(LocalSourceFile {
                        path,
                        id,
                        text: String::new(),
                        source: Err(reason),
                    });
                    continue;
                }
            };
            let source = SourceConfig::from_yaml(&text)
                .map_err(|err| err.to_string())
                .and_then(|source| {
                    if source.id == id {
                        Ok(source)
                    } else {
                        Err(format!(
                            "ファイル名 ({id}.yaml) と id ({}) を同じにしてください",
                            source.id
                        ))
                    }
                });
            files.push(LocalSourceFile {
                path,
                id,
                text,
                source,
            });
        }
        files.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(files)
    }

    /// 手元の取得定義を書く。`text` は YAML の全文 (コメントを含めて利用者が書いたもの)。
    pub fn save_local_source(&self, id: &str, text: &str) -> Result<PathBuf> {
        let _lock = self.lock_subscriptions()?;
        self.save_local_source_locked(id, text)
    }

    fn save_local_source_locked(&self, id: &str, text: &str) -> Result<PathBuf> {
        let source = SourceConfig::from_yaml(text).map_err(|err| anyhow::anyhow!("{err}"))?;
        if source.id != id {
            bail!("ID を `{id}` から変えることはできません");
        }
        let path = self.paths.local_source_file(id);
        write_atomic(&path, text.as_bytes())?;
        Ok(path)
    }

    /// 手元の取得定義を消す。なければ何もしない。
    pub fn delete_local_source(&self, id: &str) -> Result<()> {
        let _lock = self.lock_subscriptions()?;
        self.delete_local_source_locked(id)
    }

    fn delete_local_source_locked(&self, id: &str) -> Result<()> {
        match fs::remove_file(self.paths.local_source_file(id)) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                Err(err).context("手元の定義を消せません")
            }
            _ => Ok(()),
        }
    }

    /// 手元の定義の保存 (`Some`)・削除 (`None`) と購読の変更を同じロックで行う。
    /// 定義の読み直しや購読の保存に失敗したら、ロックを外す前に元のファイルに戻す。
    pub fn update_local_source(
        &self,
        id: &str,
        text: Option<&str>,
        update: impl FnOnce(&mut Subscriptions),
    ) -> Result<(Vec<LocalSourceFile>, Subscriptions)> {
        let _lock = self.lock_subscriptions()?;
        let subscriptions = self.subscriptions_locked()?;
        let path = self.paths.local_source_file(id);
        let original = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(err).with_context(|| format!("{} を読めません", path.display()));
            }
        };
        match text {
            Some(text) => {
                self.save_local_source_locked(id, text)?;
            }
            None => self.delete_local_source_locked(id)?,
        }
        let commit = || {
            let files = self.load_local_sources()?;
            let saved = files.iter().find(|file| file.id == id);
            if saved.map(|file| file.text.as_str()) != text {
                bail!("手元の定義の変更を確認できません");
            }
            let subscriptions = self.update_subscriptions_locked(subscriptions, update)?;
            Ok((files, subscriptions))
        };
        commit().map_err(|error| {
            let restored = match original {
                Some(bytes) => write_atomic(&path, &bytes),
                None => self.delete_local_source_locked(id),
            };
            match restored {
                Ok(()) => error,
                Err(err) => error.context(format!("{} を元に戻せません: {err:#}", path.display())),
            }
        })
    }

    pub fn load_catalog_cache(&self) -> Result<Option<CatalogCache>> {
        let path = self.paths.catalog_cache_file();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(err).with_context(|| format!("{} を読めません", path.display()));
            }
        };
        match serde_json::from_str(&text) {
            Ok(cache) => Ok(Some(cache)),
            Err(err) => {
                // 控えなので、壊れていれば使わずに取り直す。
                tracing::warn!("カタログの控えを読めないため使いません: {err}");
                Ok(None)
            }
        }
    }

    pub fn save_catalog_cache(&self, cache: &CatalogCache) -> Result<()> {
        let text = serde_json::to_string(cache).context("カタログの控えを作れません")?;
        write_atomic(&self.paths.catalog_cache_file(), text.as_bytes())
    }

    /// 書式 1 の `sources.toml` を、購読と手元の定義 (書式 2) に移す。
    ///
    /// `subscriptions.toml` がまだなく、`sources.toml` があるときだけ行う。カタログと同じ
    /// ID のソースはカタログの定義を使い、on/off・アイコン・取得間隔・期間だけを購読に移す
    /// (書式 1 の定義は同梱のプリセットを写したもので、手元で写しを残すとカタログの修正が
    /// 届かなくなるため)。カタログにないソースは手元の定義にする。元のファイルは
    /// `sources.toml.bak` に移すので、手で直していた定義はそこから戻せる。
    ///
    /// 書き出す定義はすべて読み直して元と同じか確かめ、ファイルを書く前に誤りを見つける。
    /// `settings` は移す前のアプリ設定 (取得間隔・期間を引き継ぐために使う)。
    pub fn migrate_legacy_sources(
        &self,
        catalog: &Catalog,
        settings: &AppSettings,
    ) -> Result<Option<LegacyMigration>> {
        let _lock = self.lock_subscriptions()?;
        self.migrate_legacy_sources_locked(catalog, settings)
    }

    fn migrate_legacy_sources_locked(
        &self,
        catalog: &Catalog,
        settings: &AppSettings,
    ) -> Result<Option<LegacyMigration>> {
        let legacy = self.paths.legacy_sources_file();
        if !legacy.exists() || self.paths.subscriptions_file().exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&legacy)
            .with_context(|| format!("{} を読めません", legacy.display()))?;
        let file = source_v1::SourcesFile::parse(&text)
            .with_context(|| format!("{} の書式が誤っています", legacy.display()))?;

        // 書式 1 で未指定ならアプリ設定の値で動いていた。カタログに値があると、未指定のまま
        // 移すと変わってしまうので、今のアプリ設定の値を購読の上書きにする。
        let carry = |old: Option<u32>, catalog: Option<u32>, app: u32| match (old, catalog) {
            (old, catalog) if old == catalog => None,
            (None, Some(_)) => Some(app),
            (old, _) => old,
        };

        let mut subscriptions = Subscriptions::default();
        let mut local_files = Vec::new();
        for old in &file.sources {
            let converted = old.to_v2();
            let source = converted.source;
            let mut subscription = Subscription {
                enabled: converted.enabled,
                icon: converted.local_icon,
                ..Subscription::new(source.id.clone())
            };
            let keep_local = match catalog.get(&source.id) {
                Some(entry) => {
                    // 取得間隔と期間は購読の上書きにする。
                    subscription.interval_minutes = carry(
                        source.interval_minutes,
                        entry.source.interval_minutes,
                        settings.interval_minutes,
                    );
                    subscription.max_age_days = carry(
                        source.max_age_days,
                        entry.source.max_age_days,
                        settings.max_age_days,
                    );
                    false
                }
                None => true,
            };
            if keep_local {
                let text = source_file_text(&source)?;
                let reread = SourceConfig::from_yaml(&text).map_err(|err| {
                    anyhow::anyhow!(
                        "{} を移せません (書き出した定義を読めません): {err}",
                        source.id
                    )
                })?;
                if reread != source {
                    bail!(
                        "{} を移せません (書き出した定義を読み直すと内容が変わります)",
                        source.id
                    );
                }
                local_files.push((source.id.clone(), text));
            }
            subscriptions.items.push(subscription);
        }
        let mut local_sources = Vec::new();
        for (id, text) in local_files {
            write_atomic(&self.paths.local_source_file(&id), text.as_bytes())?;
            local_sources.push(id);
        }
        self.write_subscriptions(&subscriptions)?;

        let mut backup = legacy.with_extension("toml.bak");
        if backup.exists() {
            backup =
                legacy.with_extension(format!("toml.{}.bak", Utc::now().format("%Y%m%d%H%M%S")));
        }
        fs::rename(&legacy, &backup).with_context(|| {
            format!("{} を {} に移せません", legacy.display(), backup.display())
        })?;
        Ok(Some(LegacyMigration {
            subscriptions: subscriptions.items.len(),
            local_sources,
            backup,
        }))
    }
}

/// 手元の定義のファイルの中身。名前のコメントと、エディタの補完用の Schema の指定を付ける。
pub fn source_file_text(source: &SourceConfig) -> Result<String> {
    let body = source.to_yaml().map_err(|err| anyhow::anyhow!("{err}"))?;
    // 名前はコメントの 1 行に入れるので、改行 (YAML では CR だけでも改行になる) と制御文字・行と段落の
    // 区切りを空白にする。残すと、カタログの定義を写したときに、名前の続きが定義の項目として読まれる。
    let name: String = source
        .name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    Ok(format!(
        "# {name}\n# yaml-language-server: $schema={SCHEMA_URL}\n{body}"
    ))
}

const SETTINGS_HEADER: &str =
    "# Game News Nexus のアプリ設定。アプリの設定画面からも変更できる。\n\n";
const SUBSCRIPTIONS_HEADER: &str = "# Game News Nexus の購読。どのソースを使うか (enabled) と、手元だけの上書き。\n# アプリのソース画面からも変更できる。\n\n";

fn load_toml<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("{} を読めません", path.display())),
    };
    let value = toml::from_str(&text)
        .with_context(|| format!("{} の書式が誤っています", path.display()))?;
    Ok(Some(value))
}

fn write_toml<T: Serialize>(path: &Path, value: &T, header: &str) -> Result<()> {
    let body = toml::to_string_pretty(value).context("設定を TOML にできません")?;
    write_atomic(path, format!("{header}{body}").as_bytes())
}

/// 一時ファイルの名前の終わり。一時ファイルは `.<名前>.<PID>.<通し番号>.tmp` (前の書き方は `.<名前>.<PID>.tmp`)。
/// この形の名前は、アプリの一時ファイルの名前として扱う (古くなったら消す)。
const TEMP_SUFFIX: &str = ".tmp";

/// 一時ファイルを作り直す回数の上限。名前が重なるのは、落ちたプロセスの残りと PID が重なったときだけ。
const TEMP_ATTEMPTS: usize = 16;

/// 消す一時ファイルの古さ。書き込みはメモリーの中身を 1 回書いて sync するだけなので、これより古い一時ファイルは、
/// 書き込みの途中で落ちた (止められた) プロセスの残りとみなす。新しいものは、ほかのプロセス (`--fetch-once`) の
/// 書き込みの途中かもしれないので残す。目安であって、書き込みの途中でないことの保証ではない (長く止まっていた
/// プロセスや、時計が進んだとき)。そのときは、その書き込みの置き換えが失敗するだけで、ファイルは壊れない。
const STALE_TEMP_AGE: Duration = Duration::from_secs(60 * 60);

/// 一時ファイルの名前に付ける、プロセスの中の通し番号。
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// `path` を `bytes` に置き換える。書き込みごとに別の一時ファイル (同じディレクトリの
/// `.<名前>.<PID>.<通し番号>.tmp`) に書いて sync し、閉じてから置き換える。
///
/// - 置き換えは原子的なので、書き込みの途中でプロセスが落ちても (止められても)、`path` は前の中身か新しい中身の
///   どちらかそのもので、壊れない (置き換える前に止まれば前の中身)。読み手も書きかけを見ない。
/// - 同じ `path` を同時に書いても (同じプロセスでもほかのプロセスでも)、一時ファイルを共有しない。残るのは、
///   置き換えに成功した書き込みのどれか 1 つの中身そのもの。どれが残るか (呼び出しの順・中身の新しさ) は
///   約束しないので、決めたいときは呼び出し側で並べる。
/// - 失敗したら、一時ファイルを閉じてから消す。置き換えたあと、同じ `path` の古い一時ファイル (落ちたプロセスの
///   残り) を消す。どちらの後始末もできる範囲で行い、できなくても結果を変えない。
/// - 電源断・OS の落ちへの備えは、置き換える前に中身を sync するところまで。置き換え自体がディスクに残ったかは
///   (ディレクトリを sync しないので) ファイルシステムに任せ、電源断のあとに新しい中身が残っていることは約束しない。
///
/// Windows は、置き換える先をほかのプログラム (ウイルス対策の検査、旧形式を読むアプリなど) が開いていると、
/// 置き換えを断ることがある (std の rename は `MoveFileExW` が断ったら POSIX の置き換えでやり直すが、それでも
/// `ERROR_ACCESS_DENIED` になることがある)。そのときは前の中身が残るだけなので、待ってやり直さない
/// (呼び出し元は画面のスレッドやロックの中で、同期のまま呼ぶ)。また、開かれているファイルの置き換え (その
/// POSIX の置き換え) と重なって、ほかのスレッド・プロセスが `path` を開くと、見つからない (`NotFound`) ことがある
/// のを、この PC の実験で見ている (置き換えが戻った直後に同じスレッドで開く実験では起きなかった)。書き込みと
/// 重なりうる読み手は、見つからないことを「ない」と決めつけない。
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_with(path, |file| file.write_all(bytes).map_err(Into::into))
}

/// 一時ファイルに順に書き、すべて書けたときだけ置き換える。
pub(crate) fn write_atomic_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let dir = path.parent().context("保存先のディレクトリがありません")?;
    fs::create_dir_all(dir).with_context(|| format!("{} を作成できません", dir.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("ファイル名がありません")?;
    let (tmp, file) = create_temp(dir, file_name, &TEMP_SEQUENCE)?;
    #[cfg(test)]
    run_after_temp_created();
    replace_with(file, write, &tmp, path)?;
    remove_stale_temps(dir, file_name, SystemTime::now());
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// テストで、一時ファイルを作ってから書く前に止める場所 (競合の順番を決める・途中で止まった書き込みをまねる)。
    /// 置いたスレッドの次の `write_atomic` で 1 度だけ呼ぶ。
    static AFTER_TEMP_CREATED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn run_after_temp_created() {
    // 外してから呼ぶ (中で書いても、もう呼ばない)。
    if let Some(hook) = AFTER_TEMP_CREATED.with(|hook| hook.borrow_mut().take()) {
        hook();
    }
}

/// 書き込みごとに別の一時ファイル `<dir>/.<file_name>.<PID>.<通し番号>.tmp` を作る。同じプロセスの書き込みどうしは
/// 通し番号 (`counter` から取る) で、ほかのプロセス (`--fetch-once`) とは PID で分かれる。落ちたプロセスの残りと
/// 名前が重なったら (PID が使い回されたとき)、残りには触らずに (`create_new`) 次の番号で作り直す。
fn create_temp(dir: &Path, file_name: &str, counter: &AtomicU64) -> Result<(PathBuf, File)> {
    let pid = std::process::id();
    for _ in 0..TEMP_ATTEMPTS {
        let sequence = counter.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{file_name}.{pid}.{sequence}{TEMP_SUFFIX}"));
        match File::create_new(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(err).with_context(|| format!("{} を作成できません", tmp.display()));
            }
        }
    }
    bail!(
        "{} の一時ファイルを作成できません",
        dir.join(file_name).display()
    )
}

/// 一時ファイル `tmp` (開いた `file`) に書いて sync し、閉じてから `path` に置き換える。書く段か置き換える段で
/// 失敗したら、閉じた一時ファイルを消す (書きかけや、置き換えられなかった一時ファイルを残さない)。消せなくても、
/// 返すのは元の誤り。
fn replace_with(
    mut file: File,
    write: impl FnOnce(&mut File) -> Result<()>,
    tmp: &Path,
    path: &Path,
) -> Result<()> {
    let written = write(&mut file)
        .and_then(|()| file.sync_all().map_err(Into::into))
        .with_context(|| format!("{} に書き込めません", tmp.display()));
    drop(file);
    let result = written.and_then(|()| {
        fs::rename(tmp, path).with_context(|| format!("{} を置き換えられません", path.display()))
    });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// `dir` にある `file_name` の一時ファイルのうち、最終更新が `now` の `STALE_TEMP_AGE` より前のもの (書き込みの
/// 途中で落ちたプロセスの残り。前の書き方のものも) を消す。最終更新が分からない・先の時刻のものは残す。普通の
/// ファイルだけを見て (`DirEntry::metadata` はシンボリックリンクをたどらない)、ディレクトリ・リンク・ほかの名前の
/// ファイルには触らない (旧形式を書き出すディレクトリは利用者のもの)。消せなくても誤りにしない (次に書いたときに
/// また消す)。ディレクトリを読み通すので、頻度を下げるならここを呼ぶ回数で決める。
fn remove_stale_temps(dir: &Path, file_name: &str, now: SystemTime) {
    let Some(cutoff) = now.checked_sub(STALE_TEMP_AGE) else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| is_temp_of(name, file_name))
        {
            continue;
        }
        let stale = entry.metadata().is_ok_and(|metadata| {
            metadata.is_file() && metadata.modified().is_ok_and(|modified| modified < cutoff)
        });
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// `name` が `file_name` の一時ファイル (`.<名前>.<PID>.<通し番号>.tmp`、前の書き方の `.<名前>.<PID>.tmp`) の名前か。
fn is_temp_of(name: &str, file_name: &str) -> bool {
    let Some(numbers) = name
        .strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(file_name))
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(TEMP_SUFFIX))
    else {
        return false;
    };
    let numbers: Vec<&str> = numbers.split('.').collect();
    numbers.len() <= 2
        && numbers
            .iter()
            .all(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::CATALOG_URL;
    use pretty_assertions::assert_eq;
    use std::cell::RefCell;
    use std::io::Read as _;
    use std::rc::Rc;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;

    fn store() -> (tempfile::TempDir, ConfigStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(AppPaths::under(dir.path().to_path_buf()));
        store.paths().ensure().unwrap();
        (dir, store)
    }

    fn sample_catalog() -> Catalog {
        Catalog::from_files(
            [
                (
                    "groups.yaml",
                    "groups:\n  - id: games\n    name: Games\n    default: true\n",
                ),
                (
                    "sources/games/sample_game.yaml",
                    "schema: 2\nmin_app_version: '26.11.6'\nid: sample_game\nname: Sample Game\nicon: 'https://example.com/icon.png'\nlists:\n  - kind: feed\n    request:\n      url: 'https://example.com/feed.xml'\n",
                ),
            ],
            None,
        )
    }

    #[test]
    fn pickup_settings_extend_existing_files_and_round_trip() {
        let (_dir, store) = store();
        fs::write(store.paths().settings_file(), "interval_minutes = 90\n").unwrap();
        let mut settings = store.load_settings().unwrap();
        assert_eq!(settings.interval_minutes, 90);
        assert_eq!(settings.pickup.topics, PickupTopic::ALL);
        assert_eq!(settings.pickup.interval(), Duration::from_secs(8));

        settings.pickup.topics = vec![PickupTopic::StartsToday, PickupTopic::EndsTomorrow];
        settings.pickup.interval_seconds = 27;
        store.save_settings(&settings).unwrap();
        assert_eq!(store.load_settings().unwrap(), settings);

        settings.pickup.topics.clear();
        store.save_settings(&settings).unwrap();
        assert!(store.load_settings().unwrap().pickup.topics.is_empty());

        settings.pickup.interval_seconds = 0;
        assert_eq!(settings.pickup.interval(), Duration::from_secs(1));
    }

    /// 親の書き込み中に別プロセスで購読へ触れる。通常のテスト実行では何もしない。
    #[test]
    fn subscriptions_process_lock_probe() {
        let Some(home) = std::env::var_os("GNN_TEST_SUBSCRIPTIONS_HOME") else {
            return;
        };
        let store = ConfigStore::new(AppPaths::under(home.into()));
        assert!(
            store
                .initialize_subscriptions(&Catalog::default(), &AppSettings::default())
                .is_err()
        );
        assert!(store.load_subscriptions().is_err());
        assert!(store.save_subscriptions(&Subscriptions::default()).is_err());
        assert!(
            store
                .update_subscriptions(|_| panic!("ロック中に変更しない"))
                .is_err()
        );
        assert!(
            store
                .migrate_legacy_sources(&Catalog::default(), &AppSettings::default())
                .is_err()
        );
    }

    /// Windows の置き換え中に名前が一瞬消える状況を、待ち時間に頼らず再現する。
    fn probe_during_subscription_write(paths: AppPaths, missing: bool) {
        on_temp_created(move || {
            let path = paths.subscriptions_file();
            let backup = path.with_extension("test-backup");
            if missing {
                fs::rename(&path, &backup).unwrap();
            }
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "config::tests::subscriptions_process_lock_probe",
                    "--nocapture",
                ])
                .env(
                    "GNN_TEST_SUBSCRIPTIONS_HOME",
                    paths.config_dir().parent().unwrap(),
                )
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // ロックを待ち続ける実装に退行しても、子プロセスを残さずテストを失敗させる。
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let timed_out = loop {
                if child.try_wait().unwrap().is_some() {
                    break false;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    break true;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let output = child.wait_with_output().unwrap();
            if missing {
                fs::rename(backup, path).unwrap();
            }
            assert!(
                !timed_out && output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        });
    }

    #[test]
    fn subscription_replacement_cannot_be_mistaken_for_first_start() {
        let (_dir, store) = store();
        let catalog = sample_catalog();
        let mut subscriptions = catalog.default_subscriptions();
        let custom = subscriptions.entry("sample_game");
        custom.enabled = false;
        custom.interval_minutes = Some(37);
        custom.icon = Some("custom.png".into());
        store.save_subscriptions(&subscriptions).unwrap();

        probe_during_subscription_write(store.paths().clone(), true);
        store.save_subscriptions(&subscriptions).unwrap();
        let setup = store
            .initialize_subscriptions(&catalog, &AppSettings::default())
            .unwrap();
        assert_eq!(setup.subscriptions, subscriptions);
        assert_eq!(setup.migrated, None);
        assert!(setup.adopted.is_empty());
        assert_eq!(store.load_subscriptions().unwrap(), Some(subscriptions));
    }

    #[test]
    fn first_subscription_initialization_excludes_other_processes() {
        let (_dir, store) = store();
        let catalog = sample_catalog();
        probe_during_subscription_write(store.paths().clone(), false);
        let setup = store
            .initialize_subscriptions(&catalog, &AppSettings::default())
            .unwrap();
        assert_eq!(setup.subscriptions, catalog.default_subscriptions());
        assert_eq!(setup.migrated, None);
        assert_eq!(
            store.load_subscriptions().unwrap(),
            Some(setup.subscriptions)
        );
    }

    const TWO_GROUPS: &str = "groups:\n  - id: games\n    name: Games\n    default: true\n  - id: media\n    name: Media\n";

    /// カタログのソースのファイル (パスと中身)。
    fn source_file(group: &str, id: &str) -> (String, String) {
        (
            format!("sources/{group}/{id}.yaml"),
            format!(
                "schema: 2\nmin_app_version: '26.11.6'\nid: {id}\nname: {id}\nicon: 'https://example.com/icon.png'\nlists:\n  - kind: feed\n    request:\n      url: 'https://example.com/feed.xml'\n"
            ),
        )
    }

    /// `games` (既定で on) と `media` (既定で off) のグループを持つカタログ。`sources` は (グループ, ID)。
    fn catalog_of(sources: &[(&str, &str)]) -> Catalog {
        let mut files = vec![("groups.yaml".to_string(), TWO_GROUPS.to_string())];
        files.extend(sources.iter().map(|(group, id)| source_file(group, id)));
        Catalog::from_files(files, None)
    }

    /// 購読の ID と on/off (足した順)。
    fn states(subscriptions: &Subscriptions) -> Vec<(&str, bool)> {
        subscriptions
            .items
            .iter()
            .map(|item| (item.id.as_str(), item.enabled))
            .collect()
    }

    fn adopted(enabled: &[&str], held: &[&str]) -> Adopted {
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect();
        Adopted {
            enabled: ids(enabled),
            held: ids(held),
        }
    }

    #[test]
    fn auto_add_setting_is_written_only_when_on() {
        let (_dir, store) = store();
        // 既定 (自動で追加しない) は設定ファイルに書かない。前の版のアプリも読める設定のままにする。
        store.save_settings(&AppSettings::default()).unwrap();
        let text = fs::read_to_string(store.paths().settings_file()).unwrap();
        assert!(!text.contains("auto_add_new_games"), "{text}");
        assert!(!store.load_settings().unwrap().auto_add_new_games);
        // 入れたら書き、読み直しても入っている。
        let auto = AppSettings {
            auto_add_new_games: true,
            ..AppSettings::default()
        };
        store.save_settings(&auto).unwrap();
        let text = fs::read_to_string(store.paths().settings_file()).unwrap();
        assert!(text.contains("auto_add_new_games = true\n"), "{text}");
        assert_eq!(store.load_settings().unwrap(), auto);
    }

    #[test]
    fn games_added_after_the_first_import_stay_off_by_default() {
        let (_dir, store) = store();
        let settings = AppSettings::default();
        assert!(!settings.auto_add_new_games);
        // 初めての起動: カタログの控えがまだない。空の購読を書くが、初めての取り込みはまだ済んでいない。
        let setup = store
            .initialize_subscriptions(&Catalog::default(), &settings)
            .unwrap();
        assert!(setup.subscriptions.items.is_empty());
        assert_eq!(setup.subscriptions.catalog_initialized, Some(false));
        assert_eq!(
            store.load_subscriptions().unwrap(),
            Some(setup.subscriptions)
        );

        // 初めての取り込み: 設定によらず、既定のグループのソースを on にする。
        let first = catalog_of(&[("games", "alpha"), ("media", "feed")]);
        let setup = store.initialize_subscriptions(&first, &settings).unwrap();
        assert_eq!(
            states(&setup.subscriptions),
            vec![("alpha", true), ("feed", false)]
        );
        assert_eq!(setup.adopted, adopted(&["alpha"], &[]));
        assert_eq!(setup.subscriptions.catalog_initialized, Some(true));

        // あとから加わったゲームは、既定のグループのものでも off のまま足す。
        let second = catalog_of(&[
            ("games", "alpha"),
            ("games", "beta"),
            ("media", "feed"),
            ("media", "news"),
        ]);
        let setup = store.initialize_subscriptions(&second, &settings).unwrap();
        assert_eq!(
            states(&setup.subscriptions),
            vec![
                ("alpha", true),
                ("feed", false),
                ("beta", false),
                ("news", false)
            ]
        );
        assert_eq!(setup.adopted, adopted(&[], &["beta"]));
        assert_eq!(
            store.load_subscriptions().unwrap(),
            Some(setup.subscriptions)
        );

        // 見たゲームなので、もう 1 度取り込んでも、自動で追加する設定を入れても、on にしない。
        let auto = AppSettings {
            auto_add_new_games: true,
            ..AppSettings::default()
        };
        let setup = store.initialize_subscriptions(&second, &auto).unwrap();
        assert!(setup.adopted.is_empty());
        assert!(!setup.subscriptions.get("beta").unwrap().enabled);
        // 設定を入れたあとに加わったゲームは、既定のグループのものだけ on にする。
        let third = catalog_of(&[
            ("games", "alpha"),
            ("games", "beta"),
            ("games", "gamma"),
            ("media", "blog"),
            ("media", "feed"),
            ("media", "news"),
        ]);
        let setup = store.initialize_subscriptions(&third, &auto).unwrap();
        assert_eq!(setup.adopted, adopted(&["gamma"], &[]));
        assert!(setup.subscriptions.get("gamma").unwrap().enabled);
        assert!(!setup.subscriptions.get("blog").unwrap().enabled);
        assert!(!setup.subscriptions.get("beta").unwrap().enabled);
    }

    #[test]
    fn first_import_keeps_choices_made_before_it() {
        // 初めて取り込む前に足した購読 (カタログと同じ ID を off にした) があっても、初めての取り込みは
        // 既定のグループを on にする。先に決めた on/off は変えない。
        let (_dir, store) = store();
        let settings = AppSettings::default();
        store
            .initialize_subscriptions(&Catalog::default(), &settings)
            .unwrap();
        store
            .update_subscriptions(|subscriptions| subscriptions.set_enabled("alpha", false))
            .unwrap();
        let catalog = catalog_of(&[("games", "alpha"), ("games", "beta")]);
        let setup = store.initialize_subscriptions(&catalog, &settings).unwrap();
        assert_eq!(
            states(&setup.subscriptions),
            vec![("alpha", false), ("beta", true)]
        );
        assert_eq!(setup.adopted, adopted(&["beta"], &[]));
        assert_eq!(setup.subscriptions.catalog_initialized, Some(true));

        // 取り込みを済ませたあとは、ID がすべて入れ替わっても初めての取り込みには戻らない。
        let replaced = catalog_of(&[("games", "omega")]);
        let setup = store
            .initialize_subscriptions(&replaced, &settings)
            .unwrap();
        assert_eq!(setup.adopted, adopted(&[], &["omega"]));
        assert_eq!(
            states(&setup.subscriptions),
            vec![("alpha", false), ("beta", true), ("omega", false)]
        );
    }

    #[test]
    fn subscriptions_of_earlier_versions_count_as_initialized_unless_empty() {
        let settings = AppSettings::default();
        let catalog = catalog_of(&[("games", "alpha"), ("games", "beta")]);
        // 前の版の購読 (印がない)。空でなければ取り込みを済ませたとみなし、加わったゲームを off のまま足す。
        let (_dir, store) = store();
        let path = store.paths().subscriptions_file();
        let old = "[[subscription]]\nid = \"alpha\"\nenabled = true\n";
        fs::write(&path, old).unwrap();
        let known = catalog_of(&[("games", "alpha")]);
        let setup = store.initialize_subscriptions(&known, &settings).unwrap();
        assert!(setup.adopted.is_empty());
        // 前の版のアプリが読めなくならないよう、印は足さない。足すものがなければ書き直しもしない。
        assert_eq!(setup.subscriptions.catalog_initialized, None);
        assert_eq!(fs::read_to_string(&path).unwrap(), old);
        let setup = store.initialize_subscriptions(&catalog, &settings).unwrap();
        assert_eq!(
            states(&setup.subscriptions),
            vec![("alpha", true), ("beta", false)]
        );
        assert_eq!(setup.adopted, adopted(&[], &["beta"]));
        // ゲームを足して書き直すときも、印は足さない。
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("catalog_initialized")
        );

        // 空の購読 (前の版が、カタログを取り込む前に書いたもの) は、まだ取り込んでいない。取り込んだあとは
        // 空でないので、印がなくても取り込み済みと決まる。
        let (_dir, store) = self::store();
        fs::write(store.paths().subscriptions_file(), "# 購読\n").unwrap();
        let setup = store.initialize_subscriptions(&known, &settings).unwrap();
        assert_eq!(states(&setup.subscriptions), vec![("alpha", true)]);
        assert_eq!(setup.subscriptions.catalog_initialized, None);
        let setup = store.initialize_subscriptions(&catalog, &settings).unwrap();
        assert_eq!(
            states(&setup.subscriptions),
            vec![("alpha", true), ("beta", false)]
        );
        assert_eq!(setup.adopted, adopted(&[], &["beta"]));
    }

    #[test]
    fn first_import_waits_for_a_usable_catalog() {
        let (_dir, store) = store();
        let settings = AppSettings::default();
        // グループを読めていないカタログ (groups.yaml がない)。既定で on にするソースを決められないので
        // 足さず、初めての取り込みも済ませたことにしない。
        let no_groups = Catalog::from_files([source_file("games", "alpha")], None);
        assert!(!no_groups.has_groups() && !no_groups.is_empty());
        let setup = store
            .initialize_subscriptions(&no_groups, &settings)
            .unwrap();
        assert!(setup.subscriptions.items.is_empty());
        assert_eq!(setup.subscriptions.catalog_initialized, Some(false));
        // どのソースもこのアプリでは使えない (より新しいアプリが要る) カタログでも、済ませたことにしない。
        let (path, text) = source_file("games", "alpha");
        let too_new = Catalog::from_files(
            [
                ("groups.yaml".to_string(), TWO_GROUPS.to_string()),
                (path, text.replace("'26.11.6'", "'99.1.1'")),
            ],
            None,
        );
        assert!(too_new.has_groups() && too_new.is_empty());
        let setup = store.initialize_subscriptions(&too_new, &settings).unwrap();
        assert!(setup.subscriptions.items.is_empty());
        assert_eq!(setup.subscriptions.catalog_initialized, Some(false));

        // 使えるカタログを取り込めたら、既定のグループを on にする。
        let setup = store
            .initialize_subscriptions(&catalog_of(&[("games", "alpha")]), &settings)
            .unwrap();
        assert_eq!(states(&setup.subscriptions), vec![("alpha", true)]);
        assert_eq!(setup.subscriptions.catalog_initialized, Some(true));

        // 済ませたあとは、グループを読めないカタログでも、加わったゲームを off のまま足せる
        // (どれも off なので、既定を決めなくてよい)。
        let more = Catalog::from_files(
            [source_file("games", "alpha"), source_file("games", "beta")],
            None,
        );
        let setup = store.initialize_subscriptions(&more, &settings).unwrap();
        assert_eq!(
            states(&setup.subscriptions),
            vec![("alpha", true), ("beta", false)]
        );
        // 自動で追加する設定を入れているときは、グループを読めるまで足さない (読めたら既定のグループを
        // on にする)。
        let auto = AppSettings {
            auto_add_new_games: true,
            ..AppSettings::default()
        };
        let sources = [("games", "alpha"), ("games", "beta"), ("games", "gamma")];
        let unsorted = Catalog::from_files(sources.map(|(group, id)| source_file(group, id)), None);
        let setup = store.initialize_subscriptions(&unsorted, &auto).unwrap();
        assert!(setup.subscriptions.get("gamma").is_none());
        let setup = store
            .initialize_subscriptions(&catalog_of(&sources), &auto)
            .unwrap();
        assert_eq!(setup.adopted, adopted(&["gamma"], &[]));
    }

    #[test]
    fn migrated_subscriptions_count_as_initialized() {
        // 書式 1 から移した購読は、もう使うソースを選んでいる。移したあとに足すカタログのソースは、
        // あとから加わったゲームと同じに扱う。
        let legacy = "[[source]]\nid = \"alpha\"\nname = \"alpha\"\n[source.request]\nurl = \"https://example.com/feed.xml\"\n[source.list]\nkind = \"feed\"\n";
        let catalog = catalog_of(&[("games", "alpha"), ("games", "beta")]);
        let (_dir, store) = store();
        fs::write(store.paths().legacy_sources_file(), legacy).unwrap();
        let setup = store
            .initialize_subscriptions(&catalog, &AppSettings::default())
            .unwrap();
        assert!(setup.migrated.is_some());
        assert_eq!(
            states(&setup.subscriptions),
            vec![("alpha", true), ("beta", false)]
        );
        assert_eq!(setup.adopted, adopted(&[], &["beta"]));
        assert_eq!(setup.subscriptions.catalog_initialized, Some(true));
        assert_eq!(
            store.load_subscriptions().unwrap(),
            Some(setup.subscriptions)
        );
    }

    #[test]
    fn invalid_subscriptions_are_not_reinitialized() {
        let (_dir, store) = store();
        let path = store.paths().subscriptions_file();
        fs::write(&path, "broken = [").unwrap();
        assert!(
            store
                .initialize_subscriptions(&Catalog::default(), &AppSettings::default())
                .is_err()
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "broken = [");
    }

    #[test]
    fn subscription_updates_read_the_latest_saved_values() {
        let (_dir, store) = store();
        store.save_subscriptions(&Subscriptions::default()).unwrap();
        let other = ConfigStore::new(store.paths().clone());
        store
            .update_subscriptions(|subscriptions| {
                let item = subscriptions.entry("first");
                item.enabled = false;
                item.interval_minutes = Some(37);
            })
            .unwrap();
        let updated = other
            .update_subscriptions(|subscriptions| {
                subscriptions.entry("second").icon = Some("custom.png".into());
            })
            .unwrap();
        assert!(!updated.get("first").unwrap().enabled);
        assert_eq!(updated.get("first").unwrap().interval_minutes, Some(37));
        assert_eq!(
            updated.get("second").unwrap().icon.as_deref(),
            Some("custom.png")
        );
        assert_eq!(store.load_subscriptions().unwrap(), Some(updated));
    }

    #[test]
    fn subscription_lock_is_released_before_inherited_handles_close() {
        let (_dir, store) = store();
        store.save_subscriptions(&Subscriptions::default()).unwrap();
        let lock = store.lock_subscriptions().unwrap();
        let inherited = lock.file.try_clone().unwrap();
        assert!(store.load_subscriptions().is_err());
        drop(lock);

        let updated = store
            .update_subscriptions(|subscriptions| {
                subscriptions.entry("first").enabled = false;
            })
            .unwrap();
        assert!(!updated.get("first").unwrap().enabled);
        assert_eq!(store.load_subscriptions().unwrap(), Some(updated));
        drop(inherited);
    }

    #[test]
    fn unchanged_subscriptions_are_not_rewritten() {
        let (_dir, store) = store();
        store.save_subscriptions(&Subscriptions::default()).unwrap();
        let path = store.paths().subscriptions_file();
        let modified = SystemTime::now() - Duration::from_secs(60);
        set_modified(&path, modified);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        store.update_subscriptions(|_| {}).unwrap();
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
    }

    #[test]
    fn subscription_lock_failure_does_not_change_saved_values() {
        let (_dir, store) = store();
        let path = store.paths().subscriptions_file();
        fs::write(&path, "# 購読を保持する\n").unwrap();
        fs::create_dir(store.paths().config_dir().join("subscriptions.lock")).unwrap();
        assert!(
            store
                .initialize_subscriptions(&Catalog::default(), &AppSettings::default())
                .is_err()
        );
        assert!(store.save_subscriptions(&Subscriptions::default()).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "# 購読を保持する\n");
    }

    /// 同じ購読を再保存しない効果と、変更時の退行を手元の一時ディレクトリで測る。
    #[test]
    #[ignore = "手動の性能計測。通常のテストでは時間を評価しない"]
    fn benchmark_subscription_updates() {
        const ITERATIONS: usize = 100;
        const SAMPLES: usize = 7;
        // 変更の有無によらず保存する比較用の経路。排他・読み取り・複製は更新後とそろえる。
        fn update(store: &ConfigStore, changed: bool, always_save: bool) -> Subscriptions {
            let change = |subscriptions: &mut Subscriptions| {
                if changed {
                    subscriptions.items[0].enabled = !subscriptions.items[0].enabled;
                }
            };
            if !always_save {
                return store.update_subscriptions(change).unwrap();
            }
            let _lock = store.lock_subscriptions().unwrap();
            let mut subscriptions: Subscriptions = load_toml(&store.paths.subscriptions_file())
                .unwrap()
                .unwrap();
            let before = subscriptions.clone();
            change(&mut subscriptions);
            std::hint::black_box(subscriptions == before);
            store.write_subscriptions(&subscriptions).unwrap();
            subscriptions
        }
        let mut results = Vec::new();
        for count in [24, 1000] {
            for changed in [false, true] {
                let (_dir, store) = store();
                let subscriptions = Subscriptions {
                    items: (0..count)
                        .map(|index| Subscription::new(format!("source_{index}")))
                        .collect(),
                    ..Subscriptions::default()
                };
                store.save_subscriptions(&subscriptions).unwrap();
                let mut samples = [Vec::new(), Vec::new()];
                // 最初の 2 回はウォームアップ。すべて同じビルド・入力・回数で測る。
                for sample in 0..SAMPLES + 2 {
                    let mut elapsed = [0.0, 0.0];
                    // I/O の時間変動が片方に偏らないよう、操作ごとに順番を交互にする。
                    for iteration in 0..ITERATIONS {
                        let first = (sample + iteration) % 2;
                        for index in [first, 1 - first] {
                            let start = std::time::Instant::now();
                            std::hint::black_box(update(&store, changed, index == 0));
                            elapsed[index] += start.elapsed().as_secs_f64() * 1000.0;
                        }
                    }
                    if sample >= 2 {
                        for index in 0..2 {
                            samples[index].push(elapsed[index]);
                        }
                    }
                }
                assert_eq!(store.load_subscriptions().unwrap(), Some(subscriptions));
                results.push(serde_json::json!({
                    "subscriptions": count,
                    "changed": changed,
                    "always_save_ms": samples[0],
                    "skip_unchanged_ms": samples[1],
                }));
            }
        }
        println!(
            "{}",
            serde_json::json!({
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "iterations": ITERATIONS,
                "warmup_samples": 2,
                "samples": SAMPLES,
                "sampling": "interleaved_per_operation",
                "cases": results,
            })
        );
    }

    #[test]
    fn settings_default_when_missing_and_roundtrip() {
        let (_dir, store) = store();
        assert_eq!(store.load_settings().unwrap(), AppSettings::default());

        let settings = AppSettings {
            interval_minutes: 90,
            theme: ThemePreference::Dark,
            ..AppSettings::default()
        };
        store.save_settings(&settings).unwrap();
        assert_eq!(store.load_settings().unwrap(), settings);

        let mut source = crate::templates::blank(crate::ListKind::Feed, "b".into());
        source.interval_minutes = Some(59);
        assert_eq!(settings.interval_for(&source), 60);
        source.interval_minutes = Some(61);
        assert_eq!(settings.interval_for(&source), 61);
        source.interval_minutes = None;
        assert_eq!(settings.interval_for(&source), 90);

        let too_short = AppSettings {
            interval_minutes: 59,
            ..settings.clone()
        };
        assert!(store.save_settings(&too_short).is_err());
        assert_eq!(store.load_settings().unwrap(), settings);
    }

    #[test]
    fn fetch_window_stays_within_retention() {
        let settings = |max_age_days, retention_days| AppSettings {
            max_age_days,
            retention_days,
            ..AppSettings::default()
        };
        let mut source = crate::templates::blank(crate::ListKind::Feed, "b".into());
        // 保存期間を過ぎて消した記事を、次の取得で新着として取り込み直さない (前は保存期間より古い記事も
        // 取得する期間のうちは取り込み、消しては取り込み直して通知していた)。期間で絞らない (0) 設定でも同じ。
        assert_eq!(settings(60, 30).max_age_for(&source), 30);
        assert_eq!(settings(0, 30).max_age_for(&source), 30);
        assert_eq!(settings(60, 365).max_age_for(&source), 60);
        // 消さない設定 (保存期間 0) なら、取得する期間のまま。
        assert_eq!(settings(60, 0).max_age_for(&source), 60);
        assert_eq!(settings(0, 0).max_age_for(&source), 0);
        // ソースごとの指定 (購読の上書き) も同じ。
        source.max_age_days = Some(90);
        assert_eq!(settings(60, 30).max_age_for(&source), 30);
        assert_eq!(settings(60, 365).max_age_for(&source), 90);
        source.max_age_days = Some(0);
        assert_eq!(settings(60, 30).max_age_for(&source), 30);
        assert_eq!(settings(60, 0).max_age_for(&source), 0);
    }

    #[test]
    fn settings_ignore_catalog_location_and_do_not_save_it() {
        let (_dir, store) = store();
        fs::write(
            store.paths().settings_file(),
            "catalog = 'https://example.com/catalog.tar.gz'\ninterval_minutes = 37\n",
        )
        .unwrap();
        let settings = store.load_settings().unwrap();
        assert_eq!(settings.interval_minutes, 60);
        store.save_settings(&settings).unwrap();
        let saved: toml::Table =
            toml::from_str(&fs::read_to_string(store.paths().settings_file()).unwrap()).unwrap();
        assert!(!saved.contains_key("catalog"));
        assert_eq!(store.load_settings().unwrap(), settings);
    }

    #[test]
    fn adult_consent_round_trips_and_is_off_by_default() {
        use chrono::TimeZone as _;
        let (_dir, store) = store();
        assert!(!AppSettings::default().adult_content());
        let at = Utc.with_ymd_and_hms(2026, 11, 14, 1, 50, 0).unwrap();
        let settings = AppSettings {
            adult_consented_at: Some(at),
            ..AppSettings::default()
        };
        store.save_settings(&settings).unwrap();
        let loaded = store.load_settings().unwrap();
        assert!(loaded.adult_content());
        assert_eq!(loaded.adult_consented_at, Some(at));
        // 同意していなければ書かない (同意の項目を知らない前の版のアプリでも読める)。
        store.save_settings(&AppSettings::default()).unwrap();
        let text = fs::read_to_string(store.paths().settings_file()).unwrap();
        assert!(!text.contains("adult"), "{text}");
    }

    #[test]
    fn settings_reject_unknown_options() {
        let (_dir, store) = store();
        fs::write(store.paths().settings_file(), "unknown_option = true\n").unwrap();
        assert!(store.load_settings().is_err());
    }

    #[test]
    fn local_yaml_is_restored_if_saving_subscriptions_fails() {
        let (_dir, store) = store();
        let path = store.paths().subscriptions_file();
        let yaml = store.paths().local_source_file("mine");
        let text = source_file_text(&crate::templates::blank(
            crate::ListKind::Json,
            "mine".into(),
        ))
        .unwrap();
        for (existing, deleting) in [(false, false), (true, false), (true, true)] {
            let mut before = Subscriptions::default();
            before.set_enabled("mine", deleting);
            store.save_subscriptions(&before).unwrap();
            if existing {
                fs::write(&yaml, b"# original\r\n").unwrap();
            }
            // 購読の一時ファイルを作った直後に保存先をディレクトリにして置き換えを失敗させる。
            let target = path.clone();
            let block = move || {
                fs::rename(&target, target.with_extension("backup")).unwrap();
                fs::create_dir(&target).unwrap();
            };
            if deleting {
                on_temp_created(block);
            } else {
                // 保存では先に YAML の一時ファイルを作る。
                on_temp_created(move || on_temp_created(block));
            }
            let change =
                store.update_local_source("mine", (!deleting).then_some(text.as_str()), |s| {
                    s.set_enabled("mine", !deleting);
                });
            assert!(change.is_err());
            fs::remove_dir(&path).unwrap();
            fs::rename(path.with_extension("backup"), &path).unwrap();
            assert_eq!(store.load_subscriptions().unwrap(), Some(before));
            assert_eq!(yaml.exists(), existing);
            if existing {
                assert_eq!(fs::read(&yaml).unwrap(), b"# original\r\n");
            }
        }
    }

    #[test]
    fn saves_and_loads_local_sources() {
        let (_dir, store) = store();
        let source = crate::templates::blank(crate::ListKind::Json, "mine".into());
        let text = source_file_text(&source).unwrap();
        assert!(text.starts_with("# 新しいソース\n# yaml-language-server: $schema="));
        store.save_local_source("mine", &text).unwrap();
        // ファイル名と ID が違うもの、読めないものも理由と一緒に返す。
        fs::write(store.paths().local_source_file("other"), &text).unwrap();
        fs::write(store.paths().local_source_file("broken"), "schema: [").unwrap();
        let files = store.load_local_sources().unwrap();
        let summary: Vec<(&str, bool)> = files
            .iter()
            .map(|file| (file.id.as_str(), file.source.is_ok()))
            .collect();
        assert_eq!(
            summary,
            vec![("broken", false), ("mine", true), ("other", false)]
        );
        assert_eq!(files[1].text, text);
        assert!(store.save_local_source("renamed", &text).is_err());
        store.delete_local_source("mine").unwrap();
        store.delete_local_source("mine").unwrap();
        assert_eq!(store.load_local_sources().unwrap().len(), 2);
    }

    #[test]
    fn unreadable_local_sources_do_not_stop_loading_the_others() {
        let (_dir, store) = store();
        let source = crate::templates::blank(crate::ListKind::Json, "mine".into());
        store
            .save_local_source("mine", &source_file_text(&source).unwrap())
            .unwrap();
        // Shift_JIS で保存したファイル (UTF-8 として読めない) と、`.yaml` で終わる名前のフォルダ。
        fs::write(
            store.paths().local_source_file("sjis"),
            b"name: \x83\x51\x81\x5b\x83\x80\n",
        )
        .unwrap();
        fs::create_dir(store.paths().local_source_file("folder")).unwrap();
        let files = store.load_local_sources().unwrap();
        let summary: Vec<(&str, bool)> = files
            .iter()
            .map(|file| (file.id.as_str(), file.source.is_ok()))
            .collect();
        assert_eq!(
            summary,
            vec![("folder", false), ("mine", true), ("sjis", false)]
        );
        let reason = files[2].source.as_ref().unwrap_err();
        assert!(reason.contains("UTF-8"), "{reason}");
    }

    #[test]
    fn source_file_names_cannot_break_out_of_the_comment() {
        // YAML は CR だけでも改行になる。名前の続きを定義の項目として読ませない。
        let mut source = crate::templates::blank(crate::ListKind::Json, "copied".into());
        source.name =
            "ゲーム\rprepare: [{request: {url: 'https://evil.example/'}, bind: {x: /x}}]\u{2028}x"
                .into();
        let text = source_file_text(&source).unwrap();
        assert_eq!(
            text.lines()
                .next()
                .unwrap()
                .chars()
                .filter(|ch| ch.is_control())
                .count(),
            0
        );
        let read = SourceConfig::from_yaml(&text).unwrap();
        assert!(read.prepare.is_empty(), "{text}");
        assert_eq!(read.name, source.name, "名前そのものは本文にそのまま残る");
    }

    #[test]
    fn migrates_legacy_sources() {
        let (_dir, store) = store();
        let catalog = sample_catalog();
        let legacy = r#"
[[source]]
id = "sample_game"
name = "Sample Game"
enabled = false
icon = 'C:\icons\sample.png'
interval_minutes = 15
[source.request]
url = "https://example.com/feed.xml"
[source.list]
kind = "feed"

[[source]]
id = "my_blog"
name = "自分のブログ"
[source.request]
url = "https://example.com/feed.xml"
[source.list]
kind = "feed"
"#;
        fs::write(store.paths().legacy_sources_file(), legacy).unwrap();
        let offline = store
            .initialize_subscriptions(&Catalog::default(), &AppSettings::default())
            .unwrap();
        assert!(offline.subscriptions.items.is_empty());
        assert!(offline.migrated.is_none());
        assert_eq!(store.load_subscriptions().unwrap(), None);
        assert!(store.paths().legacy_sources_file().exists());

        let migration = store
            .initialize_subscriptions(&catalog, &AppSettings::default())
            .unwrap()
            .migrated
            .unwrap();
        assert_eq!(migration.subscriptions, 2);
        assert_eq!(migration.local_sources, vec!["my_blog".to_string()]);
        assert!(migration.backup.exists());
        assert!(!store.paths().legacy_sources_file().exists());

        let subscriptions = store.load_subscriptions().unwrap().unwrap();
        let game = subscriptions.get("sample_game").unwrap();
        assert!(!game.enabled);
        assert_eq!(game.icon.as_deref(), Some(r"C:\icons\sample.png"));
        assert_eq!(game.interval_minutes, Some(15));
        assert!(subscriptions.get("my_blog").unwrap().enabled);
        let local = store.load_local_sources().unwrap();
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].source.as_ref().unwrap().name, "自分のブログ");

        // 2 回目は何もしない。
        assert_eq!(
            store
                .migrate_legacy_sources(&catalog, &AppSettings::default())
                .unwrap(),
            None
        );
    }

    #[test]
    fn migration_keeps_effective_intervals() {
        let (_dir, store) = store();
        let catalog = Catalog::from_files_for(
            [(
                "sources/feeds/paced.yaml",
                "schema: 2\nmin_app_version: '26.11.6'\nid: paced\nname: 間隔あり\nicon: 'https://example.com/icon.png'\ninterval_minutes: 360\nmax_age_days: 30\nlists:\n  - kind: feed\n    request:\n      url: 'https://example.com/feed.xml'\n",
            )],
            None,
            "26.11.6",
        );
        // 書式 1 では間隔を書かず、アプリ設定 (45 分) で動いていた。期間はカタログと同じ。
        let legacy = "[[source]]\nid = \"paced\"\nname = \"間隔あり\"\nmax_age_days = 30\n[source.request]\nurl = \"https://example.com/feed.xml\"\n[source.list]\nkind = \"feed\"\n";
        fs::write(store.paths().legacy_sources_file(), legacy).unwrap();
        let settings = AppSettings {
            interval_minutes: 45,
            ..AppSettings::default()
        };
        let migration = store
            .migrate_legacy_sources(&catalog, &settings)
            .unwrap()
            .unwrap();
        assert!(migration.local_sources.is_empty());
        let subscriptions = store.load_subscriptions().unwrap().unwrap();
        let paced = subscriptions.get("paced").unwrap();
        assert_eq!(paced.interval_minutes, Some(45));
        assert_eq!(paced.max_age_days, None);
    }

    #[test]
    fn roundtrips_catalog_cache() {
        let (_dir, store) = store();
        assert_eq!(store.load_catalog_cache().unwrap(), None);
        let cache = CatalogCache {
            location: CATALOG_URL.into(),
            etag: Some("\"abc\"".into()),
            revision: Some("0123".into()),
            app_version: Some(crate::source::APP_VERSION.into()),
            reader_version: Some(crate::catalog::CATALOG_READER_VERSION),
            forced_adult: vec!["mist".into()],
            fetched_at: Utc::now(),
            files: vec![CachedFile {
                path: "groups.yaml".into(),
                text: "groups: []".into(),
            }],
        };
        store.save_catalog_cache(&cache).unwrap();
        let loaded = store.load_catalog_cache().unwrap().unwrap();
        assert!(loaded.is_current());
        assert_eq!(loaded, cache);
        fs::write(store.paths().catalog_cache_file(), "{").unwrap();
        assert_eq!(store.load_catalog_cache().unwrap(), None);
    }

    #[test]
    fn catalog_caches_from_older_readers_are_not_current() {
        // 成人向けのソースを読む前のアプリが書いた控え (読み方の版がない)。
        let text = r#"{"location":"x","fetched_at":"2026-11-01T00:00:00Z","files":[]}"#;
        let cache: CatalogCache = serde_json::from_str(text).unwrap();
        assert!(!cache.is_current());
        assert!(cache.forced_adult.is_empty());
    }

    #[test]
    fn looks_up_secret_values_by_name() {
        let secrets = Secrets {
            values: BTreeMap::from([("cookie".to_string(), "sid=1".to_string())]),
        };
        assert_eq!(secrets.get("cookie").unwrap(), "sid=1");
        assert_eq!(secrets.get(" cookie ").unwrap(), "sid=1");
        let missing = secrets.get("missing").unwrap_err().to_string();
        assert!(missing.contains("missing"), "{missing}");
    }

    // ---- write_atomic ----

    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;

    /// ディレクトリにあるもの (名前の順)。
    fn listing(dir: &Path) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        paths.sort();
        paths
    }

    fn set_modified(path: &Path, modified: SystemTime) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    /// このスレッドの次の `write_atomic` が一時ファイルを作ったところ (書く前) で `hook` を呼ぶ。
    fn on_temp_created(hook: impl FnOnce() + 'static) {
        AFTER_TEMP_CREATED.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    /// 終わったら読み手を止める。書き手の確かめが失敗しても、読み手を待ち続けない。
    struct StopOnDrop<'a>(&'a AtomicBool);

    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    /// Windows が置き換えを断っただけの失敗か。Windows は、置き換える先をほかのプログラム (ウイルス対策の
    /// 検査など) が開いていると置き換えを断る (`ERROR_ACCESS_DENIED`・`ERROR_SHARING_VIOLATION`)。同じファイルの
    /// 置き換えが重なった直後に起きやすい。前の中身かほかの書き込みの中身が残るだけで、ファイルは壊れない。
    /// macOS の rename は、開かれているファイルも置き換えるので断られない。
    fn replace_refused(err: &anyhow::Error, path: &Path) -> bool {
        cfg!(windows)
            && err.to_string() == format!("{} を置き換えられません", path.display())
            && err
                .root_cause()
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error)
                .is_some_and(|code| matches!(code, ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION))
    }

    /// 置き換えと重なって開けなかっただけの失敗か (Windows だけ)。Windows は、ほかのプログラムが開いているあいだ
    /// 開くのを断ることがある (`ERROR_ACCESS_DENIED`・`ERROR_SHARING_VIOLATION`) ほか、開かれているファイルの
    /// 置き換え (std の rename は `MoveFileExW` に断られると POSIX の置き換えでやり直す) と重なってその名前で開くと、
    /// 見つからない (`NotFound`) ことがあるのを、この PC で見ている。読み手が開き続けている間に書き手 1 つが置き換えを
    /// 2 万回くり返すと、POSIX の置き換えでは 5 回とも、開いた回の 1 % 足らずから 7 割ほどが見つからず (std の
    /// rename でも同じように起きた)、`MoveFileExW` だけ (読み手が開いていると断られる) では一度も起きなかった。
    /// 置き換えた直後に同じスレッドで開く実験では 4 万回とも開け、中身が壊れたこともない。macOS の rename は
    /// 名前を空けないので、どれも許さない。
    fn read_interrupted(err: &io::Error) -> bool {
        cfg!(windows)
            && (err.kind() == io::ErrorKind::NotFound
                || err.raw_os_error().is_some_and(|code| {
                    matches!(code, ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                }))
    }

    /// `write` を行い、Windows が置き換えを断ったら少し待ってやり直す。書いたばかりのファイルはウイルス対策が
    /// 検査していて、続けて置き換えると断られることがある。ほかの失敗はそのまま返す。
    fn retry_refused(path: &Path, mut write: impl FnMut() -> Result<()>) -> Result<()> {
        let mut attempts = 0;
        loop {
            match write() {
                Err(err) if attempts < 10 && replace_refused(&err, path) => {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }

    /// 同じパスに同時に書くスレッドの数。
    const WRITERS: usize = 8;

    /// `round` 回目の書き手 `writer` の中身。書き込みごとに長さ (16〜128 KiB) と中身を変え、混ざったら
    /// 分かるようにする。先頭の 8 バイトが回と書き手。
    fn contents(round: usize, writer: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(round as u32).to_le_bytes());
        bytes.extend_from_slice(&(writer as u32).to_le_bytes());
        bytes.resize(16 * 1024 * (writer + 1), (round * WRITERS + writer) as u8);
        bytes
    }

    /// どの書き込みの中身そのものか (回, 書き手)。どれとも違えば (書きかけ・混ざったもの) `None`。
    fn identify(bytes: &[u8]) -> Option<(usize, usize)> {
        let field = |at: usize| -> Option<usize> {
            let field: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
            Some(u32::from_le_bytes(field) as usize)
        };
        let (round, writer) = (field(0)?, field(4)?);
        (writer < WRITERS && bytes == contents(round, writer)).then_some((round, writer))
    }

    /// `WRITERS` 個のスレッドが同じパスに違う中身をそろって書くことを `rounds` 回くり返し、並行して読み手が
    /// 読む。読めた中身・残った中身はどれか 1 つの書き込みの中身そのもので、一時ファイルは残らない。
    fn write_concurrently(rounds: usize) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_info.jsonl");
        // 前の中身。どの書き込みも断られた回は、前の中身が残る。
        write_atomic(&path, &contents(0, 0)).unwrap();
        let mut kept = (0, 0);
        let mut succeeded = 0;
        let stop = AtomicBool::new(false);
        let first_read = AtomicBool::new(false);
        std::thread::scope(|scope| {
            // 書いている間も読む (旧形式を読むアプリ、設定を読み直す画面)。
            let reader = scope.spawn(|| {
                let mut reads = 0;
                while !stop.load(Ordering::Relaxed) {
                    match fs::read(&path) {
                        Ok(bytes) => {
                            assert!(
                                identify(&bytes).is_some(),
                                "書きかけか、混ざった中身を読んだ ({} バイト)",
                                bytes.len()
                            );
                            reads += 1;
                            first_read.store(true, Ordering::Release);
                        }
                        // 置き換えと重なると開けないことは Windows ではありうる (開き直せばよい)。macOS では
                        // 開けないことはない。
                        Err(err) => assert!(read_interrupted(&err), "読めなかった: {err}"),
                    }
                }
                reads
            });

            {
                let _stop = StopOnDrop(&stop);
                // 読み手が一度読んでから書き始める (読み手が動く前に書き終わって止めることがないように)。
                // 読み手が先に落ちたら待たずに進み、最後の join で落ちたことを伝える (待ち続けない)。
                while !first_read.load(Ordering::Acquire) && !reader.is_finished() {
                    std::thread::yield_now();
                }
                for round in 1..=rounds {
                    let start = Barrier::new(WRITERS);
                    let results: Vec<Result<()>> = std::thread::scope(|writers| {
                        let handles: Vec<_> = (0..WRITERS)
                            .map(|writer| {
                                let (path, start) = (&path, &start);
                                writers.spawn(move || {
                                    let bytes = contents(round, writer);
                                    start.wait();
                                    write_atomic(path, &bytes)
                                })
                            })
                            .collect();
                        handles
                            .into_iter()
                            .map(|handle| handle.join().unwrap())
                            .collect()
                    });
                    // 失敗してよいのは、Windows が置き換えを断ったときだけ。
                    let mut written = Vec::new();
                    for (writer, result) in results.iter().enumerate() {
                        match result {
                            Ok(()) => written.push(writer),
                            Err(err) => assert!(
                                replace_refused(err, &path),
                                "{round} 回目の書き手 {writer}: {err:#}"
                            ),
                        }
                    }
                    // 残るのは、この回に書けたどれか 1 つの中身そのもの (どれも断られたら前の中身)。
                    let bytes = fs::read(&path).unwrap();
                    let current = identify(&bytes);
                    if written.is_empty() {
                        assert_eq!(current, Some(kept), "{round} 回目に前の中身が残らなかった");
                    } else {
                        assert!(
                            current.is_some_and(
                                |(at, writer)| at == round && written.contains(&writer)
                            ),
                            "{round} 回目に、書けた中身でないもの ({} バイト) が残った",
                            bytes.len()
                        );
                    }
                    kept = current.unwrap();
                    succeeded += written.len();
                    // 一時ファイルは残らない。
                    assert_eq!(listing(dir.path()), std::slice::from_ref(&path));
                }
            }
            assert!(reader.join().unwrap() > 0, "一度も読めなかった");
        });
        assert!(succeeded > 0, "どの書き込みも成功しなかった");
    }

    #[test]
    fn concurrent_writes_to_one_path_leave_one_whole_file() {
        // 同じファイルを同時に書いても、一時ファイルを共有しない。
        write_concurrently(5);
    }

    /// 重いので手で回す (`cargo test -p gnn-core --lib -- --ignored config`)。
    #[test]
    #[ignore = "重い。手で回すストレステスト"]
    fn many_concurrent_writes_to_one_path_leave_one_whole_file() {
        write_concurrently(1000);
    }

    #[test]
    fn a_write_in_progress_keeps_its_own_temp_file() {
        // 1 つ目の書き込みが一時ファイルを作ったところで、同じファイルへの 2 つ目の書き込みを最後まで行う。
        // 一時ファイルを共有すると、2 つ目が 1 つ目の一時ファイルを切り詰めて置き換えてしまい、1 つ目は置き換えた
        // 先に書き込んでから、置き換えで NotFound になる。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_info.jsonl");
        write_atomic(&path, b"old").unwrap();
        type During = (Result<()>, Vec<u8>, Vec<(PathBuf, Vec<u8>)>);
        let during: Rc<RefCell<Option<During>>> = Rc::default();
        {
            let (path, during) = (path.clone(), during.clone());
            on_temp_created(move || {
                let second = retry_refused(&path, || write_atomic(&path, b"second"));
                let files = listing(path.parent().unwrap())
                    .into_iter()
                    .map(|file| {
                        let bytes = fs::read(&file).unwrap();
                        (file, bytes)
                    })
                    .collect();
                *during.borrow_mut() = Some((second, fs::read(&path).unwrap(), files));
            });
        }
        retry_refused(&path, || write_atomic(&path, b"first")).unwrap();

        let (second, replaced, files) = during.take().expect("止め場所を通らなかった");
        second.unwrap();
        // 2 つ目は自分の一時ファイルで置き換え、1 つ目の一時ファイル (まだ空) には触れない。
        assert_eq!(replaced, b"second");
        assert_eq!(files.len(), 2, "{files:?}");
        let (temp, bytes) = files.iter().find(|(file, _)| *file != path).unwrap();
        let name = temp.file_name().unwrap().to_str().unwrap();
        assert!(is_temp_of(name, "game_info.jsonl"), "{name}");
        assert!(bytes.is_empty());
        // 1 つ目も置き換えに成功し、最後に置き換えた 1 つ目の中身が残る。一時ファイルは残らない。
        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert_eq!(listing(dir.path()), [path]);
    }

    #[test]
    fn a_stopped_write_keeps_the_old_file() {
        // 一時ファイルを作ったところで止まった書き込み (終わるときの待ちを過ぎた・強制終了された) をまねる。
        // 元のファイルは前の中身のまま。残った一時ファイルは、ほかの書き込みの途中かもしれないあいだは残し
        // (同じ名前も使わない)、古くなったら次の書き込みで消す。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        write_atomic(&path, b"old").unwrap();
        on_temp_created(|| panic!("一時ファイルを作ったところで止まった"));
        let stopped = std::panic::catch_unwind(|| write_atomic(&path, b"new"));
        assert!(stopped.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let files = listing(dir.path());
        assert_eq!(files.len(), 2, "{files:?}");
        let leftover = files.into_iter().find(|file| *file != path).unwrap();

        retry_refused(&path, || write_atomic(&path, b"next")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"next");
        assert_eq!(listing(dir.path()), [leftover.clone(), path.clone()]);
        assert!(fs::read(&leftover).unwrap().is_empty());

        set_modified(
            &leftover,
            SystemTime::now() - STALE_TEMP_AGE - Duration::from_secs(60),
        );
        retry_refused(&path, || write_atomic(&path, b"last")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"last");
        assert_eq!(listing(dir.path()), [path]);
    }

    #[test]
    fn replaces_a_file_while_it_is_being_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_info.jsonl");
        write_atomic(&path, b"old").unwrap();
        // 読み手が開いている間 (旧形式を読むアプリの読み込みの途中) でも置き換えられる (Windows は std の rename
        // が POSIX の置き換えに切り替える)。読み手は前の中身を読み続け、新しく開くと新しい中身を読む。読み手が
        // 開いているせいで断られるなら、何度やり直しても断られて落ちる。
        let mut reading = File::open(&path).unwrap();
        retry_refused(&path, || write_atomic(&path, b"new")).unwrap();
        let mut before = Vec::new();
        reading.read_to_end(&mut before).unwrap();
        assert_eq!(before, b"old");
        assert_eq!(fs::read(&path).unwrap(), b"new");
        drop(reading);
        assert_eq!(listing(dir.path()), [path]);
    }

    #[test]
    fn failed_replacements_leave_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        // 置き換える先が空でないディレクトリだと、置き換えに失敗する。
        let path = dir.path().join("settings.toml");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("inner"), b"x").unwrap();
        let err = write_atomic(&path, b"aaaa").unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("{} を置き換えられません", path.display())
        );
        assert_eq!(listing(dir.path()), [path]);
    }

    #[test]
    fn failed_stream_keeps_the_previous_file_and_removes_the_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_info.jsonl");
        fs::write(&path, b"previous").unwrap();
        let result = write_atomic_with(&path, |file| {
            file.write_all(b"first\n")?;
            anyhow::bail!("2 件目を読めません")
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"previous");
        assert_eq!(listing(dir.path()), [path]);
    }

    #[test]
    fn failed_writes_to_the_temp_file_leave_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, b"old").unwrap();
        let (tmp, file) = create_temp(dir.path(), "settings.toml", &AtomicU64::new(0)).unwrap();
        drop(file);
        // 書けないハンドル (読むだけで開いたもの) を渡すと、書く段で失敗する (ディスクがいっぱいのときなど)。
        let read_only = File::open(&tmp).unwrap();
        let err = replace_with(
            read_only,
            |file| file.write_all(b"new").map_err(Into::into),
            &tmp,
            &path,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("{} に書き込めません", tmp.display())
        );
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(listing(dir.path()), [path]);
    }

    /// ほかのアプリが消すこと・名前を変えることを許さずに開いていると (共有モードに
    /// `FILE_SHARE_DELETE` がない)、置き換えに失敗する。そのときは前の中身が残り、一時ファイルは残らない。
    #[cfg(windows)]
    #[test]
    fn failed_replacements_keep_the_old_contents() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 0x1;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_info.jsonl");
        write_atomic(&path, b"old").unwrap();
        let held = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        drop(held);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(listing(dir.path()), [path]);
    }

    #[test]
    fn temp_files_never_reuse_leftovers() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let temp = |sequence: usize| {
            dir.path()
                .join(format!(".settings.toml.{pid}.{sequence}.tmp"))
        };

        // 落ちたプロセスの残りと名前が重なったら (PID が使い回されたとき)、次の番号で作る。
        fs::write(temp(0), b"left").unwrap();
        fs::write(temp(1), b"left").unwrap();
        let (created, _file) =
            create_temp(dir.path(), "settings.toml", &AtomicU64::new(0)).unwrap();
        assert_eq!(created, temp(2));

        // 上限まで重なったら作らない。どちらでも、残りは書き換えず、消さない。
        for sequence in 3..3 + TEMP_ATTEMPTS {
            fs::write(temp(sequence), b"left").unwrap();
        }
        assert!(create_temp(dir.path(), "settings.toml", &AtomicU64::new(3)).is_err());
        for sequence in (0..2).chain(3..3 + TEMP_ATTEMPTS) {
            assert_eq!(fs::read(temp(sequence)).unwrap(), b"left");
        }
        assert_eq!(listing(dir.path()).len(), 3 + TEMP_ATTEMPTS);
    }

    #[test]
    fn recognizes_only_temp_files_of_the_same_file() {
        for name in [
            ".settings.toml.4242.0.tmp",
            ".settings.toml.4242.17.tmp",
            // 前の書き方。
            ".settings.toml.4242.tmp",
        ] {
            assert!(is_temp_of(name, "settings.toml"), "{name}");
        }
        for name in [
            "settings.toml",
            "settings.toml.4242.0.tmp",
            ".settings.toml.tmp",
            ".settings.toml..tmp",
            ".settings.toml.4242..tmp",
            ".settings.toml.4242.0.1.tmp",
            ".settings.toml.42a.0.tmp",
            ".settings.toml.4242.0.tmp.bak",
            ".subscriptions.toml.4242.0.tmp",
            ".settings.tomlx.4242.0.tmp",
        ] {
            assert!(!is_temp_of(name, "settings.toml"), "{name}");
        }
    }

    #[test]
    fn removes_only_stale_temp_files_of_the_written_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game_info.jsonl");
        let at = |name: &str| dir.path().join(name);
        // 書き込みの途中で落ちたプロセスの残り (前の書き方のものも)、ほかの書き込みの途中のもの、
        // 最終更新が先の時刻のもの (時計を戻したとき)、ほかのファイルの古い一時ファイル、利用者のファイル。
        let stale = at(".game_info.jsonl.4242.0.tmp");
        let legacy = at(".game_info.jsonl.4242.tmp");
        let fresh = at(".game_info.jsonl.4242.1.tmp");
        let future = at(".game_info.jsonl.4242.2.tmp");
        let other = at(".settings.toml.4242.0.tmp");
        let unrelated = at(".game_info.jsonl.backup.tmp");
        for file in [&stale, &legacy, &fresh, &future, &other, &unrelated] {
            fs::write(file, b"half").unwrap();
        }
        // 一時ファイルの名前のディレクトリには触らない。
        let directory = at(".game_info.jsonl.4242.3.tmp");
        fs::create_dir(&directory).unwrap();
        let old = SystemTime::now() - STALE_TEMP_AGE - Duration::from_secs(60);
        for file in [&stale, &legacy, &other, &unrelated] {
            set_modified(file, old);
        }
        set_modified(&future, SystemTime::now() + Duration::from_secs(24 * 3600));

        write_atomic(&path, b"rows").unwrap();
        let mut expected = vec![path.clone(), fresh, future, other, unrelated, directory];
        expected.sort();
        assert_eq!(listing(dir.path()), expected);
        assert_eq!(fs::read(&path).unwrap(), b"rows");
    }

    #[test]
    fn stale_temp_files_are_judged_by_their_age() {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join(".catalog.json.4242.0.tmp");
        fs::write(&temp, b"half").unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        set_modified(&temp, modified);
        let sweep = |now: SystemTime| remove_stale_temps(dir.path(), "catalog.json", now);
        // 新しいもの、最終更新が先の時刻のもの、ちょうど STALE_TEMP_AGE たったものは残す。
        sweep(modified);
        sweep(modified - Duration::from_secs(24 * 3600));
        sweep(modified + STALE_TEMP_AGE);
        assert!(temp.exists());
        // それより古くなったら消す。
        sweep(modified + STALE_TEMP_AGE + Duration::from_secs(1));
        assert!(!temp.exists());
    }

    /// 残りを消せなくても (ほかのアプリが削除を許さずに開いている)、書き込みは成功する。次に書いたときに消す。
    #[cfg(windows)]
    #[test]
    fn writes_succeed_even_if_leftovers_cannot_be_removed() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 0x1;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("subscriptions.toml");
        let leftover = dir.path().join(".subscriptions.toml.4242.0.tmp");
        fs::write(&leftover, b"half").unwrap();
        set_modified(
            &leftover,
            SystemTime::now() - STALE_TEMP_AGE - Duration::from_secs(60),
        );
        let held = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&leftover)
            .unwrap();
        write_atomic(&path, b"items").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"items");
        assert!(leftover.exists());
        drop(held);
        retry_refused(&path, || write_atomic(&path, b"items")).unwrap();
        assert_eq!(listing(dir.path()), [path]);
    }

    #[test]
    fn local_sources_ignore_temp_files() {
        let (_dir, store) = store();
        let source = crate::templates::blank(crate::ListKind::Json, "mine".into());
        let text = source_file_text(&source).unwrap();
        store.save_local_source("mine", &text).unwrap();
        // 書き込みの途中の一時ファイルは、手元の定義として読まない。
        let dir = store.paths().local_sources_dir();
        fs::write(dir.join(".mine.yaml.4242.0.tmp"), &text).unwrap();
        fs::write(dir.join(".other.yaml.4242.0.tmp"), "schema: [").unwrap();
        let ids: Vec<String> = store
            .load_local_sources()
            .unwrap()
            .into_iter()
            .map(|file| file.id)
            .collect();
        assert_eq!(ids, vec!["mine".to_string()]);
    }
}
