//! 記事どうしの突き合わせ。

mod common;

use chrono::{DateTime, Utc};
use common::*;
use gnn_core::Published;
use gnn_core::agenda::{
    Agenda, Day, DayGroup, Days, ReportRef, Resolution, SourceSchedule, build_items,
};
use gnn_core::schedule::{Change, Disposition, Schedule};
use gnn_schedule::{SourceArticle, reconcile};

fn article<'a>(id: i64, published: &str, schedule: &'a Schedule) -> SourceArticle<'a> {
    let at: DateTime<Utc> = jst(published);
    SourceArticle {
        entry_id: id,
        published: Some(Published::datetime(at)),
        first_seen_at: at,
        schedule,
    }
}

#[test]
fn completion_in_another_article_resolves_the_notice() {
    let notice = read_with(
        "11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "下記の日程でメンテナンスを実施いたします。",
        context("2026-11-10 15:00"),
    );
    let reminder = read_with(
        "【再告知】11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "下記の日程でメンテナンスを実施いたします。",
        context("2026-11-11 15:00"),
    );
    let report = read_with(
        "メンテナンス完了のお知らせ",
        "11月12日(木)14:00より行っておりましたメンテナンスが17:30に完了いたしました。",
        context("2026-11-12 17:30"),
    );
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-11 15:00", &reminder),
        article(3, "2026-11-12 17:30", &report),
    ]);
    assert_eq!(resolved.len(), 3);
    for item in &resolved[..2] {
        assert_eq!(item.disposition, Disposition::Completed);
        assert_eq!(item.resolved_by, Some(3));
        assert_eq!(instant(&item.actual.end), Some(jst("2026-11-12 17:30")));
        assert_eq!(instant(&item.planned.end), Some(jst("2026-11-12 17:00")));
    }
    assert_eq!(resolved[2].resolved_by, None);
}

#[test]
fn an_unnamed_report_resolves_every_target_of_the_notice() {
    // 対象の書かれていない予告と、対象を挙げた予告が同じ開始で並ぶとき (同じメンテナンスを対象ごとに
    // 分けた件)、対象の書かれていない完了の報告は、そのすべてに当てる。
    let notice = read_with(
        "11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "11月12日(木)14:00～17:00にメンテナンスを実施いたします。
・PC版：14:00～17:00
・iOS版：14:00～17:00",
        context("2026-11-10 15:00"),
    );
    let report = read_with(
        "メンテナンス完了のお知らせ",
        "11月12日(木)14:00より行っておりましたメンテナンスが17:00に完了いたしました。",
        context("2026-11-12 17:00"),
    );
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-12 17:00", &report),
    ]);
    let notices: Vec<&gnn_schedule::Resolved> =
        resolved.iter().filter(|item| item.entry_id == 1).collect();
    assert_eq!(notices.len(), 3, "{notices:#?}");
    for item in &notices {
        assert_eq!(item.disposition, Disposition::Completed, "{item:#?}");
        assert_eq!(item.resolved_by, Some(2), "{item:#?}");
    }
}

#[test]
fn extension_in_another_article_adds_the_change() {
    let notice = read_with(
        "11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "メンテナンスを実施いたします。",
        context("2026-11-10 15:00"),
    );
    let extension = read_with(
        "メンテナンス延長のお知らせ",
        "11月12日(木)14:00より行っておりますメンテナンスを延長いたします。\n▼終了時間\n未定",
        context("2026-11-12 16:50"),
    );
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-12 16:50", &extension),
    ]);
    assert_eq!(resolved[0].disposition, Disposition::Scheduled);
    assert_eq!(resolved[0].resolved_by, Some(2));
    assert!(
        resolved[0]
            .changes
            .iter()
            .any(|change| matches!(change, Change::Extended { .. }))
    );
    assert_eq!(resolved[0].planned.end, gnn_core::schedule::Slot::Undecided);
}

#[test]
fn platform_report_does_not_resolve_the_whole() {
    let notice = read_with(
        "11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "メンテナンスを実施いたします。",
        context("2026-11-10 15:00"),
    );
    let report = read_with(
        "PC版メンテナンス終了のお知らせ",
        "11月12日(木)14:00より行っておりましたPC版のメンテナンスが終了いたしました。",
        context("2026-11-12 18:00"),
    );
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-12 18:00", &report),
    ]);
    assert_eq!(resolved[0].disposition, Disposition::Scheduled);
    assert_eq!(resolved[0].resolved_by, None);
}

#[test]
fn nearby_dates_are_not_linked() {
    let notice = read_with(
        "11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "メンテナンスを実施いたします。",
        context("2026-11-10 15:00"),
    );
    let report = read_with(
        "メンテナンス完了のお知らせ",
        "11月13日(金)14:00より行っておりましたメンテナンスが終了いたしました。",
        context("2026-11-13 18:00"),
    );
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-13 18:00", &report),
    ]);
    assert_eq!(resolved[0].disposition, Disposition::Scheduled);
    assert_eq!(resolved[0].resolved_by, None);
}

#[test]
fn ambiguous_reports_are_not_linked() {
    // 同じ日に対象の違う予告が 2 つあり、対象を書かない日付だけの報告はどちらか決められない。
    let android = read_with(
        "Android版メンテナンスのお知らせ",
        "■メンテナンス日時\n11月12日(木) 10:00～12:00",
        context("2026-11-10 15:00"),
    );
    let ios = read_with(
        "iOS版メンテナンスのお知らせ",
        "■メンテナンス日時\n11月12日(木) 13:00～15:00",
        context("2026-11-10 15:10"),
    );
    let report = read_with(
        "11/12 メンテナンス完了のお知らせ",
        "メンテナンスが完了いたしました。",
        context("2026-11-12 18:00"),
    );
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &android),
        article(2, "2026-11-10 15:10", &ios),
        article(3, "2026-11-12 18:00", &report),
    ]);
    assert_eq!(resolved[0].resolved_by, None);
    assert_eq!(resolved[1].resolved_by, None);
}

#[test]
fn report_article_with_the_next_maintenance_keeps_it_in_the_agenda() {
    // 完了の報告の記事に次回のメンテナンスの予定も書かれている。予告 (11/12) は完了の報告を取り込むが、
    // 次回 (11/19) は別のメンテナンスなので、「今日の予定」(11/19) から消さない。
    let notice = read_with(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月12日(木) 14:00～17:00",
        context("2026-11-10 15:00"),
    );
    let report = read_with(
        "メンテナンス終了のお知らせ",
        "本日14:00より実施しておりましたメンテナンスは、17:00に終了いたしました。\nなお、次回のメンテナンスは11月19日(木)14:00～17:00を予定しております。",
        context("2026-11-12 17:10"),
    );
    assert_eq!(report.maintenance.len(), 2, "{}", describe(&report));
    let sources = [
        SourceSchedule {
            entry_id: 1,
            published: Some(Published::datetime(jst("2026-11-10 15:00"))),
            first_seen_at: jst("2026-11-10 15:00"),
            schedule: notice.clone(),
        },
        SourceSchedule {
            entry_id: 2,
            published: Some(Published::datetime(jst("2026-11-12 17:10"))),
            first_seen_at: jst("2026-11-12 17:10"),
            schedule: report.clone(),
        },
    ];
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-12 17:10", &report),
    ]);
    assert_eq!(resolved[0].disposition, Disposition::Completed);
    assert_eq!(resolved[0].resolved_by, Some(2));
    // 取り込んだのは完了の報告の件だけ (次回のメンテナンスの件は結び付けない)。
    let completion = report
        .maintenance
        .iter()
        .position(|maintenance| maintenance.disposition == Disposition::Completed)
        .expect("完了の報告");
    assert_eq!(
        resolved[0].reports,
        vec![ReportRef {
            entry_id: 2,
            index: completion
        }]
    );
    let resolutions: Vec<Resolution> = resolved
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
        .collect();
    let agenda = Agenda::new(build_items("game", &sources, &resolutions));
    let entries_on = |now| {
        let days = Days::at(now, &TOKYO);
        agenda
            .day_entries(Day::Today, now, &days, &TOKYO)
            .iter()
            .map(|entry| (entry.entry_id, entry.group))
            .collect::<Vec<_>>()
    };
    // 11/12 は予告が完了の報告を取り込んだ 1 件だけ。
    assert_eq!(
        entries_on(jst("2026-11-12 18:00")),
        vec![(1, DayGroup::Finished)]
    );
    // 11/19 は報告の記事の次回のメンテナンス。
    assert_eq!(
        entries_on(jst("2026-11-19 09:00")),
        vec![(2, DayGroup::Timed)]
    );
}

#[test]
fn only_reports_that_changed_the_notice_are_absorbed() {
    // 2 つ目の完了の報告は、予告に何も足さない (結果も実際の時もすでに分かっている)。取り込んだ報告の件に
    // 入れない (同じ開始の別のメンテナンスを結び付けたときに、画面から消さないため)。
    let notice = read_with(
        "11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "メンテナンスを実施いたします。",
        context("2026-11-10 15:00"),
    );
    let report = read_with(
        "メンテナンス完了のお知らせ",
        "11月12日(木)14:00より行っておりましたメンテナンスが17:30に完了いたしました。",
        context("2026-11-12 17:30"),
    );
    let again = read_with(
        "メンテナンス完了のお知らせ",
        "11月12日(木)14:00より行っておりましたメンテナンスは完了いたしました。",
        context("2026-11-12 18:00"),
    );
    let resolved = reconcile(&[
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-12 17:30", &report),
        article(3, "2026-11-12 18:00", &again),
    ]);
    assert_eq!(resolved[0].disposition, Disposition::Completed);
    assert_eq!(resolved[0].resolved_by, Some(2));
    assert_eq!(
        resolved[0].reports,
        vec![ReportRef {
            entry_id: 2,
            index: 0
        }]
    );
}

#[test]
fn many_articles_stay_fast() {
    // 数百件でも記事の数の 2 乗にならない (索引で候補を引く)。
    let schedules: Vec<Schedule> = (0..300)
        .map(|day| {
            let date = ymd("2026-01-01") + chrono::Duration::days(day);
            read_with(
                "メンテナンスのお知らせ",
                &format!(
                    "■メンテナンス日時\n{}年{}月{}日 14:00～17:00",
                    chrono::Datelike::year(&date),
                    chrono::Datelike::month(&date),
                    chrono::Datelike::day(&date)
                ),
                context(&format!("{} 09:00", date.format("%Y-%m-%d"))),
            )
        })
        .collect();
    let articles: Vec<SourceArticle<'_>> = schedules
        .iter()
        .enumerate()
        .map(|(index, schedule)| {
            let date = ymd("2026-01-01") + chrono::Duration::days(index as i64);
            article(
                index as i64,
                &format!("{} 09:00", date.format("%Y-%m-%d")),
                schedule,
            )
        })
        .collect();
    let started = std::time::Instant::now();
    let resolved = reconcile(&articles);
    assert_eq!(resolved.len(), 300);
    assert!(started.elapsed() < std::time::Duration::from_millis(200));
}
