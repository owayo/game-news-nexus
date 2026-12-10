//! 手元の DB の記事から、アプリと同じ道筋でラベルを出す (読むだけ。DB は書き換えない)。
//!
//! ```text
//! cargo run -p gnn-schedule --release --example labels -- <nexus.db> --catalog <カタログのディレクトリ>
//!     [--ledger <台帳.json>] [--source <ID>] [--ids 1,2] [--limit N] [--all] [--body] [--json <出力>]
//! ```
//!
//! 読み取り (`Extractor::extract`) → 同じソースの記事の突き合わせ (`reconcile`) → 予定の表
//! (`agenda::build_items`) → ある時刻のバッジ・今日の予定・件数、という順でアプリと同じものを出す。
//! 記事ごとに 3 つの時刻で見る: 投稿の直後 (投稿日時 + 1 分)、予定の開始の 1 分後、予定の終わりの 1 時間後。
//! 予定の表は、アプリと同じく、その時刻の前後 (`agenda::LOAD_BEHIND`・`LOAD_AHEAD`) に関わる時刻の範囲が
//! 重なる行だけを読み込む (`Store::agenda`)。日時が 1 つもない行 (時を読めなかったメンテナンス) は
//! 読み込まないので、アプリと同じくバッジも出ない。
//!
//! - ソースごとの本文の地域時刻とサーバー時間はカタログから引く (`schedule.timezone`・
//!   `schedule.server_timezone`)。
//! - `--ledger` を渡すと、台帳にある `(source_id, external_id, revision)` の記事を飛ばす
//!   (人がもう判定した記事)。`--all` は台帳を無視してすべて出す。
//! - `--json` は同じ内容を機械で比べられる形で書く (直す前と後の比較に使う)。
//! - `--body` は記事の本文も出す (判定のために読む。記事を絞ってから使う)。
//! - 突き合わせはソースの記事すべてで行うので、`--source`・`--ids`・`--limit` は「出す記事」だけを絞る。
//!
//! 台帳 (`ledger.json`) の読むところ:
//!
//! ```json
//! { "judged": [{ "source_id": "x", "external_id": "123", "revision": 3 }] }
//! ```

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use gnn_core::agenda::{
    self, Agenda, AgendaItem, Day, Days, Resolution, SourceSchedule, build_items,
};
use gnn_core::catalog::{Catalog, read_dir};
use gnn_core::schedule::{Schedule, Slot, TimeValue, When};
use gnn_core::{Published, TimePrecision};
use gnn_schedule::{Article, Context, Extractor, SourceArticle};
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{Value, json};

/// 表示の地域時刻 (画面と同じ端末の地域時刻のつもりで日本時間にする)。
const TOKYO: Tz = chrono_tz::Asia::Tokyo;

struct Row {
    id: i64,
    source_id: String,
    external_id: String,
    revision: i64,
    title: String,
    body_html: String,
    body_text: String,
    published: Option<Published>,
    first_seen_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct Ledger {
    #[serde(default)]
    judged: Vec<Judged>,
}

#[derive(Debug, Deserialize)]
struct Judged {
    source_id: String,
    external_id: String,
    revision: i64,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(db) = args.first().filter(|arg| !arg.starts_with("--")) else {
        eprintln!(
            "使い方: labels <nexus.db> --catalog <カタログのディレクトリ> [--ledger <台帳.json>] \
             [--source <ID>] [--ids 1,2] [--limit N] [--all] [--body] [--json <出力>]"
        );
        std::process::exit(2);
    };
    let flag = |name: &str| args.iter().any(|arg| arg == name);
    let value = |name: &str| {
        args.iter()
            .position(|arg| arg == name)
            .and_then(|index| args.get(index + 1))
            .cloned()
    };
    let catalog_dir = value("--catalog").unwrap_or_else(|| {
        eprintln!("--catalog <カタログのディレクトリ> が要ります");
        std::process::exit(2);
    });
    let ids: Option<Vec<i64>> = value("--ids").map(|ids| {
        ids.split(',')
            .filter_map(|id| id.trim().parse().ok())
            .collect()
    });
    let source = value("--source");
    let limit: Option<usize> = value("--limit").and_then(|limit| limit.parse().ok());
    let judged = load_ledger(value("--ledger").as_deref());
    let catalog = load_catalog(&catalog_dir);

    let rows = load(db);
    let mut extractor = Extractor::new();
    // 1 回目は辞書のページを読み込むので、計測の外で動かす。
    if let Some(row) = rows.first() {
        let _ = extractor.extract(&article(row, &catalog));
    }

    // ソースごとに、すべての記事を読んで突き合わせる (別の記事の完了・延長を反映するため)。
    let mut by_source: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for row in &rows {
        by_source.entry(&row.source_id).or_default().push(row);
    }

    let mut out: Vec<Value> = Vec::new();
    let mut shown = 0usize;
    let mut skipped = 0usize;
    for (source_id, rows) in &by_source {
        if source.as_deref().is_some_and(|only| only != *source_id) {
            continue;
        }
        let articles: Vec<SourceSchedule> = rows
            .iter()
            .map(|row| SourceSchedule {
                entry_id: row.id,
                published: row.published,
                first_seen_at: row.first_seen_at,
                schedule: extractor.extract(&article(row, &catalog)),
            })
            .collect();
        let resolutions = reconcile_source(&articles);
        let items = build_items(source_id, &articles, &resolutions);
        for (row, article) in rows.iter().zip(&articles) {
            if let Some(ids) = &ids
                && !ids.contains(&row.id)
            {
                continue;
            }
            if ids.is_none()
                && !flag("--all")
                && judged.contains(&(row.source_id.clone(), row.external_id.clone(), row.revision))
            {
                skipped += 1;
                continue;
            }
            if limit.is_some_and(|limit| shown >= limit) {
                break;
            }
            shown += 1;
            let resolved: Vec<&Resolution> = resolutions
                .iter()
                .filter(|resolution| resolution.entry_id == row.id)
                .collect();
            print_article(row, &article.schedule, &resolved);
            if flag("--body") {
                println!("  --- 本文 ---");
                for line in row.body_text.lines() {
                    println!("  | {line}");
                }
                println!("  --- ここまで ---");
            }
            let labels = label_views(row, &article.schedule, &resolved, &items);
            print_labels(&labels);
            out.push(json!({
                "id": row.id,
                "source_id": row.source_id,
                "external_id": row.external_id,
                "revision": row.revision,
                "published": row.published.map(|published| show_published(&published)),
                "title": row.title,
                "schedule": schedule_json(&article.schedule),
                "resolved": resolved.iter().map(|resolution| json!({
                    "index": resolution.index,
                    "disposition": format!("{:?}", resolution.disposition),
                    "planned": [show_slot(&resolution.planned.start), show_slot(&resolution.planned.end)],
                    "actual": [show_slot(&resolution.actual.start), show_slot(&resolution.actual.end)],
                    "changes": resolution.changes.len(),
                    "ongoing": resolution.ongoing.as_ref().map(|ongoing| show_value(&ongoing.as_of)),
                    "resolved_by": resolution.resolved_by,
                })).collect::<Vec<_>>(),
                "labels": labels.iter().map(|(name, view)| (name.to_string(), view.clone())).collect::<serde_json::Map<_, _>>(),
            }));
        }
    }

    println!("\n# 集計");
    println!("出した記事: {shown} 件 (台帳で飛ばした記事: {skipped} 件)");
    if let Some(path) = value("--json") {
        let text = serde_json::to_string_pretty(&json!({ "articles": out })).expect("JSON");
        std::fs::write(&path, text).unwrap_or_else(|e| panic!("{path} を書けません: {e}"));
        println!("{path} に書きました");
    }
}

/// 記事を見る 3 つの時刻 (名前と時刻)。読めなかった時刻は飛ばす。
fn label_times(
    row: &Row,
    schedule: &Schedule,
    resolved: &[&Resolution],
) -> Vec<(&'static str, DateTime<Utc>)> {
    let mut times = Vec::new();
    let posted = row
        .published
        .map(|published| published.at)
        .unwrap_or(row.first_seen_at);
    times.push(("投稿の直後", posted + Duration::minutes(1)));
    let start = resolved
        .iter()
        .find_map(|resolution| instant(&resolution.planned.start))
        .or_else(|| {
            schedule
                .maintenance
                .iter()
                .find_map(|maintenance| instant(&maintenance.planned.start))
        });
    if let Some(start) = start {
        times.push(("開始の 1 分後", start + Duration::minutes(1)));
    }
    let end = resolved
        .iter()
        .find_map(|resolution| {
            instant(&resolution.planned.end).or_else(|| instant(&resolution.actual.end))
        })
        .or_else(|| {
            schedule
                .maintenance
                .iter()
                .find_map(|maintenance| instant(&maintenance.planned.end))
        });
    if let Some(end) = end {
        times.push(("終わりの 1 時間後", end + Duration::hours(1)));
    }
    times
}

/// アプリがある時刻に画面へ読み込む予定の表 (`Store::agenda` と同じ条件: 関わる時刻の範囲が
/// `[now - LOAD_BEHIND, now + LOAD_AHEAD)` と重なる行。日時が 1 つもない行は読み込まない)。
fn loaded_agenda(items: &[AgendaItem], now: DateTime<Utc>) -> Agenda {
    let from = now - agenda::LOAD_BEHIND;
    let to = now + agenda::LOAD_AHEAD;
    Agenda::new(
        items
            .iter()
            .filter(|item| {
                agenda::span(&item.detail).is_some_and(|(start, end)| start < to && end >= from)
            })
            .cloned()
            .collect(),
    )
}

/// 時刻ごとのラベル (バッジ・今日の予定のまとまり・件数)。
fn label_views(
    row: &Row,
    schedule: &Schedule,
    resolved: &[&Resolution],
    items: &[AgendaItem],
) -> Vec<(&'static str, Value)> {
    label_times(row, schedule, resolved)
        .into_iter()
        .map(|(name, now)| {
            let agenda = loaded_agenda(items, now);
            let days = Days::at(now, &TOKYO);
            let badges: Vec<Value> = agenda
                .badges(row.id, now, &days, &TOKYO)
                .into_iter()
                .map(|badge| {
                    json!({
                        "text": badge.text,
                        "tone": format!("{:?}", badge.tone),
                        "period_kind": badge.period_kind.map(|kind| format!("{kind:?}")),
                        "detail": badge.detail,
                    })
                })
                .collect();
            let day = |day: Day| -> Vec<Value> {
                agenda
                    .day_entries(day, now, &days, &TOKYO)
                    .into_iter()
                    .filter(|entry| entry.entry_id == row.id)
                    .map(|entry| {
                        json!({
                            "group": format!("{:?}", entry.group),
                            "title": entry.title,
                            "when": entry.when,
                            "badge": entry.badge.text,
                            "maintenance": entry.maintenance,
                        })
                    })
                    .collect()
            };
            (
                name,
                json!({
                    "now": show_time(&now),
                    "badges": badges,
                    "today": day(Day::Today),
                    "tomorrow": day(Day::Tomorrow),
                    "today_count": agenda.today_count(now, &days, &TOKYO),
                }),
            )
        })
        .collect()
}

fn print_article(row: &Row, schedule: &Schedule, resolved: &[&Resolution]) {
    println!("\n##### {} [{}] {}", row.id, row.source_id, row.title);
    println!(
        "投稿: {}  外部 ID: {}  版: {}",
        row.published
            .map(|published| show_published(&published))
            .unwrap_or_else(|| format!("(なし。初めて見た {})", show_time(&row.first_seen_at))),
        row.external_id,
        row.revision
    );
    if schedule.maintenance.is_empty() && schedule.periods.is_empty() {
        println!("  予定なし");
    }
    for (index, maintenance) in schedule.maintenance.iter().enumerate() {
        println!(
            "  メンテ[{index}] 対象 {:?} 状態 {:?} 予定 [{} - {}] 実際 [{} - {}]{}",
            maintenance.scope,
            maintenance.disposition,
            show_slot(&maintenance.planned.start),
            show_slot(&maintenance.planned.end),
            show_slot(&maintenance.actual.start),
            show_slot(&maintenance.actual.end),
            maintenance
                .ongoing
                .as_ref()
                .map(|ongoing| format!(" 実施中 {}", show_value(&ongoing.as_of)))
                .unwrap_or_default()
        );
    }
    for period in &schedule.periods {
        println!(
            "  期間 {:?} {} [{} - {}]",
            period.kind,
            period.label.as_deref().unwrap_or("(名前なし)"),
            show_slot(&period.window.start),
            show_slot(&period.window.end)
        );
    }
    for note in &schedule.notes {
        println!("  記録 {}: {}", note.code, note.message);
    }
    for resolution in resolved {
        if resolution.resolved_by.is_some() || !resolution.changes.is_empty() {
            println!(
                "  突き合わせ[{}] 状態 {:?} 予定 [{} - {}] 報告 {:?} 変更 {} 件",
                resolution.index,
                resolution.disposition,
                show_slot(&resolution.planned.start),
                show_slot(&resolution.planned.end),
                resolution.resolved_by,
                resolution.changes.len()
            );
        }
    }
}

fn print_labels(labels: &[(&str, Value)]) {
    for (name, view) in labels {
        let badges: Vec<String> = view["badges"]
            .as_array()
            .map(|badges| {
                badges
                    .iter()
                    .map(|badge| {
                        format!(
                            "{} ({})",
                            badge["text"].as_str().unwrap_or_default(),
                            badge["tone"].as_str().unwrap_or_default()
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let groups: Vec<String> = ["today", "tomorrow"]
            .iter()
            .flat_map(|day| {
                view[*day]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(move |entry| {
                        format!(
                            "{}:{}",
                            if *day == "today" { "今日" } else { "明日" },
                            entry["group"].as_str().unwrap_or_default()
                        )
                    })
            })
            .collect();
        println!(
            "  {name} ({})  バッジ [{}]  予定 [{}]  今日の件数 {}",
            view["now"].as_str().unwrap_or_default(),
            badges.join("・"),
            groups.join("・"),
            view["today_count"]
        );
    }
}

fn schedule_json(schedule: &Schedule) -> Value {
    json!({
        "maintenance": schedule.maintenance.iter().map(|maintenance| json!({
            "scope": format!("{:?}", maintenance.scope),
            "disposition": format!("{:?}", maintenance.disposition),
            "planned": [show_slot(&maintenance.planned.start), show_slot(&maintenance.planned.end)],
            "actual": [show_slot(&maintenance.actual.start), show_slot(&maintenance.actual.end)],
            "changes": maintenance.changes.iter().map(|change| format!("{change:?}")).collect::<Vec<_>>(),
            "ongoing": maintenance.ongoing.as_ref().map(|ongoing| show_value(&ongoing.as_of)),
        })).collect::<Vec<_>>(),
        "periods": schedule.periods.iter().map(|period| json!({
            "kind": format!("{:?}", period.kind),
            "label": period.label,
            "window": [show_slot(&period.window.start), show_slot(&period.window.end)],
        })).collect::<Vec<_>>(),
        "notes": schedule.notes.iter().map(|note| note.code.clone()).collect::<Vec<_>>(),
    })
}

fn reconcile_source(articles: &[SourceSchedule]) -> Vec<Resolution> {
    let input: Vec<SourceArticle<'_>> = articles
        .iter()
        .map(|article| SourceArticle {
            entry_id: article.entry_id,
            published: article.published,
            first_seen_at: article.first_seen_at,
            schedule: &article.schedule,
        })
        .collect();
    gnn_schedule::reconcile(&input)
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
        .collect()
}

fn load_catalog(dir: &str) -> Catalog {
    let files = read_dir(std::path::Path::new(dir))
        .unwrap_or_else(|e| panic!("{dir} のカタログを読めません: {e}"));
    Catalog::from_files(files.iter().map(|(path, text)| (path, text)), None)
}

fn load_ledger(path: Option<&str>) -> HashSet<(String, String, i64)> {
    let Some(path) = path else {
        return HashSet::new();
    };
    if !std::path::Path::new(path).exists() {
        return HashSet::new();
    }
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{path} を読めません: {e}"));
    let ledger: Ledger =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path} の書き方: {e}"));
    ledger
        .judged
        .into_iter()
        .map(|judged| (judged.source_id, judged.external_id, judged.revision))
        .collect()
}

fn load(path: &str) -> Vec<Row> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap_or_else(|e| panic!("{path} を開けません: {e}"));
    let mut statement = connection
        .prepare(
            "SELECT id, source_id, external_id, revision, title, body_html, body_text, \
             published_at, published_precision, first_seen_at FROM entries WHERE channel = 'news' \
             ORDER BY source_id, COALESCE(published_at, first_seen_at), id",
        )
        .expect("SQL");
    statement
        .query_map([], |row| {
            let published_at: Option<i64> = row.get(7)?;
            let precision: Option<String> = row.get(8)?;
            let first_seen: i64 = row.get(9)?;
            Ok(Row {
                id: row.get(0)?,
                source_id: row.get(1)?,
                external_id: row.get(2)?,
                revision: row.get(3)?,
                title: row.get(4)?,
                body_html: row.get(5)?,
                body_text: row.get(6)?,
                published: published_at.map(|at| Published {
                    at: Utc.timestamp_opt(at, 0).single().unwrap_or_default(),
                    precision: precision
                        .as_deref()
                        .and_then(TimePrecision::parse)
                        .unwrap_or(TimePrecision::DateTime),
                }),
                first_seen_at: Utc
                    .timestamp_opt(first_seen, 0)
                    .single()
                    .unwrap_or_default(),
            })
        })
        .expect("SQL")
        .collect::<rusqlite::Result<Vec<Row>>>()
        .expect("行")
}

fn article<'a>(row: &'a Row, catalog: &Catalog) -> Article<'a> {
    let source = catalog.get(&row.source_id).map(|entry| &entry.source);
    Article {
        title: &row.title,
        body_html: &row.body_html,
        body_text: &row.body_text,
        context: Context {
            published: row.published,
            first_seen_at: row.first_seen_at,
            timezone: source.map_or(TOKYO, |source| source.schedule_timezone()),
            server_timezone: source.and_then(|source| source.server_timezone()),
        },
    }
}

fn instant(slot: &Slot<TimeValue>) -> Option<DateTime<Utc>> {
    match slot {
        Slot::Value(value) => match value.when {
            When::Instant { at, .. } => Some(at),
            When::Date { .. } => None,
        },
        _ => None,
    }
}

fn show_slot(slot: &Slot<TimeValue>) -> String {
    match slot {
        Slot::Unspecified => "-".to_string(),
        Slot::Undecided => "未定".to_string(),
        Slot::Value(value) => show_value(value),
    }
}

/// 日時 1 つ (確かさの印を付ける: 概算は `≈`、推定は `?`)。
fn show_value(value: &TimeValue) -> String {
    let mark = match value.certainty {
        gnn_core::schedule::Certainty::Explicit => "",
        gnn_core::schedule::Certainty::Approximate => "≈",
        gnn_core::schedule::Certainty::Inferred => "?",
    };
    match &value.when {
        When::Date { date, .. } => format!("{date}{mark}"),
        When::Instant { at, .. } => format!("{}{mark}", show_time(at)),
    }
}

fn show_time(at: &DateTime<Utc>) -> String {
    at.with_timezone(&TOKYO)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

fn show_published(published: &Published) -> String {
    match published.precision {
        TimePrecision::Date => published
            .at
            .with_timezone(&TOKYO)
            .format("%Y-%m-%d")
            .to_string(),
        TimePrecision::DateTime => show_time(&published.at),
    }
}
