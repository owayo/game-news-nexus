//! 記事 (お知らせ・リリース情報の 1 件) のモデル。

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::source::Channel;

/// 投稿日時の精度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimePrecision {
    /// 日時まで分かっている。
    DateTime,
    /// 日付だけ分かっている。
    Date,
}

impl TimePrecision {
    pub fn as_str(self) -> &'static str {
        match self {
            TimePrecision::DateTime => "datetime",
            TimePrecision::Date => "date",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "datetime" => Some(TimePrecision::DateTime),
            "date" => Some(TimePrecision::Date),
            _ => None,
        }
    }
}

/// 投稿日時。日付だけのときは、その日の始まり (ソースのタイムゾーンの 0 時。[`start_of_day`]) を持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub at: DateTime<Utc>,
    pub precision: TimePrecision,
}

impl Published {
    pub fn datetime(at: DateTime<Utc>) -> Self {
        Self {
            at,
            precision: TimePrecision::DateTime,
        }
    }

    /// 日付だけの投稿日。`tz` のその日の始まり ([`start_of_day`]) を持つ。
    pub fn date(date: NaiveDate, tz: Tz) -> Self {
        Self {
            at: start_of_day(&tz, date),
            precision: TimePrecision::Date,
        }
    }
}

/// `tz` で `date` の日が始まる時刻 (その日のうちでいちばん早い時刻)。
///
/// ふつうは 0 時 (秋の切り替えで 0 時が 2 回ある日は早いほう)。春の切り替えで 0 時が欠落する日
/// (America/Santiago・America/Havana など) は、欠落のあとの最初の時刻にする (UTC の 0 時などで代えると、
/// 西経の地域では前の日の夜になって日付がずれる)。その日がまるごと欠落しているときは、欠落のあとの
/// 最初の時刻 (次の日) になる。
pub fn start_of_day<Z: TimeZone>(tz: &Z, date: NaiveDate) -> DateTime<Utc> {
    const SECONDS_PER_DAY: i64 = 24 * 60 * 60;
    let midnight = date.and_time(NaiveTime::MIN);
    if let Some(at) = tz.from_local_datetime(&midnight).earliest() {
        return at.with_timezone(&Utc);
    }
    // 0 時が欠落の中にある。地方時が 0 時に達する最初の時刻 (欠落を作った切り替えの時刻) を、秒の単位で
    // 二分探索する (切り替えは秒の単位で起きる)。時差は 1 日より小さいので、0 時を UTC として読んだ時刻の
    // 1 日前 (地方時は 0 時より前) と 1 日後 (0 時より後) で挟める。
    let reaches_midnight = |seconds: i64| {
        DateTime::from_timestamp(seconds, 0)
            .is_some_and(|at| at.with_timezone(tz).naive_local() >= midnight)
    };
    let base = midnight.and_utc().timestamp();
    let (mut before, mut after) = (base - SECONDS_PER_DAY, base + SECONDS_PER_DAY);
    while after - before > 1 {
        let middle = before + (after - before) / 2;
        if reaches_midnight(middle) {
            after = middle;
        } else {
            before = middle;
        }
    }
    DateTime::from_timestamp(after, 0).unwrap_or_else(|| midnight.and_utc())
}

/// 一覧に並べる時刻を決める。
///
/// 日時まで分かる記事はその日時。日付だけの記事は、その日のうちに初めて見つけたなら
/// 見つけた時刻、そうでなければその日の 0 時にする。架空の時刻を作らずに、
/// 同じ日の記事を見つけた順に並べるため。日時が分からない記事は見つけた時刻。
pub fn sort_time(published: Option<Published>, first_seen_at: DateTime<Utc>) -> DateTime<Utc> {
    match published {
        Some(Published {
            at,
            precision: TimePrecision::DateTime,
        }) => at,
        Some(Published {
            at,
            precision: TimePrecision::Date,
        }) => {
            if first_seen_at >= at && first_seen_at < at + Duration::days(1) {
                first_seen_at
            } else {
                at
            }
        }
        None => first_seen_at,
    }
}

/// 取得処理が作る、保存前の記事。
#[derive(Debug, Clone, PartialEq)]
pub struct EntryDraft {
    /// ソースの中で記事を見分ける値。
    pub external_id: String,
    pub title: String,
    pub url: Option<String>,
    pub published: Option<Published>,
    /// 整形済みの本文。`None` は「今回は本文を取り直していない」。
    pub body_html: Option<String>,
    pub image_url: Option<String>,
    pub note: Option<String>,
    /// 一覧で読めた値から作った署名。変わったら詳細を取り直す。
    pub list_signature: String,
}

/// 保存済みの記事の要約。一覧の表示に使う。
#[derive(Debug, Clone, PartialEq)]
pub struct EntrySummary {
    pub id: i64,
    pub source_id: String,
    pub channel: Channel,
    pub title: String,
    pub url: Option<String>,
    pub image_url: Option<String>,
    pub note: Option<String>,
    pub published: Option<Published>,
    pub first_seen_at: DateTime<Utc>,
    pub sort_at: DateTime<Utc>,
    pub read: bool,
    /// 記事から読み取った期間の種類。今日・明日の予定を読む範囲にはよらない。
    pub period_kinds: Vec<crate::schedule::PeriodKind>,
}

/// 保存済みの記事。
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub summary: EntrySummary,
    pub body_html: String,
    pub body_text: String,
    /// 記事の中身 (題名・本文・投稿日時など) が最後に変わった時刻。
    pub updated_at: DateTime<Utc>,
    /// 本文を最後に取得できた時刻 (中身が変わらなくても進む)。旧形式から取り込んだだけなら `None`。
    pub body_checked_at: Option<DateTime<Utc>>,
}

/// 一覧で読めた値から署名を作る。
pub fn list_signature(parts: &[Option<&str>]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.unwrap_or("").as_bytes());
        hasher.update([0u8]);
    }
    hex::encode(&hasher.finalize()[..12])
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn tokyo() -> Tz {
        chrono_tz::Asia::Tokyo
    }

    #[test]
    fn date_precision_uses_midnight_in_source_timezone() {
        let published = Published::date(NaiveDate::from_ymd_opt(2026, 11, 6).unwrap(), tokyo());
        assert_eq!(
            published.at,
            Utc.with_ymd_and_hms(2026, 11, 5, 15, 0, 0).unwrap()
        );
        assert_eq!(published.precision, TimePrecision::Date);
    }

    /// 春の切り替えで 0 時が欠落する日 (0 時が 1 時になる) は、欠落のあとの最初の時刻 (その日の 1 時) を
    /// 持つ (前は UTC の 0 時を使い、西経の地域では前の日の夜になって日付がずれた)。
    #[test]
    fn date_precision_starts_after_a_midnight_gap() {
        // チリは 2026-09-06 の 0 時 (UTC-4) が 1 時 (UTC-3) に、キューバは 2026-03-08 の 0 時 (UTC-5) が
        // 1 時 (UTC-4) になる。
        for (tz, (year, month, day), expected) in [
            (chrono_tz::America::Santiago, (2026, 9, 6), (9, 6, 4)),
            (chrono_tz::America::Havana, (2026, 3, 8), (3, 8, 5)),
        ] {
            let date = NaiveDate::from_ymd_opt(year, month, day).unwrap();
            let published = Published::date(date, tz);
            let (month, day, hour) = expected;
            assert_eq!(
                published.at,
                Utc.with_ymd_and_hms(year, month, day, hour, 0, 0).unwrap(),
                "{tz}"
            );
            assert_eq!(published.at.with_timezone(&tz).date_naive(), date, "{tz}");
        }
    }

    /// どの地域のどの日でも、日付だけの投稿日はその日のうちでいちばん早い時刻 (1 秒前は前の日)。
    #[test]
    fn date_precision_is_the_first_moment_of_the_day() {
        use chrono::Datelike as _;
        use chrono_tz::{Africa, America, Asia, Australia, Europe, Pacific};
        // 0 時が欠落する日がある地域 (サンティアゴ・ハバナ・アスンシオン・ベイルート・カイロ) と、
        // 0 時以外で切り替わる地域、30 分・45 分ずれる地域。
        let zones = [
            Asia::Tokyo,
            America::Santiago,
            America::Havana,
            America::Asuncion,
            Asia::Beirut,
            Africa::Cairo,
            America::New_York,
            America::St_Johns,
            Europe::London,
            Australia::Lord_Howe,
            Pacific::Chatham,
        ];
        for tz in zones {
            let mut date = NaiveDate::from_ymd_opt(2020, 1, 1).unwrap();
            while date.year() <= 2030 {
                let at = Published::date(date, tz).at;
                assert_eq!(at.with_timezone(&tz).date_naive(), date, "{tz} {date}");
                let before = (at - Duration::seconds(1)).with_timezone(&tz).date_naive();
                assert!(before < date, "{tz} {date}: {at}");
                date = date.succ_opt().unwrap();
            }
        }
    }

    #[test]
    fn sort_time_prefers_first_seen_within_the_day() {
        let published = Published::date(NaiveDate::from_ymd_opt(2026, 11, 6).unwrap(), tokyo());
        let same_day = Utc.with_ymd_and_hms(2026, 11, 6, 3, 30, 0).unwrap();
        assert_eq!(sort_time(Some(published), same_day), same_day);

        let later = Utc.with_ymd_and_hms(2026, 11, 9, 3, 30, 0).unwrap();
        assert_eq!(sort_time(Some(published), later), published.at);

        let exact = Published::datetime(Utc.with_ymd_and_hms(2026, 11, 6, 1, 0, 0).unwrap());
        assert_eq!(sort_time(Some(exact), later), exact.at);
        assert_eq!(sort_time(None, later), later);
    }

    #[test]
    fn signature_depends_on_every_part() {
        let a = list_signature(&[Some("a"), Some("b")]);
        assert_eq!(a, list_signature(&[Some("a"), Some("b")]));
        assert_ne!(a, list_signature(&[Some("ab"), None]));
        assert_ne!(a, list_signature(&[Some("a"), Some("c")]));
    }
}
