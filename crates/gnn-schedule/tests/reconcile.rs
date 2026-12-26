//! 記事どうしの突き合わせ。

mod common;

use chrono::{DateTime, Utc};
use common::*;
use gnn_core::Published;
use gnn_core::agenda::{
    Agenda, Day, DayGroup, Days, MarkLevel, ReportRef, Resolution, SourceSchedule, build_items,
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

fn agenda_for(articles: &[SourceArticle<'_>], resolved: Vec<gnn_schedule::Resolved>) -> Agenda {
    let sources: Vec<_> = articles
        .iter()
        .map(|article| SourceSchedule {
            entry_id: article.entry_id,
            published: article.published,
            first_seen_at: article.first_seen_at,
            schedule: article.schedule.clone(),
        })
        .collect();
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
    Agenda::new(build_items("game", &sources, &resolutions))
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
fn completion_across_local_dates_matches_the_same_instant() {
    let notice = read_with(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月12日(木) 01:00 (JST)～04:00 (JST)",
        context("2026-11-10 15:00"),
    );
    let reminder = read_with(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月11日(水) 16:00 (UTC)～19:00 (UTC)",
        context("2026-11-11 12:00"),
    );
    for (start, same_instant) in [
        ("11月11日(水)16:00 (UTC)", true),
        ("11月12日(木)01:00 (JST)", true),
        ("11月11日(水)16:01 (UTC)", false),
    ] {
        let report = read_with(
            "メンテナンス完了のお知らせ",
            &format!(
                "{start}より行っておりましたメンテナンスが11月12日(木)03:30 (JST)に完了いたしました。"
            ),
            context("2026-11-12 03:30"),
        );
        let articles = [
            article(1, "2026-11-10 15:00", &notice),
            article(2, "2026-11-11 12:00", &reminder),
            article(3, "2026-11-12 03:30", &report),
        ];
        let resolved = reconcile(&articles);
        assert_eq!(resolved.len(), 3, "{start}");
        if !same_instant {
            assert!(
                resolved[..2]
                    .iter()
                    .all(|item| item.disposition == Disposition::Scheduled)
            );
            continue;
        }
        for item in &resolved[..2] {
            assert_eq!(item.resolved_by, Some(3), "{start}");
            assert_eq!(item.disposition, Disposition::Completed, "{start}");
        }
        let pair = [articles[0], articles[2]];
        let agenda = agenda_for(&pair, reconcile(&pair));
        let now = jst("2026-11-12 03:45");
        let days = Days::at(now, &TOKYO);
        let entries = agenda.day_entries(Day::Today, now, &days, &TOKYO);
        assert_eq!(entries.len(), 1, "{start}");
        assert_eq!(
            (entries[0].entry_id, entries[0].group),
            (1, DayGroup::Finished)
        );
        assert!(
            agenda
                .marks(now, &days, &TOKYO)
                .values()
                .all(|mark| mark.level != MarkLevel::Now)
        );
    }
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

fn notice_and_change() -> (Schedule, Schedule) {
    let notice = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月10日(火) 14:00～17:00",
    );
    let change = read(
        "メンテナンス日程変更のお知らせ",
        "【変更前】11月10日(火) 14:00～17:00\n【変更後】11月12日(木) 14:00～17:00",
    );
    (notice, change)
}

fn completion_on(day: u32) -> Schedule {
    read_with(
        &format!("11/{day} メンテナンス完了のお知らせ"),
        "メンテナンスが完了いたしました。",
        context(&format!("2026-11-{day} 17:00")),
    )
}

#[test]
fn completion_after_rescheduling_reaches_the_original_notice_and_agenda() {
    let (notice, change) = notice_and_change();
    let completed = read_with(
        "メンテナンス完了のお知らせ",
        "11月12日(木)14:00より行っておりましたメンテナンスが16:30に完了いたしました。",
        context("2026-11-12 16:30"),
    );
    let a = article(1, "2026-11-05 17:00", &notice);
    let b = article(2, "2026-11-06 17:00", &change);
    let c = article(3, "2026-11-12 16:30", &completed);
    for (articles, primary) in [(vec![a, b, c], 1), (vec![c, b, a], 1), (vec![b, c], 2)] {
        let resolved = reconcile(&articles);
        let plan = resolved
            .iter()
            .find(|item| item.entry_id == primary)
            .unwrap();
        assert_eq!(plan.disposition, Disposition::Completed);
        assert_eq!(plan.resolved_by, Some(3));
        assert_eq!(instant(&plan.planned.start), Some(jst("2026-11-12 14:00")));
        assert_eq!(instant(&plan.actual.end), Some(jst("2026-11-12 16:30")));
        let agenda = agenda_for(&articles, resolved);
        let now = jst("2026-11-12 16:45");
        let days = Days::at(now, &TOKYO);
        let entries = agenda.day_entries(Day::Today, now, &days, &TOKYO);
        assert_eq!(entries.len(), 1);
        assert_eq!(
            (entries[0].entry_id, entries[0].group),
            (primary, DayGroup::Finished)
        );
        assert!(
            agenda
                .marks(now, &days, &TOKYO)
                .values()
                .all(|mark| mark.level != MarkLevel::Now)
        );
    }
}

#[test]
fn successive_reschedules_move_the_notice_without_matching_the_old_date() {
    let (notice, change) = notice_and_change();
    let again = read(
        "メンテナンス日程変更のお知らせ",
        "【変更前】11月12日(木) 14:00～17:00\n【変更後】11月13日(金) 14:00～17:00",
    );
    let old = completion_on(10);
    let completed = completion_on(13);
    let resolved = reconcile(&[
        article(1, "2026-11-05 17:00", &notice),
        article(5, "2026-11-13 17:00", &completed),
        article(4, "2026-11-10 17:00", &old),
        article(3, "2026-11-07 17:00", &again),
        article(2, "2026-11-06 17:00", &change),
    ]);
    assert_eq!(resolved[0].disposition, Disposition::Completed);
    assert_eq!(
        instant(&resolved[0].planned.start),
        Some(jst("2026-11-13 14:00"))
    );
    assert_eq!(
        resolved[0]
            .reports
            .iter()
            .map(|report| report.entry_id)
            .collect::<Vec<_>>(),
        [2, 3, 5]
    );
}

#[test]
fn a_date_only_completion_stays_ambiguous_after_rescheduling() {
    let (notice, change) = notice_and_change();
    let other = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月12日(木) 10:00～12:00",
    );
    let completed = completion_on(12);
    let resolved = reconcile(&[
        article(1, "2026-11-05 17:00", &notice),
        article(2, "2026-11-06 17:00", &change),
        article(3, "2026-11-07 17:00", &other),
        article(4, "2026-11-12 17:00", &completed),
    ]);
    assert_eq!(resolved[0].resolved_by, Some(2));
    assert_eq!(resolved[1].resolved_by, None);
    assert_eq!(resolved[2].resolved_by, None);
}

#[test]
fn completion_matches_the_new_start_after_two_reschedules() {
    let (notice, change) = notice_and_change();
    let again = read(
        "メンテナンス日程変更のお知らせ",
        "【変更前】11月12日(木) 14:00～17:00\n【変更後】11月13日(金) 01:00～04:00",
    );
    let completed = read_with(
        "メンテナンス完了のお知らせ",
        "11月13日(金)01:00より行っておりましたメンテナンスが03:30に完了いたしました。",
        context("2026-11-13 03:30"),
    );
    let articles = [
        article(1, "2026-11-05 17:00", &notice),
        article(2, "2026-11-06 17:00", &change),
        article(3, "2026-11-07 17:00", &again),
        article(4, "2026-11-13 03:30", &completed),
    ];
    let resolved = reconcile(&articles);
    for plan in &resolved[..3] {
        assert_eq!(instant(&plan.planned.start), Some(jst("2026-11-13 01:00")));
        assert_eq!(plan.disposition, Disposition::Completed);
        assert_eq!(plan.resolved_by, Some(4));
    }
    let agenda = agenda_for(&articles, resolved);
    let now = jst("2026-11-13 03:45");
    let days = Days::at(now, &TOKYO);
    let entries = agenda.day_entries(Day::Today, now, &days, &TOKYO);
    assert_eq!(entries.len(), 1);
    assert_eq!(
        (entries[0].entry_id, entries[0].group),
        (1, DayGroup::Finished)
    );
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
    let articles = [
        article(1, "2026-11-10 15:00", &notice),
        article(2, "2026-11-12 17:10", &report),
    ];
    let resolved = reconcile(&articles);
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
    let agenda = agenda_for(&articles, resolved);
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
