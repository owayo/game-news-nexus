//! 作文の例 (メンテナンスのお知らせの書き方をまねた文。実際の記事の文ではない) で、埋め込んだ IPAdic を
//! 使って読み取りを確かめる。対象・開始と終了の役割・予定と実際・状態・確かさまで見る。
//!
//! 投稿日時は特記がなければ 2026-11-05 17:00 (Asia/Tokyo)、ソースの地域時刻は Asia/Tokyo。

mod common;

use common::*;
use gnn_core::schedule::{Certainty, Disposition, PeriodKind, Scope, Slot, When, Zone};
use pretty_assertions::assert_eq;

#[test]
fn broadcasts_have_their_own_schedule_kind() {
    for (title, body, start) in [
        (
            "次回アップデートの予告番組",
            "新バージョンの予告番組は11月13日 20:30 (JST)から公式チャンネルにて配信されます。",
            "2026-11-13 20:30",
        ),
        (
            "周年記念生放送のお知らせ",
            "最新情報をお届けします。\n▼配信日時\n11月14日（土）19:00～予定",
            "2026-11-14 19:00",
        ),
        (
            "今月のお知らせ",
            "11月15日 18:00より公式生放送を行います。",
            "2026-11-15 18:00",
        ),
        (
            "「冒険者の集い」配信情報",
            "公式生放送「冒険者の集い」の配信が決まりました。\n▼配信日時\n11月16日（月）19:30～予定",
            "2026-11-16 19:30",
        ),
    ] {
        let schedule = read(title, body);
        let broadcasts = periods(&schedule, PeriodKind::Broadcast);
        assert_eq!(broadcasts.len(), 1, "{title}: {}", describe(&schedule));
        assert_eq!(instant(&broadcasts[0].window.start), Some(jst(start)));
        assert_eq!(broadcasts[0].window.end, Slot::Unspecified);
    }
}

#[test]
fn surrounding_sentences_do_not_change_the_broadcast_time_or_evidence() {
    let title = "今月のお知らせ";
    let sentence = "１１月１５日 １８：００より公式生放送を行います。";
    let single = read(title, sentence);
    let broadcasts = periods(&single, PeriodKind::Broadcast);
    assert_eq!(broadcasts.len(), 1, "{}", describe(&single));
    assert_eq!(
        instant(&broadcasts[0].window.start),
        Some(jst("2026-11-15 18:00"))
    );
    let body = format!("ご案内です。{sentence}ぜひご覧ください。");
    assert_eq!(read(title, &body), single);
}

#[test]
fn distributing_game_content_is_not_a_broadcast() {
    let schedule = read(
        "新ストーリー配信のお知らせ",
        "▼配信日時\n11月12日 12:00から新ストーリーを配信します。\n11月13日 12:00から特典アイテムを配布します。",
    );
    assert!(periods(&schedule, PeriodKind::Broadcast).is_empty());
}

#[test]
fn repeated_broadcast_time_in_title_and_body_is_one_schedule() {
    let schedule = read(
        "公式生放送を11月13日 20:30から配信",
        "公式生放送は11月13日 20:30からチャンネルで配信します。",
    );
    let broadcasts = periods(&schedule, PeriodKind::Broadcast);
    assert_eq!(broadcasts.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        instant(&broadcasts[0].window.start),
        Some(jst("2026-11-13 20:30"))
    );
}

#[test]
fn case01_heading_and_value_line_with_unrelated_dates() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "下記の日程でメンテナンスを行います。\n▼メンテナンス日程\n・2026/11/12(木) 14:00～17:00 終了予定\n※時間は前後する場合があります\n----\n■11/8(日) 23:59に終了\n▼ショップ\n・限定パック",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 17:00"))
    );
    assert_eq!(
        certainty(&maintenance.planned.start),
        Some(Certainty::Explicit)
    );
    // 時刻だけの終わりの日付は始まりから補う。
    assert_eq!(
        certainty(&maintenance.planned.end),
        Some(Certainty::Inferred)
    );
    assert_eq!(maintenance.actual.start, Slot::Unspecified);
    // 11/8 はメンテナンスではなく、ショップの販売の終わり。
    let sales = periods(&schedule, PeriodKind::Sale);
    assert_eq!(sales.len(), 1, "{}", describe(&schedule));
    assert_eq!(instant(&sales[0].window.end), Some(jst("2026-11-08 23:59")));
}

#[test]
fn case02_year_less_date_with_weekday() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "◆メンテナンス時間\n11月6日(金)11:00 ～ 14:00 終了予定",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-06 11:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-06 14:00"))
    );
    assert_eq!(
        certainty(&maintenance.planned.start),
        Some(Certainty::Inferred)
    );
    assert!(schedule.notes.is_empty(), "{}", describe(&schedule));
}

#[test]
fn case03_headings_packed_in_one_line() {
    let schedule = read(
        "【予告】メンテナンスのお知らせ",
        "以下の日時でメンテナンスを実施させていただきます。 【メンテナンス実施日時】 2026/11/06（金）14:00 ～ 17:00 【注意事項】 ・メンテナンス中はログインできません。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-06 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-06 17:00"))
    );
}

#[test]
fn case04_both_ends_have_dates() {
    let schedule = read(
        "定期メンテナンス実施のお知らせ",
        "▼実施期間\n2026年11月4日（水）12:00 ～ 2026年11月4日（水）16:00",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-04 12:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-04 16:00"))
    );
    assert_eq!(
        certainty(&maintenance.planned.end),
        Some(Certainty::Explicit)
    );
}

#[test]
fn case05_sentence_with_start_only() {
    let schedule = read(
        "お知らせ",
        "2026年11月4日（水）12:00より定期メンテナンスを実施いたします。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-04 12:00"))
    );
    assert_eq!(maintenance.planned.end, Slot::Unspecified);
}

#[test]
fn case06_completion_report_and_claim_deadline() {
    let schedule = read(
        "定期メンテナンス終了のお知らせ",
        "2026年11月4日（水）12:00より実施していた定期メンテナンスは、2026年11月4日（水）16:00に終了いたしました。\n▼補填内容\n・アイテム×100\n【お受け取り期間】11月11日（水）23:59まで",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Completed);
    assert_eq!(
        instant(&maintenance.actual.start),
        Some(jst("2026-11-04 12:00"))
    );
    assert_eq!(
        instant(&maintenance.actual.end),
        Some(jst("2026-11-04 16:00"))
    );
    assert_eq!(maintenance.planned.start, Slot::Unspecified);
    let claims = periods(&schedule, PeriodKind::Claim);
    assert_eq!(claims.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        instant(&claims[0].window.end),
        Some(jst("2026-11-11 23:59"))
    );
}

#[test]
fn case07_time_only_end_of_completion() {
    let schedule = read(
        "お知らせ",
        "11月2日（月）10:30より行っておりましたメンテナンスが16:30に完了いたしました。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Completed);
    assert_eq!(
        instant(&maintenance.actual.start),
        Some(jst("2026-11-02 10:30"))
    );
    assert_eq!(
        instant(&maintenance.actual.end),
        Some(jst("2026-11-02 16:30"))
    );
    assert_eq!(
        certainty(&maintenance.actual.end),
        Some(Certainty::Inferred)
    );
}

#[test]
fn case08_extension_with_undecided_end_is_not_cancellation() {
    let schedule = read(
        "メンテナンス延長のお知らせ",
        "現在実施中のメンテナンスにつきまして、作業延長のためメンテナンスを延長いたします。\n▼終了時間\n未定",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(maintenance.planned.end, Slot::Undecided);
    assert!(has_extended(maintenance));
    assert!(matches!(
        &maintenance.changes[0],
        gnn_core::schedule::Change::Extended {
            end: Slot::Undecided,
            ..
        }
    ));
}

#[test]
fn case09_appended_completion_at_the_top() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "(11/5 18:50追記)\n本日14:00より行っておりましたメンテナンスにおきまして、先ほどメンテナンスが完了いたしました。\n----\n現在行っておりますメンテナンスを延長いたします。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Completed);
    // 「本日」は追記の日 (11/5)。
    assert_eq!(
        instant(&maintenance.actual.start),
        Some(jst("2026-11-05 14:00"))
    );
    assert_eq!(
        certainty(&maintenance.actual.start),
        Some(Certainty::Inferred)
    );
    // 延長は完了とは別に残す。
    assert!(has_extended(maintenance));
}

#[test]
fn case10_cancellation_of_planned_maintenance() {
    let schedule = read(
        "お知らせ",
        "11月10日(火)に予定しておりましたメンテナンスは、中止させていただきます。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Cancelled);
    assert_eq!(date(&maintenance.planned.start), Some(ymd("2026-11-10")));
}

#[test]
fn case11_postponed_to_a_new_window() {
    let schedule = read(
        "お知らせ",
        "11月10日に予定していたメンテナンスを、11月12日(木)14:00～17:00に延期いたします。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 17:00"))
    );
    let from = rescheduled_from(maintenance).expect("日程変更の前");
    assert_eq!(date(&from.start), Some(ymd("2026-11-10")));
}

#[test]
fn case12_negated_execution_is_cancellation() {
    let schedule = read("お知らせ", "11月10日のメンテナンスは実施いたしません。");
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Cancelled);
    assert_eq!(date(&maintenance.planned.start), Some(ymd("2026-11-10")));
}

#[test]
fn case13_duration_and_explicit_zone_differing_from_source() {
    let mut context = default_context();
    context.timezone = chrono_tz::Asia::Shanghai;
    let schedule = read_with(
        "お知らせ",
        "■ メンテナンス日時\n2026/09/28 07:00 (JST)からおよそ5時間を予定。",
        context,
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-09-28 07:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-09-28 12:00"))
    );
    assert_eq!(
        certainty(&maintenance.planned.end),
        Some(Certainty::Approximate)
    );
    let Slot::Value(start) = &maintenance.planned.start else {
        panic!()
    };
    assert!(
        matches!(&start.when, When::Instant { zone: Zone::Named(name), .. } if name == "Asia/Tokyo")
    );
}

#[test]
fn maintenance_duration_combines_hours_and_minutes() {
    for duration in ["約1時間30分", "1時間30分程度", "約90分", "約1.5時間"] {
        let schedule = read(
            "メンテナンスのお知らせ",
            &format!("■メンテナンス日時\n2026/11/06 14:00から{duration}を予定。"),
        );
        let planned = &only(&schedule).planned;
        assert_eq!(
            instant(&planned.start),
            Some(jst("2026-11-06 14:00")),
            "{duration}"
        );
        assert_eq!(
            instant(&planned.end),
            Some(jst("2026-11-06 15:30")),
            "{duration}"
        );
        assert_eq!(
            certainty(&planned.end),
            Some(Certainty::Approximate),
            "{duration}"
        );
    }
}

#[test]
fn case14_update_with_duration_counts_as_downtime() {
    let schedule = read(
        "Ver.3.3アップデート詳細",
        "【アップデート開始日時】\n2026/10/21 07:00（JST）\nアップデートの所要時間は約5時間と予想されます。",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-10-21 07:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-10-21 12:00"))
    );
    assert_eq!(
        certainty(&maintenance.planned.end),
        Some(Certainty::Approximate)
    );
    assert!(!maintenance.evidence.is_empty());
}

#[test]
fn case15_window_only_in_title() {
    let schedule = read(
        "11/12(木) 14:00～17:00 メンテナンスのお知らせ",
        "メンテナンスを実施いたします。詳しくはゲーム内のお知らせをご覧ください。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 17:00"))
    );
}

#[test]
fn case16_title_date_of_completion_is_not_the_start() {
    let schedule = read_with(
        "10/30 メンテナンス完了のお知らせ",
        "メンテナンスが完了いたしました。",
        context("2026-10-30 18:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Completed);
    assert_eq!(maintenance.actual.start, Slot::Unspecified);
    assert_eq!(maintenance.planned.start, Slot::Unspecified);
    assert_eq!(date(&maintenance.actual.end), Some(ymd("2026-10-30")));
}

#[test]
fn case17_reference_to_past_maintenance() {
    let schedule = read(
        "9月9日メンテナンス後からのバトルの挙動について",
        "9月9日のメンテナンス以降、一部の敵の行動が変わっております。",
    );
    assert!(schedule.maintenance.is_empty(), "{}", describe(&schedule));
}

#[test]
fn case18_compensation_condition_and_24_59() {
    let schedule = read(
        "お知らせ",
        "▼補償対象\n2026/11/20 24:59（JST）までにログインした方",
    );
    assert!(schedule.maintenance.is_empty(), "{}", describe(&schedule));
    // 補償の対象の条件は期間ではない。
    assert!(schedule.periods.is_empty(), "{}", describe(&schedule));
    let schedule = read(
        "お知らせ",
        "補償は2026/11/20 24:59（JST）までにログインしてお受け取りください。",
    );
    let claims = periods(&schedule, PeriodKind::Claim);
    assert_eq!(claims.len(), 1, "{}", describe(&schedule));
    // 24:59 は翌日の 0:59。
    assert_eq!(
        instant(&claims[0].window.end),
        Some(jst("2026-11-21 00:59"))
    );
}

#[test]
fn case19_separate_windows_per_platform() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n・Android版：11月6日(金) 10:00～12:00\n・iOS版：11月6日(金) 13:00～15:00",
    );
    assert_eq!(schedule.maintenance.len(), 2, "{}", describe(&schedule));
    let android = &schedule.maintenance[0];
    assert_eq!(android.scope, named("Android版"));
    assert_eq!(
        instant(&android.planned.start),
        Some(jst("2026-11-06 10:00"))
    );
    assert_eq!(instant(&android.planned.end), Some(jst("2026-11-06 12:00")));
    let ios = &schedule.maintenance[1];
    assert_eq!(ios.scope, named("iOS版"));
    assert_eq!(instant(&ios.planned.start), Some(jst("2026-11-06 13:00")));
}

#[test]
fn case20_crossing_midnight() {
    for body in [
        "■メンテナンス日時\n11月6日(金) 23:00 ～ 11月7日(土) 2:00",
        "■メンテナンス日時\n11月6日(金) 23:00～翌2:00",
    ] {
        let schedule = read("メンテナンスのお知らせ", body);
        let maintenance = only(&schedule);
        assert_eq!(
            instant(&maintenance.planned.start),
            Some(jst("2026-11-06 23:00"))
        );
        assert_eq!(
            instant(&maintenance.planned.end),
            Some(jst("2026-11-07 02:00"))
        );
    }
}

#[test]
fn case20_hours_past_midnight_roll_over_once() {
    for (range, start) in [
        ("24:00～26:00", "2026-11-07 00:00"),
        ("24:00～02:00", "2026-11-07 00:00"),
        ("23:00～26:00", "2026-11-06 23:00"),
        ("24:30～2026/11/07 02:00", "2026-11-07 00:30"),
    ] {
        let schedule = read(
            "メンテナンスのお知らせ",
            &format!("■メンテナンス日時\n2026/11/06 {range}"),
        );
        let planned = &only(&schedule).planned;
        assert_eq!(instant(&planned.start), Some(jst(start)), "{range}");
        assert_eq!(
            instant(&planned.end),
            Some(jst("2026-11-07 02:00")),
            "{range}"
        );
    }
}

#[test]
fn case21_today_and_end_in_the_next_sentence() {
    let schedule = read_with(
        "お知らせ",
        "本日15:00より臨時メンテナンスを実施いたします。終了は17:00を予定しております。",
        context("2026-11-06 09:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-06 15:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-06 17:00"))
    );
}

#[test]
fn case22_ongoing_without_start_and_undecided_end() {
    let schedule = read(
        "【緊急】ログインできない不具合について",
        "現在、緊急メンテナンスを実施しております。終了時間は未定です。",
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(maintenance.planned.start, Slot::Unspecified);
    assert_eq!(maintenance.actual.start, Slot::Unspecified);
    assert_eq!(maintenance.planned.end, Slot::Undecided);
}

#[test]
fn case23_event_only() {
    let schedule = read(
        "ハロウィンイベント開催のお知らせ",
        "開催期間：10月30日(金) 15:00 ～ 11月6日(金) 13:59",
    );
    assert!(schedule.maintenance.is_empty(), "{}", describe(&schedule));
    let events = periods(&schedule, PeriodKind::Event);
    assert_eq!(events.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        instant(&events[0].window.start),
        Some(jst("2026-10-30 15:00"))
    );
    assert_eq!(
        instant(&events[0].window.end),
        Some(jst("2026-11-06 13:59"))
    );
    assert_eq!(events[0].label.as_deref(), Some("ハロウィンイベント"));
}

#[test]
fn a_range_split_after_the_tilde_has_only_one_start() {
    let schedule = read(
        "冬のガチャと交換所",
        "■ガチャ開催期間\n2026/12/10 12:00 ～\n2026/12/30 23:59\n\
         ■メダル交換期間\n2026/12/10 12:00 ～\n2027/01/10 23:59",
    );
    for (kind, end) in [
        (PeriodKind::Gacha, "2026-12-30 23:59"),
        (PeriodKind::Claim, "2027-01-10 23:59"),
    ] {
        let rows = periods(&schedule, kind);
        assert_eq!(rows.len(), 1, "{}", describe(&schedule));
        assert_eq!(
            instant(&rows[0].window.start),
            Some(jst("2026-12-10 12:00"))
        );
        assert_eq!(instant(&rows[0].window.end), Some(jst(end)));
    }
}

#[test]
fn reporting_a_planned_reopening_does_not_confirm_completion() {
    let schedule = read(
        "緊急メンテナンスのお詫びと補填について",
        "運営会社は本日、2026年11月3日から緊急メンテナンスが続く「空の島」のサービスを11月6日11:00頃に再開する予定だと発表した。",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        maintenance.disposition,
        Disposition::Scheduled,
        "{}",
        describe(&schedule)
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-06 11:00"))
    );
    assert!(maintenance.actual.end.value().is_none());
}

#[test]
fn completion_prefix_in_the_title_overrides_the_word_execute() {
    let schedule = read(
        "【終了】臨時メンテナンス実施",
        "○終了時間\n2026/11/05 16:00\n■実施日時\n2026/11/05 12:00 ～ 2026/11/05 16:00",
    );
    assert_eq!(
        only(&schedule).disposition,
        Disposition::Completed,
        "{}",
        describe(&schedule)
    );
}

#[test]
fn unrelated_times_do_not_schedule_another_maintenance() {
    for extra in [
        "【事前ダウンロード】\n✦事前ダウンロードの開始時間：2026年11月2日10:00（UTC+8）",
        "また、11/8および11/9の「秋祭り」につきましては、予定どおり開催いたします。",
        "10月2日より実施いたしましたアンケートにご協力いただいた皆様にお礼を配布しました。",
        "■メンテナンス終了後の通算ログイン日数\n再開時から11/12 4:59までの期間を猶予期間といたします。",
    ] {
        let schedule = read(
            "定期メンテナンスのお知らせ",
            &format!("【メンテナンス日時】\n2026年11月5日10:00 ～ 2026年11月5日13:00\n\n{extra}"),
        );
        assert_eq!(
            schedule.maintenance.len(),
            1,
            "{extra}\n{}",
            describe(&schedule)
        );
        let window = &schedule.maintenance[0].planned;
        assert_eq!(instant(&window.start), Some(jst("2026-11-05 10:00")));
        assert_eq!(instant(&window.end), Some(jst("2026-11-05 13:00")));
    }
}

#[test]
fn period_heading_keeps_its_subject_next_to_a_sale() {
    for (subject, kind) in [
        ("ガチャ", PeriodKind::Gacha),
        ("ログインボーナス", PeriodKind::Campaign),
        ("召喚の", PeriodKind::Gacha),
    ] {
        let schedule = read(
            "新登場のガチャとチケットパック販売",
            &format!(
                "◆{subject}開催期間\n2026年11月5日 12:00 ～ 11月12日 15:00まで\n\
                 ◆チケットパック販売期間\n11月5日 12:00 ～ 11月9日 18:00まで\n\
                 ◆ガチャポイント交換期間\n11月5日 12:00 ～ 11月19日 15:00まで"
            ),
        );
        for (kind, end) in [
            (kind, "2026-11-12 15:00"),
            (PeriodKind::Sale, "2026-11-09 18:00"),
            (PeriodKind::Claim, "2026-11-19 15:00"),
        ] {
            let found = periods(&schedule, kind);
            assert_eq!(found.len(), 1, "{}", describe(&schedule));
            assert_eq!(instant(&found[0].window.end), Some(jst(end)));
        }
        assert_eq!(schedule.periods.len(), 3);
    }
}

#[test]
fn period_after_launch_keeps_the_date_without_inventing_a_time() {
    let schedule = read(
        "年越しのお知らせ",
        "⭐イベント期間⭐\n2026年12月22日 正式リリース後 ～ 2027年1月6日 9:00（JST）",
    );
    assert!(schedule.maintenance.is_empty());
    let found = periods(&schedule, PeriodKind::Event);
    assert_eq!(found.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        date(&found[0].window.start).unwrap().to_string(),
        "2026-12-22"
    );
    assert_eq!(instant(&found[0].window.end), Some(jst("2027-01-06 09:00")));
}

#[test]
fn period_heading_does_not_take_the_name_of_an_unrelated_item() {
    let schedule = read(
        "夏空ガチャ開催のお知らせ",
        "■チケットパックも販売\n◆ガチャ開催期間\n11月6日 12:00 ～ 11月9日 18:00",
    );
    let draws = periods(&schedule, PeriodKind::Gacha);
    assert_eq!(draws.len(), 1, "{}", describe(&schedule));
    assert_eq!(draws[0].label.as_deref(), Some("夏空ガチャ"));
}

#[test]
fn period_does_not_start_when_a_quest_is_just_updated() {
    let schedule = read(
        "メインクエストの追加について",
        "本日、メインクエスト「船旅」に新しいステージを追加いたしました。",
    );
    assert!(schedule.periods.is_empty(), "{}", describe(&schedule));
}

#[test]
fn period_of_a_reward_in_a_note_after_completion() {
    for label in ["※お受け取り可能期間", "※お受け取り期間"] {
        let schedule = read(
            "メンテナンス完了のお知らせ",
            &format!(
                "11月5日 10:00より実施しておりましたメンテナンスは14:00に終了しました。\n\
                 ◆メンテナンスのお礼\n・花びら 10個\n{label}\n\
                 2026年11月5日 15:00 ～ 2026年11月12日 14:59まで"
            ),
        );
        let claims = periods(&schedule, PeriodKind::Claim);
        assert_eq!(claims.len(), 1, "{}", describe(&schedule));
        assert_eq!(
            instant(&claims[0].window.end),
            Some(jst("2026-11-12 14:59"))
        );
        assert_eq!(schedule.maintenance.len(), 1);
        assert_eq!(schedule.maintenance[0].disposition, Disposition::Completed);
    }
}

#[test]
fn period_of_a_limited_draw_with_an_event_qualifier() {
    for title in [
        "武器集音（イベント）「雪の杖」",
        "武器集音（コラボ）「氷の盾」",
    ] {
        let schedule = read(
            title,
            "✦開催期間✦\n2026年11月7日11:00 ～ 2026年11月21日12:59（日本標準時）",
        );
        let found = periods(&schedule, PeriodKind::Gacha);
        assert_eq!(found.len(), 1, "{}", describe(&schedule));
        assert!(periods(&schedule, PeriodKind::Event).is_empty());
    }
}

#[test]
fn period_between_decorated_headings() {
    let schedule = read(
        "新しい挑戦",
        "✦開催期間✦\n2026年11月7日11:00 ～ 2026年11月21日12:59（日本標準時）\n✦参加条件✦\nレベル5以上",
    );
    let events = periods(&schedule, PeriodKind::Event);
    assert_eq!(events.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        instant(&events[0].window.start),
        Some(jst("2026-11-07 11:00"))
    );
    assert_eq!(
        instant(&events[0].window.end),
        Some(jst("2026-11-21 12:59"))
    );
}

#[test]
fn period_of_an_event_part_or_a_confirmed_opening() {
    for body in [
        "2026年11月6日メンテナンス後より\nイベント「海の大冒険」の後編を開始いたします。",
        "2026年11月6日より、『山頂レイド』の開催が決定いたしました！",
    ] {
        let schedule = read("冒険のお知らせ", body);
        assert!(schedule.maintenance.is_empty(), "{}", describe(&schedule));
        let found = periods(&schedule, PeriodKind::Event);
        assert_eq!(found.len(), 1, "{}", describe(&schedule));
        assert_eq!(
            date(&found[0].window.start).unwrap().to_string(),
            "2026-11-06"
        );
    }
    let report = read("更新内容", "11月6日より小説の後編を開始いたします。");
    assert!(report.periods.is_empty());
}

#[test]
fn period_of_a_named_quest_with_an_explicit_start() {
    let schedule = read(
        "イベント「青空の旅」の予告",
        "2026年11月7日 13:00より、特別クエスト「山の頂へ」を開催いたします。",
    );
    let found = periods(&schedule, PeriodKind::Event);
    assert_eq!(found.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        instant(&found[0].window.start),
        Some(jst("2026-11-07 13:00"))
    );
    assert!(found[0].window.end.value().is_none());
}

#[test]
fn case24_after_maintenance_is_not_maintenance() {
    let schedule = read(
        "お知らせ",
        "メンテナンス明けより、ピックアップガチャを開催いたします。",
    );
    assert!(schedule.maintenance.is_empty(), "{}", describe(&schedule));
}

#[test]
fn case25_full_width_digits() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n２０２６年１１月１２日（木）１４：００～１７：００",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 17:00"))
    );
    // 根拠は正規化する前の原文のまま。
    let Slot::Value(start) = &maintenance.planned.start else {
        panic!()
    };
    assert_eq!(
        start.evidence[0].text,
        "２０２６年１１月１２日（木）１４：００～１７：００"
    );
}

#[test]
fn case26_year_boundary() {
    let schedule = read_with(
        "お知らせ",
        "1月5日(火) 14:00～17:00 メンテナンス",
        context("2026-12-28 12:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2027-01-05 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2027-01-05 17:00"))
    );
}

#[test]
fn case27_caution_note_is_not_ongoing() {
    let schedule = read(
        "お知らせ",
        "※メンテナンス中はゲームをプレイすることができません。",
    );
    assert!(schedule.maintenance.is_empty(), "{}", describe(&schedule));
}

#[test]
fn case28_conditions_are_not_completion() {
    for body in [
        "メンテナンスが終了した後に配布します。",
        "終了したらお知らせします",
    ] {
        let schedule = read("お知らせ", body);
        assert!(
            schedule
                .maintenance
                .iter()
                .all(|maintenance| maintenance.disposition != Disposition::Completed),
            "{body}: {}",
            describe(&schedule)
        );
    }
}

#[test]
fn case29_scope_of_negation() {
    let schedule = read("メンテナンスのお知らせ", "メンテナンスは終了していません。");
    assert_eq!(disposition(&schedule), Some(Disposition::Scheduled));
    let schedule = read("メンテナンスのお知らせ", "延長はいたしません。");
    let maintenance = only(&schedule);
    assert!(!has_extended(maintenance), "{}", describe(&schedule));
}

#[test]
fn case30_possibility_is_not_cancellation() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "状況により中止する場合があります。",
    );
    assert_eq!(disposition(&schedule), Some(Disposition::Scheduled));
}

#[test]
fn case31_before_and_after_in_any_order() {
    for body in [
        "【変更前】11月10日(火) 14:00～17:00\n【変更後】11月12日(木) 14:00～17:00",
        "【変更後】11月12日(木) 14:00～17:00\n【変更前】11月10日(火) 14:00～17:00",
    ] {
        let schedule = read("メンテナンス日程変更のお知らせ", body);
        let maintenance = only(&schedule);
        assert_eq!(
            instant(&maintenance.planned.start),
            Some(jst("2026-11-12 14:00"))
        );
        assert_eq!(
            instant(&maintenance.planned.end),
            Some(jst("2026-11-12 17:00"))
        );
        let from = rescheduled_from(maintenance).expect("変更前");
        assert_eq!(instant(&from.start), Some(jst("2026-11-10 14:00")));
    }
}

#[test]
fn case32_reserve_day_is_kept_out() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月12日(木) 14:00～17:00\n予備日：11月13日(金)",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 17:00"))
    );
    assert!(
        has_note(&schedule, "reserve_day"),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case33_reversed_times_are_not_rolled_over() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月6日 14:00～11:00",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-06 14:00"))
    );
    assert_eq!(maintenance.planned.end, Slot::Unspecified);
    assert!(
        has_note(&schedule, "reversed_range"),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn range_compares_instants_across_zones() {
    for end in ["16:00 (JST)", "07:00 (UTC)", "2026/11/06 07:00 (UTC)"] {
        let schedule = read(
            "メンテナンスのお知らせ",
            &format!("■メンテナンス日時\n2026/11/06 14:00 (JST)～{end}"),
        );
        let window = &only(&schedule).planned;
        assert_eq!(
            instant(&window.start),
            Some(jst("2026-11-06 14:00")),
            "{end}"
        );
        assert_eq!(instant(&window.end), Some(jst("2026-11-06 16:00")), "{end}");
        assert!(!has_note(&schedule, "reversed_range"), "{end}");
    }
    for end in ["16:00 (JST)", "2026/11/06 16:00 (JST)"] {
        let schedule = read(
            "メンテナンスのお知らせ",
            &format!("■メンテナンス日時\n2026/11/06 14:00 (UTC)～{end}"),
        );
        assert_eq!(only(&schedule).planned.end, Slot::Unspecified, "{end}");
        assert!(has_note(&schedule, "reversed_range"), "{end}");
    }
}

#[test]
fn case34_midnight_is_a_time() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月7日(土) 0:00～6:00",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-07 00:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-07 06:00"))
    );
}

#[test]
fn case36_time_only_line_takes_the_date_of_the_line_before() {
    // 日付だけの行の次の時刻だけの行は、前の行の日付の時刻 (投稿日の時刻にしない)。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "▼メンテナンス日時\n11月12日(木)\n14:00～17:00",
        context("2026-11-05 10:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00")),
        "{}",
        describe(&schedule)
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 17:00"))
    );
    // 日付は前の行から補ったもの。
    assert_eq!(
        certainty(&maintenance.planned.start),
        Some(Certainty::Inferred)
    );
    // 対象ごとの時刻の項目も、その前の行の日付の時刻。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "▼メンテナンス日時\n11月12日(木)\n・Android版：14:00～15:00\n・iOS版：16:00～17:00",
        context("2026-11-05 10:00"),
    );
    assert_eq!(schedule.maintenance.len(), 2, "{}", describe(&schedule));
    let android = &schedule.maintenance[0];
    assert_eq!(android.scope, named("Android版"));
    assert_eq!(
        instant(&android.planned.start),
        Some(jst("2026-11-12 14:00")),
        "{}",
        describe(&schedule)
    );
    let ios = &schedule.maintenance[1];
    assert_eq!(ios.scope, named("iOS版"));
    assert_eq!(instant(&ios.planned.start), Some(jst("2026-11-12 16:00")));
    assert_eq!(instant(&ios.planned.end), Some(jst("2026-11-12 17:00")));
    // 空行で分かれた時刻は、前の日付を受け継がない (基準の日のまま)。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "11月12日(木)にメンテナンスを予定しております。\n\n本日15:00頃より一部の機能に不具合が発生しております。",
        context("2026-11-05 10:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        date(&maintenance.planned.start),
        Some(ymd("2026-11-12")),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case40_a_maintenance_mentioned_only_as_a_boundary_is_not_a_plan() {
    // ほかの予定の境目として参照しているだけのメンテナンス (時が書かれていない) から、予定を作らない。
    let schedule = read_with(
        "ランキング「シーズン2」の開始日が決まりました",
        "シーズン2 開催期間\n2026年12月8日(火)14:00頃 ～ 次回アップデートに伴うメンテナンス開始まで",
        context("2026-11-17 17:00"),
    );
    assert!(
        schedule.maintenance.is_empty(),
        "ありもしないメンテナンスを作っている: {}",
        describe(&schedule)
    );
    // 期間の始まりは今までどおり読む。
    let periods = periods(&schedule, PeriodKind::Event);
    let period = periods
        .first()
        .unwrap_or_else(|| panic!("{}", describe(&schedule)));
    assert_eq!(instant(&period.window.start), Some(jst("2026-12-08 14:00")));
    // 時が書かれたメンテナンスの言及は、今までどおり予定にする。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "12月8日(火)14:00よりメンテナンスを実施いたします。",
        context("2026-12-01 17:00"),
    );
    assert_eq!(
        instant(&only(&schedule).planned.start),
        Some(jst("2026-12-08 14:00"))
    );
}

#[test]
fn case41_possible_dates_are_not_plans() {
    // 「実施の可能性のある日程」は確定していないので予定にせず、記録に残す。確定した日程だけを予定にする。
    let schedule = read_with(
        "セレモニーの予約ができない時間について",
        "メンテナンス作業による影響をお知らせいたします。\n【 メンテナンス作業実施の可能性のある日程 】\n・2026年12月2日(水) 13:00より20:00までのいずれかの時間\n・2026年12月3日(木) 13:00より20:00までのいずれかの時間\n※上記内容は、確定情報ではないため、実施されない場合がございます。\n【 メンテナンス作業実施が確定した日程 】\n◯2026年12月1日(火) 15:00より19:00頃まで",
        context("2026-12-01 13:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-12-01 15:00")),
        "{}",
        describe(&schedule)
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-12-01 19:00"))
    );
    assert!(
        has_note(&schedule, "possible_schedule"),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case42_a_lead_sentence_gives_the_next_value_line_its_target() {
    // `下記の日程にて…実施いたします。` のように後ろの行の時を指す文 (前置きの文) の次の日時だけの行は、
    // 項目名がなくても、その文の対象の時。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "いつもご利用いただきありがとうございます。\n下記の日程にて、定期メンテナンスを実施いたします。\n\n11月12日（木）14:00 ～ 18:00終了予定\n\nご不便をおかけしますが、よろしくお願いいたします。",
        context("2026-11-10 12:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Scheduled);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00")),
        "{}",
        describe(&schedule)
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 18:00"))
    );
    // 年は投稿日時から補ったもの。
    assert_eq!(
        certainty(&maintenance.planned.start),
        Some(Certainty::Inferred)
    );
    assert_eq!(maintenance.actual.start, Slot::Unspecified);
    // 書き方が違っても同じ時間帯。
    for body in [
        // 空行を挟まない。
        "以下の日時でメンテナンスを行います。\n11月12日(木) 14:00～18:00",
        // `以下のとおり` と箇条書きの値。
        "以下のとおりメンテナンスを実施いたします。\n・11月12日(木) 14:00～18:00",
        // 日付だけの行と時刻だけの行。
        "下記の日程でメンテナンスを行います。\n\n11月12日(木)\n14:00～18:00",
        // 前置きの文に書いた日付と、空行の後の時刻だけの行。
        "11月12日(木)に以下の時間帯でメンテナンスを実施いたします。\n\n14:00～18:00",
        // 値の行に続けて書いた挨拶 (`<br>` で 1 つの段落になる)。
        "以下の日時にてメンテナンスを実施いたします。\n11月12日(木) 14:00～18:00終了予定\nご不便をおかけしますが、ご理解のほどお願いいたします。",
    ] {
        let schedule = read_with("メンテナンスのお知らせ", body, context("2026-11-10 12:00"));
        let maintenance = only(&schedule);
        assert_eq!(
            instant(&maintenance.planned.start),
            Some(jst("2026-11-12 14:00")),
            "{body}: {}",
            describe(&schedule)
        );
        assert_eq!(
            instant(&maintenance.planned.end),
            Some(jst("2026-11-12 18:00")),
            "{body}: {}",
            describe(&schedule)
        );
    }
    // 前置きの文に書いた対象の名前は、値の行の時間帯にも付く。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "以下の日時にてiOS版のメンテナンスを実施いたします。\n\n11月12日(木) 14:00～18:00",
        context("2026-11-10 12:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.scope, named("iOS版"), "{}", describe(&schedule));
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    // 過去の報告の値の行は実際の時間帯。
    let schedule = read_with(
        "メンテナンス完了のお知らせ",
        "以下の日時にてメンテナンスを実施いたしました。\n\n11月12日(木) 14:00～18:00",
        context("2026-11-12 18:30"),
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.disposition, Disposition::Completed);
    assert_eq!(
        instant(&maintenance.actual.start),
        Some(jst("2026-11-12 14:00")),
        "{}",
        describe(&schedule)
    );
    assert_eq!(
        instant(&maintenance.actual.end),
        Some(jst("2026-11-12 18:00"))
    );
    // 終わりを述べる前置きの値の行の時刻は、終わり。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "現在実施中のメンテナンスにつきまして、以下の日時に終了を予定しております。\n\n11月12日(木) 18:00終了予定",
        context("2026-11-12 15:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.planned.start, Slot::Unspecified);
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 18:00")),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case43_lines_a_lead_sentence_does_not_govern_are_not_its_times() {
    // 前置きの文が治めない行の日時は、前置きの対象の時にしない (ありもしない予定を作らない)。
    let untimed = |title: &str, body: &str| {
        let schedule = read_with(title, body, context("2026-11-10 12:00"));
        let maintenance = only(&schedule);
        assert!(
            maintenance.planned.start == Slot::Unspecified
                && maintenance.planned.end == Slot::Unspecified
                && maintenance.actual.start == Slot::Unspecified
                && maintenance.actual.end == Slot::Unspecified,
            "{body}: {}",
            describe(&schedule)
        );
    };
    for body in [
        // 後ろの行の時を指す語がない (次の行の日時が何の時かは書かれていない)。
        "メンテナンスを実施いたします。\n\n11月12日(木) 14:00～18:00",
        // 前置きの文と値の行のあいだに、ほかの文がある。
        "以下の日時にてメンテナンスを実施いたします。\nご不便をおかけします。\n\n11月12日(木) 14:00～18:00",
        // 区切り線をまたぐ。
        "以下の日時にてメンテナンスを実施いたします。\n----------\n11月12日(木) 14:00～18:00",
        // 値の行が別のもの (予備日) を名指ししている。
        "以下の日程でメンテナンスを実施いたします。\n\n11月13日(金) 予備日",
        // 実施が決まっていない。
        "以下の日時にてメンテナンスを実施する可能性がございます。\n\n11月12日(木) 14:00～18:00",
        // 時刻だけの値の日付が、前置きの節に書かれていない (同じ文のほかの節の日付は使わず、投稿日も入れない)。
        "11月5日にお知らせしたとおり、以下の時間帯でメンテナンスを実施いたします。\n\n14:00～18:00",
    ] {
        untimed("メンテナンスのお知らせ", body);
    }
    // 見出しの下の行は、見出しが治める。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "以下の日時にてメンテナンスを実施いたします。\n\n■お詫び\n11月26日(木) 23:59まで",
        context("2026-11-10 12:00"),
    );
    assert_eq!(
        only(&schedule).planned.end,
        Slot::Unspecified,
        "{}",
        describe(&schedule)
    );
    // 前置きの文が受け持つのは 1 つの予定まで。続く日時の行 (受け取りの期限など) は前置きの時にしない。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "以下の日時にてメンテナンスを実施いたします。\n11月12日(木) 14:00～18:00\n11月26日(木) 23:59まで",
        context("2026-11-10 12:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 18:00")),
        "{}",
        describe(&schedule)
    );
    // 表のセルは、行と列の意味を読めないので前置きの値にしない。
    let schedule = read_html_with(
        "メンテナンスのお知らせ",
        "<p>以下の日時にてメンテナンスを実施いたします。</p><table><tr><td>11月12日(木) 14:00～18:00</td><td>全サーバー</td></tr></table>",
        context("2026-11-10 12:00"),
    );
    assert_eq!(
        only(&schedule).planned.start,
        Slot::Unspecified,
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case44_a_lead_sentence_for_a_period() {
    // 期間 (イベントなど) の前置きの文も同じ。
    let schedule = read_with(
        "イベント「星祭り」開催のお知らせ",
        "以下の期間で、イベント「星祭り」を開催いたします。\n\n11月12日(木)16:00 ～ 11月26日(木)14:59",
        context("2026-11-10 12:00"),
    );
    let events = periods(&schedule, PeriodKind::Event);
    assert_eq!(events.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        instant(&events[0].window.start),
        Some(jst("2026-11-12 16:00"))
    );
    assert_eq!(
        instant(&events[0].window.end),
        Some(jst("2026-11-26 14:59"))
    );
    assert!(schedule.maintenance.is_empty(), "{}", describe(&schedule));
}

#[test]
fn case45_a_section_does_not_inherit_the_deeper_heading_of_the_previous_section() {
    // 段ごとに記号を使い分けるページ (`<h3>●…</h3>` の下に `<h4>▼…</h4>`)。次の節の `<h3>●…</h3>` の下の
    // 日時を、前の節の `<h4>▼…販売を開始する商品</h4>` の販売として読まない (節の見出しの種類が決まらない
    // `…の開催予定` のとき、外側の見出しから種類を補うため)。
    let schedule = read_html_with(
        "大型アップデートのお知らせ",
        "<h4>▼新しい育成要素</h4><p>一部のキャラの上限を解放できるようになります。</p>\
         <h3>●ショップ商品の見直し</h3>\
         <h4>▼12/1(火)メンテナンス以降に販売を開始する商品</h4><p>・育成セットA (1,000円)</p>\
         <h3>●記念キャンペーンの開催予定</h3>\
         <p>12/1(火)メンテナンス後～12/15(火) 02:00まで</p>",
        context("2026-12-01 17:00"),
    );
    let ends_at = |period: &&gnn_core::schedule::Period| {
        instant(&period.window.end) == Some(jst("2026-12-15 02:00"))
    };
    assert!(
        schedule.periods.iter().any(|period| ends_at(&period)),
        "{}",
        describe(&schedule)
    );
    assert!(
        schedule
            .periods
            .iter()
            .filter(|period| ends_at(period))
            .all(|period| period.kind != PeriodKind::Sale
                && period
                    .label
                    .as_deref()
                    .is_none_or(|label| !label.contains("商品"))),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case46_a_paragraph_item_names_the_period_below_it() {
    // 段落の 1 行目の項目 (`・名前`) のあとに説明の行と日時の範囲だけの行が続くとき、その範囲を項目の
    // 期間として、項目の名前と種類で読む (外側の見出しの名前と種類にしない)。
    let schedule = read_html_with(
        "大型アップデートのお知らせ",
        "<h3>●記念キャンペーンの開催予定</h3>\
         <p>今回のアップデートを記念して、特別なキャンペーンを開催いたしました!</p>\
         <p>・記念ログインボーナス<br>内容:強化チケット×50枚<br>12/1(火)メンテナンス後～12/15(火) 02:00まで</p>\
         <p>・記念ピックアップガチャ<br>内容:10連すべてが★3確定<br>12/1(火)メンテナンス後～12/15(火) 14:00まで</p>",
        context("2026-12-01 17:00"),
    );
    let campaigns = periods(&schedule, PeriodKind::Campaign);
    let bonus = campaigns
        .iter()
        .find(|period| period.label.as_deref() == Some("記念ログインボーナス"))
        .unwrap_or_else(|| panic!("{}", describe(&schedule)));
    assert_eq!(instant(&bonus.window.end), Some(jst("2026-12-15 02:00")));
    let gacha = periods(&schedule, PeriodKind::Gacha);
    let pickup = gacha
        .iter()
        .find(|period| period.label.as_deref() == Some("記念ピックアップガチャ"))
        .unwrap_or_else(|| panic!("{}", describe(&schedule)));
    assert_eq!(instant(&pickup.window.end), Some(jst("2026-12-15 14:00")));
    // メンテナンスの後から始まるので、始まりは日付だけ (時刻は決めない)。
    assert_eq!(date(&pickup.window.start), Some(ymd("2026-12-01")));

    // 項目と日時のあいだに空行や時の項目名があれば、項目の名前では読まない。
    let schedule = read_html_with(
        "ショップのお知らせ",
        "<h3>●販売中の商品</h3>\
         <p>・記念ピックアップガチャチケット<br><br>12/1(火) 12:00～12/15(火) 14:00まで</p>\
         <p>・記念ガチャセット<br>販売期間:12/1(火) 12:00～12/8(火) 14:00まで</p>",
        context("2026-12-01 10:00"),
    );
    assert!(
        schedule.periods.iter().all(|period| period.label.as_deref()
            != Some("記念ピックアップガチャチケット")
            && period.label.as_deref() != Some("記念ガチャセット")),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case47_an_appended_note_in_a_heading_is_not_a_schedule() {
    // 見出しの末尾の書き足した日の注記 (`(追加情報:11/19)`) は、予定の日時ではない。読むと「日時だけの
    // 見出し」になり、その下の見出し (`報酬について` `特訓ガチャについて`) がその日に始まる期間になる。
    let schedule = read_html_with(
        "コラボイベント開催のお知らせ",
        "<h2>超究極クエスト「星の竜」が登場!(追加情報:11/19)</h2>\
         <p>出現期間:11/20(金)4:00～12/2(水)3:59</p>\
         <h2>「星の特訓」開催!(追加情報:11/19)</h2>\
         <h3>報酬について</h3><p>特訓のミッションを達成すると、報酬を受け取れます。</p>\
         <h3>特訓ガチャについて</h3><p>ミッションで集めたメダルで回せます。</p>",
        context("2026-11-12 12:00"),
    );
    assert!(
        schedule.periods.iter().all(|period| {
            date(&period.window.start) != Some(ymd("2026-11-19"))
                && instant(&period.window.start)
                    .is_none_or(|at| at < jst("2026-11-19 00:00") || at >= jst("2026-11-20 00:00"))
        }),
        "{}",
        describe(&schedule)
    );
    assert!(
        schedule
            .periods
            .iter()
            .any(|period| instant(&period.window.start) == Some(jst("2026-11-20 04:00"))),
        "{}",
        describe(&schedule)
    );

    // 注記を外した見出しも、その下の値の行の見出しとして読む。
    let schedule = read_html_with(
        "イベントのお知らせ",
        "<h2>イベント「星祭り」開催(追記:11/19)</h2>\
         <p>開催期間:12/10(木)12:00～12/24(木)13:59</p>",
        context("2026-11-12 12:00"),
    );
    let events = periods(&schedule, PeriodKind::Event);
    assert_eq!(events.len(), 1, "{}", describe(&schedule));
    assert_eq!(
        instant(&events[0].window.start),
        Some(jst("2026-12-10 12:00"))
    );
    assert_eq!(
        instant(&events[0].window.end),
        Some(jst("2026-12-24 13:59"))
    );
}

#[test]
fn case38_a_spaced_time_label_is_read() {
    // 日本語のお知らせは、項目名の見た目をそろえるために中に空白を入れることがある (`日 時：`)。
    // 項目名に対象の語 (`メンテナンス`) がなくても、題名がメンテナンスなら時間帯として読む。
    let schedule = read_with(
        "モグステーション メンテナンス作業のお知らせ(11/16)",
        "下記日時におきまして、モグステーションのメンテナンス作業を実施いたします。\n記\n日 時：2026年11月16日(月) 14:00より15:00頃まで\n※終了予定時刻に関しては、状況により変更する場合があります。\n内 容：システムメンテナンス作業\n対 象：モグステーションをご利用のお客様",
        context("2026-11-14 14:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-16 14:00")),
        "{}",
        describe(&schedule)
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-16 15:00"))
    );
    // 「頃まで」の終わりは推定として出す。
    assert_eq!(
        certainty(&maintenance.planned.end),
        Some(Certainty::Inferred)
    );
    // 対象の項目 (`対 象：`) は時間帯ではないので読まない。
    assert_eq!(maintenance.scope, Scope::Unknown);
}

#[test]
fn case39_a_reference_to_maintenance_time_is_not_a_window() {
    // 項目名でない `メンテナンス時` は、今までどおり前後の参照として扱う (時間帯にしない)。
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "メンテナンス時には、11月16日(月) 14:00以降ログインできません。",
        context("2026-11-14 14:00"),
    );
    assert!(
        schedule
            .maintenance
            .iter()
            .all(|maintenance| instant(&maintenance.planned.end).is_none()),
        "{}",
        describe(&schedule)
    );
}

#[test]
fn case37_end_without_a_year_far_from_the_start_is_not_resolved() {
    // 終わりの月日が始まりより前のとき、翌年に送ると約 1 年のメンテナンスになる。年の推測が外れて
    // いるので、終わりを決めない。
    let schedule = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n11月12日(木)14:00～11月1日(日)17:00",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(maintenance.planned.end, Slot::Unspecified);
    assert!(
        has_note(&schedule, "far_inferred_end"),
        "{}",
        describe(&schedule)
    );
    // 年をまたぐ期間は、今までどおり翌年の終わりで読む。
    let schedule = read(
        "年末年始キャンペーンのお知らせ",
        "12月25日(金)15:00～1月5日(火)14:59の期間、キャンペーンを開催いたします。",
    );
    let periods = periods(&schedule, PeriodKind::Campaign);
    let period = periods
        .first()
        .unwrap_or_else(|| panic!("{}", describe(&schedule)));
    assert_eq!(instant(&period.window.start), Some(jst("2026-12-25 15:00")));
    assert_eq!(instant(&period.window.end), Some(jst("2027-01-05 14:59")));
}

#[test]
fn case35_explicit_year_wins_over_wrong_weekday() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n2026年11月12日(金) 14:00～",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(
        certainty(&maintenance.planned.start),
        Some(Certainty::Explicit)
    );
    assert!(
        has_note(&schedule, "weekday_mismatch"),
        "{}",
        describe(&schedule)
    );
}

// 最小の対: 文言を少しだけ変えて結果が変わるか。

#[test]
fn pair_end_statements() {
    let completed = read(
        "お知らせ",
        "11月5日14:00より行っておりましたメンテナンスが終了しました。",
    );
    assert_eq!(disposition(&completed), Some(Disposition::Completed));
    let planned = read(
        "お知らせ",
        "11月5日14:00より行っておりますメンテナンスは17:00に終了予定です。",
    );
    assert_eq!(disposition(&planned), Some(Disposition::Scheduled));
    assert_eq!(
        instant(&planned.maintenance[0].planned.end),
        Some(jst("2026-11-05 17:00")),
        "{}",
        describe(&planned)
    );
    let not_yet = read(
        "お知らせ",
        "11月5日14:00より行っておりますメンテナンスは終了していません。",
    );
    assert_eq!(disposition(&not_yet), Some(Disposition::Scheduled));
    let condition = read(
        "お知らせ",
        "11月5日14:00より行っておりますメンテナンスが終了したら、お知らせします。",
    );
    assert_ne!(disposition(&condition), Some(Disposition::Completed));
}

#[test]
fn pair_target_changes_from_maintenance_to_sale() {
    let maintenance = read("お知らせ", "11/12からメンテを実施します。");
    assert_eq!(
        date(&only(&maintenance).planned.start),
        Some(ymd("2026-11-12"))
    );
    let sale = read("お知らせ", "11/12からショップの販売を実施します。");
    assert!(sale.maintenance.is_empty(), "{}", describe(&sale));
    let sales = periods(&sale, PeriodKind::Sale);
    assert_eq!(sales.len(), 1, "{}", describe(&sale));
    assert_eq!(date(&sales[0].window.start), Some(ymd("2026-11-12")));
}

#[test]
fn pair_adding_a_claim_deadline_does_not_change_the_window() {
    let base = "▼メンテナンス日程\n・2026/11/12(木) 14:00～17:00 終了予定";
    let plain = read("メンテナンスのお知らせ", base);
    let with_claim = read(
        "メンテナンスのお知らせ",
        &format!("{base}\n▼補填の受け取り期限\n11月19日(木)23:59まで"),
    );
    assert_eq!(plain.maintenance, with_claim.maintenance);
    assert_eq!(periods(&with_claim, PeriodKind::Claim).len(), 1);
}

#[test]
fn pair_extension_of_one_platform_keeps_the_rest() {
    let base = "■メンテナンス日時\n11月12日(木) 14:00～17:00";
    let plain = read("メンテナンスのお知らせ", base);
    assert_eq!(plain.maintenance.len(), 1);
    let schedule = read(
        "メンテナンスのお知らせ",
        &format!("{base}\n大変申し訳ございませんが、PC版のみメンテナンスを延長いたします。"),
    );
    assert_eq!(schedule.maintenance.len(), 2, "{}", describe(&schedule));
    let rest = schedule
        .maintenance
        .iter()
        .find(|maintenance| maintenance.scope == Scope::Unknown)
        .expect("対象の書かれていない件");
    assert!(!has_extended(rest));
    assert_eq!(instant(&rest.planned.end), Some(jst("2026-11-12 17:00")));
    let pc = schedule
        .maintenance
        .iter()
        .find(|maintenance| maintenance.scope == named("PC版"))
        .expect("PC版");
    assert!(has_extended(pc));
    // PC版の延長で、全体を完了にも延長にもしない。
    let schedule = read(
        "メンテナンスのお知らせ",
        &format!("{base}\nPC版のみメンテナンスが完了いたしました。"),
    );
    let rest = schedule
        .maintenance
        .iter()
        .find(|maintenance| maintenance.scope == Scope::Unknown)
        .expect("対象の書かれていない件");
    assert_eq!(
        rest.disposition,
        Disposition::Scheduled,
        "{}",
        describe(&schedule)
    );
}

#[test]
fn pair_title_window_and_completion_without_time() {
    let title = "11/12(木) 14:00～17:00 メンテナンスのお知らせ";
    let plain = read(title, "メンテナンスを実施いたします。");
    assert_eq!(disposition(&plain), Some(Disposition::Scheduled));
    let done = read(
        title,
        "先ほどメンテナンスが完了いたしました。\n----\nメンテナンスを実施いたします。",
    );
    let maintenance = only(&done);
    assert_eq!(maintenance.disposition, Disposition::Completed);
    // 題名の時間帯は予定として残る。
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
}

#[test]
fn struck_through_schedule_is_the_old_one() {
    let html =
        "<p>▼メンテナンス日時<br><s>11月10日(火) 14:00～17:00</s><br>11月12日(木) 14:00～17:00</p>";
    let schedule = read_html_with("メンテナンス日程変更のお知らせ", html, default_context());
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    let from = rescheduled_from(maintenance).expect("取り消し線の日程");
    assert_eq!(instant(&from.start), Some(jst("2026-11-10 14:00")));
}

#[test]
fn table_cells_and_plain_text_bodies_read_alike() {
    let html =
        "<table><tr><th>メンテナンス日時</th><td>11月12日(木) 14:00～17:00</td></tr></table>";
    let from_html = read_html_with("メンテナンスのお知らせ", html, default_context());
    assert_eq!(
        instant(&only(&from_html).planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    let mut extractor = gnn_schedule::Extractor::new();
    let from_text = extractor.extract(&gnn_schedule::Article {
        title: "メンテナンスのお知らせ",
        body_html: "",
        body_text: "▼メンテナンス日時\n11月12日(木) 14:00～17:00",
        context: default_context(),
    });
    assert_eq!(
        instant(&only(&from_text).planned.end),
        Some(jst("2026-11-12 17:00"))
    );
}

#[test]
fn server_time_needs_the_server_zone() {
    let body = "イベント期間：2026/10/21 12:00 (サーバー時間) ～ 2026/11/11 04:59 (JST)";
    let schedule = read("イベントのお知らせ", body);
    // サーバーの地域時刻が分からなければ、始まりは決めない。
    let events = periods(&schedule, PeriodKind::Event);
    assert_eq!(events.len(), 1, "{}", describe(&schedule));
    assert_eq!(events[0].window.start, Slot::Unspecified);
    assert!(has_note(&schedule, "server_time_unknown"));
    let mut context = default_context();
    context.server_timezone = Some(chrono_tz::Asia::Shanghai);
    let schedule = read_with("イベントのお知らせ", body, context);
    let events = periods(&schedule, PeriodKind::Event);
    assert_eq!(
        instant(&events[0].window.start),
        Some(jst("2026-10-21 13:00"))
    );
    assert_eq!(
        instant(&events[0].window.end),
        Some(jst("2026-11-11 04:59"))
    );
}

#[test]
fn daylight_saving_gaps_are_not_guessed() {
    let mut context = default_context();
    context.timezone = chrono_tz::America::New_York;
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n2026年3月8日 2:30～4:00",
        context,
    );
    let maintenance = only(&schedule);
    assert_eq!(maintenance.planned.start, Slot::Unspecified);
    assert!(has_note(&schedule, "dst_gap"), "{}", describe(&schedule));
}

#[test]
fn leap_day_without_year() {
    let schedule = read_with(
        "メンテナンスのお知らせ",
        "■メンテナンス日時\n2月29日(火) 14:00～17:00",
        context("2028-02-20 12:00"),
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2028-02-29 14:00"))
    );
}

#[test]
fn morning_and_afternoon_words() {
    let schedule = read(
        "メンテナンスのお知らせ",
        "11月12日(木)午後2時より午後5時までメンテナンスを実施いたします。",
    );
    let maintenance = only(&schedule);
    assert_eq!(
        instant(&maintenance.planned.start),
        Some(jst("2026-11-12 14:00"))
    );
    assert_eq!(
        instant(&maintenance.planned.end),
        Some(jst("2026-11-12 17:00"))
    );
}
