//! 投稿日時の解釈。
//!
//! 本文に書かれたメンテナンスやイベントの日時は `gnn-schedule` が読む (未来の日付を前年に寄せる・
//! 0 時を日付だけとみなす、といった投稿日時向けの規則は予定には使わない)。

use std::sync::LazyLock;

use chrono::{
    DateTime, Datelike as _, Duration, FixedOffset, LocalResult, NaiveDate, NaiveDateTime,
    NaiveTime, TimeZone as _, Utc,
};
use chrono_tz::Tz;
use gnn_core::Published;
use regex::Regex;
use unicode_normalization::UnicodeNormalization as _;

/// 日時を解釈するときの前提。
#[derive(Debug, Clone, Copy)]
pub struct DateContext {
    /// タイムゾーンのない日時をどの地域時刻として読むか。
    pub tz: Tz,
    /// 年のない日付の年を決める基準。
    pub now: DateTime<Utc>,
}

/// JSON の数値の日時を読む。読み方は数字だけの文字列と同じく桁の数で決める ([`parse`])。
/// 小数は UNIX 時刻 (10 桁・13 桁) にだけ認め、秒より細かい部分は捨てる。
pub fn from_number(value: f64, ctx: DateContext) -> Option<Published> {
    // 15 桁以上はどの読み方にも当たらない (f64 で整数を正しく表せる範囲に収めるためにも先に断る)。
    if !value.is_finite() || !(1.0..1e15).contains(&value) {
        return None;
    }
    let digits = (value.trunc() as u64).to_string();
    if value.fract() != 0.0 && !matches!(digits.len(), 10 | 13) {
        return None;
    }
    from_digits(&digits, ctx)
}

/// 文字列の日時を読む。
///
/// 時差 (`+09:00`・`Z`・`UTC`・`GMT+9`・`JST` など) が書かれていればその時差で読み、なければ `ctx.tz` の
/// 地域時刻とみなす。どの時差か決められない名前 (`IST`・`BST` など) が時刻の後ろにあれば、推測せずに読まない。
/// 時刻がないもの、および時差なしで 0 時 0 分 0 秒のものは日付だけの投稿とする (日付しか持たない配信元が
/// 0 時を埋めていることが多いため)。数字だけのものは桁の数で読む (8 桁は年月日、10 桁は UNIX 時刻の秒など)。
pub fn parse(text: &str, ctx: DateContext) -> Option<Published> {
    let text: String = text.nfkc().collect();
    let text = text.trim();
    if text.is_empty() {
        return None;
    }

    if text.bytes().all(|b| b.is_ascii_digit()) {
        return from_digits(text, ctx);
    }
    if let Ok(at) =
        DateTime::parse_from_rfc3339(text).or_else(|_| DateTime::parse_from_rfc2822(text))
    {
        return Some(Published::datetime(at.with_timezone(&Utc)));
    }
    // 時刻のすぐ後ろの時差で終わる日時は、時差の前を読んでその時差で決める。
    if let Some((head, zone)) = split_zone(text) {
        let offset = match zone {
            Zone::Fixed(offset) => offset,
            // RFC 2822 の北米の時差の名前 (`PST` など) は、メールの書き方の日時でだけ読む
            // (ほかの書き方では、同じ名前が別の地域の時刻を指していることがある)。
            Zone::Mail(offset) if mail_stamp(head).is_some() => offset,
            Zone::Mail(_) | Zone::Unknown => return None,
        };
        if let Some(stamp) = whole_stamp(head) {
            return stamp.at(offset, ctx.tz);
        }
        // 日本語の書き方 (`2026年11月6日 12:00 UTC`) は、文中から探すときに時刻のすぐ後ろの時差として読む。
    } else if let Some(stamp) = whole_stamp(text) {
        return Some(stamp.local(ctx.tz));
    }
    search_japanese(text, ctx)
}

const NAIVE_DATETIME_FORMATS: &[&str] = &[
    "%Y-%m-%dT%H:%M:%S%.f",
    "%Y-%m-%dT%H:%M:%S",
    "%Y-%m-%dT%H:%M",
    "%Y-%m-%d %H:%M:%S%.f",
    "%Y-%m-%d %H:%M:%S",
    "%Y-%m-%d %H:%M",
    "%Y/%m/%d %H:%M:%S",
    "%Y/%m/%d %H:%M",
    "%Y.%m.%d %H:%M:%S",
    "%Y.%m.%d %H:%M",
];

const DATE_FORMATS: &[&str] = &[
    "%Y-%m-%d",
    "%Y/%m/%d",
    "%Y.%m.%d",
    "%m/%d/%Y",
    "%B %d, %Y",
    "%b %d, %Y",
    "%d %b %Y",
];

/// 時差を含まない日付と時刻 (書かれたままの地域時刻)。
#[derive(Debug, Clone, Copy)]
struct Stamp {
    date: NaiveDate,
    time: Option<NaiveTime>,
}

impl Stamp {
    /// `tz` の地域時刻として決める。時刻がない・0 時 0 分 0 秒なら日付だけ。夏時間の切り替えで、その地域時刻が
    /// ない (時計を進めた) か 2 回ある (時計を戻した) ときも、時刻を推測せずに日付だけにする。
    fn local(self, tz: Tz) -> Published {
        let Some(time) = self.time.filter(|time| *time != NaiveTime::MIN) else {
            return Published::date(self.date, tz);
        };
        match tz.from_local_datetime(&self.date.and_time(time)) {
            LocalResult::Single(at) => Published::datetime(at.with_timezone(&Utc)),
            LocalResult::Ambiguous(..) | LocalResult::None => Published::date(self.date, tz),
        }
    }

    /// 書かれていた時差 `offset` で決める。時差を書いた日時は 0 時 0 分でも日時のまま。時刻がなければ日付だけ
    /// (`tz` の地域時刻のその日)。
    fn at(self, offset: FixedOffset, tz: Tz) -> Option<Published> {
        let Some(time) = self.time else {
            return Some(Published::date(self.date, tz));
        };
        let at = offset
            .from_local_datetime(&self.date.and_time(time))
            .single()?;
        Some(Published::datetime(at.with_timezone(&Utc)))
    }
}

/// 数字だけで書かれた日時を、桁の数で読む。
///
/// - 8 桁は年月日 (`20261106`)、12 桁・14 桁は年月日と時刻 (`202611061200`・`20261106120000`)。時差がないので
///   `ctx.tz` の地域時刻で読む。
/// - 10 桁は UNIX 時刻の秒、13 桁はミリ秒。UNIX 時刻なら 2001 年 9 月から 2286 年 11 月までがこの桁に収まり、
///   年月日の書き方と重ならない。
/// - ほかの桁の数 (UNIX 時刻なら 2001 年 9 月より前か 2286 年 11 月より後になる数) は、何を数えたものか
///   決められないので読まない。
fn from_digits(digits: &str, ctx: DateContext) -> Option<Published> {
    let field = |from: usize, to: usize| digits.get(from..to)?.parse::<u32>().ok();
    match digits.len() {
        8 | 12 | 14 => {
            let date = NaiveDate::from_ymd_opt(
                i32::try_from(field(0, 4)?).ok()?,
                field(4, 6)?,
                field(6, 8)?,
            )?;
            let time = match digits.len() {
                8 => None,
                12 => Some(NaiveTime::from_hms_opt(field(8, 10)?, field(10, 12)?, 0)?),
                _ => Some(NaiveTime::from_hms_opt(
                    field(8, 10)?,
                    field(10, 12)?,
                    field(12, 14)?,
                )?),
            };
            Some(Stamp { date, time }.local(ctx.tz))
        }
        10 => unix_seconds(digits.parse().ok()?),
        13 => unix_seconds(digits.parse::<i64>().ok()? / 1000),
        _ => None,
    }
}

/// UNIX 時刻 (秒) を読む。10 桁 (2001 年 9 月から 2286 年 11 月まで) だけ。
fn unix_seconds(seconds: i64) -> Option<Published> {
    if !(1_000_000_000..10_000_000_000).contains(&seconds) {
        return None;
    }
    DateTime::from_timestamp(seconds, 0).map(Published::datetime)
}

/// 文字列全体が、時差のない 1 つの日時か日付の書き方に合えば読む。
fn whole_stamp(text: &str) -> Option<Stamp> {
    NAIVE_DATETIME_FORMATS
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
        .map(|naive| Stamp {
            date: naive.date(),
            time: Some(naive.time()),
        })
        .or_else(|| {
            DATE_FORMATS
                .iter()
                .find_map(|format| NaiveDate::parse_from_str(text, format).ok())
                .map(|date| Stamp { date, time: None })
        })
        .or_else(|| mail_stamp(text))
}

/// メール (RFC 2822) に似た英語の書き方 (`Thu, 05 Nov 2026 10:00:00`)。時差は含まない。
static MAIL_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:[a-z]{2,}\.?,?\s+)?",
        r"(?:(?P<day>\d{1,2})\s+(?P<month>[a-z]{3})[a-z]*\.?",
        r"|(?P<month2>[a-z]{3})[a-z]*\.?\s+(?P<day2>\d{1,2}),?)",
        r"\s+(?P<year>\d{4}),?\s+(?P<hour>\d{1,2}):(?P<minute>\d{2})(?::(?P<second>\d{2}))?$",
    ))
    .expect("regex")
});

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// メールに似た英語の書き方の日時を、時差を除いて読む。フィードに多い、RFC 2822 に沿わない書き方 (曜日の誤りや
/// 綴り・月の名前の綴り・月と日の順・1 桁の時・24 時) も読む。曜日は確かめない。
fn mail_stamp(text: &str) -> Option<Stamp> {
    let caps = MAIL_DATE.captures(text)?;
    let month = caps
        .name("month")
        .or_else(|| caps.name("month2"))?
        .as_str()
        .to_ascii_lowercase();
    let month = u32::try_from(MONTHS.iter().position(|name| *name == month)?).ok()? + 1;
    let day = caps.name("day").or_else(|| caps.name("day2"))?.as_str();
    let mut date = NaiveDate::from_ymd_opt(caps["year"].parse().ok()?, month, day.parse().ok()?)?;
    let mut hour: u32 = caps["hour"].parse().ok()?;
    // 24 時は次の日の 0 時。
    if hour == 24 {
        hour = 0;
        date = date.succ_opt()?;
    }
    let second = match caps.name("second") {
        Some(second) => second.as_str().parse().ok()?,
        None => 0,
    };
    let time = NaiveTime::from_hms_opt(hour, caps["minute"].parse().ok()?, second)?;
    Some(Stamp {
        date,
        time: Some(time),
    })
}

/// 日時の後ろに書かれた時差。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Zone {
    /// 時差が決まる (`Z`・`UTC`・`GMT+9`・`+09:00`・`JST`・`CET` など)。
    Fixed(FixedOffset),
    /// RFC 2822 の北米の時差の名前 (`EST`・`PDT` など)。メールの書き方の日時でだけ使う。
    Mail(FixedOffset),
    /// 時差の名前だが、どの時差か決められない (`IST`・`BST` など)。
    Unknown,
}

/// 時刻のすぐ後ろの時差。数の時差 (`+09:00`・`+0900`・`+09`) か、名前 (`UTC`・`GMT+9`・`JST`・`(日本時間)` など)。
static ZONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(?P<space>\s*)(?P<open>\(\s*)?(?:",
        r"(?P<sign>[+-])(?P<hour>\d{2})(?P<colon>:)?(?P<minute>\d{2})?",
        r"|(?P<name>[A-Za-z]+|日本時間)",
        r"(?:\s*(?P<nsign>[+-])\s*(?P<nhour>\d{1,2})(?::?(?P<nminute>\d{2}))?)?",
        r")(?P<close>\s*\))?",
    ))
    .expect("regex")
});

/// 時差のあとの、読み飛ばしてよい部分。数の時差のあとの名前 (`+0000 UTC`・`+0900 JST`) と、括弧の注記
/// (`+0900 (JST)`・`GMT+0900 (日本標準時)`)。
static ZONE_TRAILER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:\([^()]*\)|(?P<name>[A-Za-z]{2,5}))").expect("regex"));

/// 時刻のすぐ後ろ (`rest` の先頭) に書かれた時差を読む。時差と、時差として読んだ長さを返す。
///
/// `iso` は、時刻が `T` のあとに書かれていたか、秒まで書かれていたか。時刻に続けて `-` から書いた `-05:00`・
/// `-05` は、そのときだけ時差とみなす (`12:00-13:00` のような時間帯の終わりと取り違えないため)。
fn leading_zone(rest: &str, iso: bool) -> Option<(Zone, usize)> {
    let caps = ZONE.captures(rest)?;
    let mut end = caps.get(0)?.end();
    // 開き括弧だけなら時差を囲む括弧とみなさない。閉じ括弧だけなら、外側の括弧なので時差に含めない。
    match (caps.name("open"), caps.name("close")) {
        (Some(_), None) => return None,
        (None, Some(close)) => end = close.start(),
        _ => {}
    }
    let numeric = caps.name("sign").is_some();
    let zone = if let Some(sign) = caps.name("sign") {
        let colon = caps.name("colon").is_some();
        let minute = caps.name("minute").map(|minute| minute.as_str());
        // `+09:` のような書きかけや、数の続き (`+090`) は時差にしない。
        if (colon && minute.is_none()) || rest[end..].starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let attached = caps["space"].is_empty() && caps.name("open").is_none();
        if sign.as_str() == "-" {
            // `-05:30:00` のように秒まで続くときは、開始が秒付きでも時間帯の終わり。
            // `-05:30` だけを時差として切り出さず、RANGE_END で末尾まで読む。
            if colon
                && matches!(
                    &rest.as_bytes()[end..],
                    [b':', b'0'..=b'9', b'0'..=b'9', ..]
                )
            {
                return None;
            }
            if attached && !iso && (colon || minute.is_none()) {
                return None;
            }
        }
        Zone::Fixed(offset(sign.as_str(), &caps["hour"], minute)?)
    } else {
        let name = caps.name("name")?.as_str();
        // 名前は語の途中で切らない (`Update` などを時差にしない)。
        if rest[end..].starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return None;
        }
        match caps.name("nsign") {
            // `UTC+9`・`GMT+09:00` は、UTC からの時差。
            Some(sign) if matches!(name, "UTC" | "GMT" | "UT") => Zone::Fixed(offset(
                sign.as_str(),
                &caps["nhour"],
                caps.name("nminute").map(|minute| minute.as_str()),
            )?),
            Some(_) => return None,
            None => named_zone(name)?,
        }
    };
    if let Some(trailer) = ZONE_TRAILER.captures(&rest[end..]) {
        let len = trailer.get(0).map_or(0, |found| found.end());
        let word = trailer.name("name").is_some();
        let cut = rest[end + len..].starts_with(|c: char| c.is_ascii_alphanumeric());
        if !word || (numeric && !cut) {
            end += len;
        }
    }
    Some((zone, end))
}

/// 符号と時・分から時差を作る。実在する範囲 (-12:00 から +14:00) だけ。
fn offset(sign: &str, hour: &str, minute: Option<&str>) -> Option<FixedOffset> {
    let hour: i32 = hour.parse().ok()?;
    let minute: i32 = match minute {
        Some(minute) => minute.parse().ok()?,
        None => 0,
    };
    if minute >= 60 {
        return None;
    }
    let seconds = (hour * 60 + minute) * 60 * if sign == "-" { -1 } else { 1 };
    if !(-12 * 3600..=14 * 3600).contains(&seconds) {
        return None;
    }
    FixedOffset::east_opt(seconds)
}

/// 時差の名前を読む。名前は英大文字で書いたものだけ (`Z` は小文字も)。知らない名前 (`AM`・`EVENT` など) は
/// 時差ではない (`None`)。
fn named_zone(name: &str) -> Option<Zone> {
    let fixed = |minutes: i32| FixedOffset::east_opt(minutes * 60).map(Zone::Fixed);
    let mail = |hours: i32| FixedOffset::east_opt(hours * 3600).map(Zone::Mail);
    match name {
        "Z" | "z" | "UTC" | "GMT" | "UT" => fixed(0),
        "CET" => fixed(60),
        "CEST" | "EET" => fixed(120),
        "EEST" | "MSK" => fixed(180),
        "ICT" | "WIB" => fixed(420),
        "HKT" | "SGT" | "AWST" => fixed(480),
        "JST" | "KST" | "日本時間" => fixed(540),
        "ACST" => fixed(570),
        "AEST" => fixed(600),
        "ACDT" => fixed(630),
        "AEDT" => fixed(660),
        "NZST" => fixed(720),
        "NZDT" => fixed(780),
        "HST" => fixed(-600),
        "AKST" => fixed(-540),
        "AKDT" => fixed(-480),
        // RFC 2822 の北米の時差。ほかの地域の時刻にも同じ名前がある (`PST` はフィリピン、`CST` は中国など)。
        "EDT" => mail(-4),
        "EST" | "CDT" => mail(-5),
        "CST" | "MDT" => mail(-6),
        "MST" | "PDT" => mail(-7),
        "PST" => mail(-8),
        // 地域によって時差が違う名前 (`IST` はインド・アイルランド・イスラエル、`BST` は英国の夏時間とバングラデシュ)。
        "IST" | "BST" | "AST" | "ADT" | "GST" | "SST" => Some(Zone::Unknown),
        _ => None,
    }
}

/// 時刻 (`12:00`・`12:00:30`・`12:00:30.123`)。
static TIME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d{1,2}:\d{2}(?::\d{2}(?:[.,]\d+)?)?").expect("regex"));

/// 時刻のすぐ後ろの時差で終わる日時を、時差の前と時差に分ける。
fn split_zone(text: &str) -> Option<(&str, Zone)> {
    TIME.find_iter(text).find_map(|time| {
        let iso =
            text[..time.start()].ends_with(['T', 't']) || time.as_str().matches(':').count() == 2;
        let (zone, len) = leading_zone(&text[time.end()..], iso)?;
        text[time.end() + len..]
            .trim()
            .is_empty()
            .then_some((&text[..time.end()], zone))
    })
}

// 「分」「秒」も時刻に含め、直後の時差を読み始める位置をそろえる。
// 「9時05」のように「分」を省く書き方は、従来どおり分が 2 桁のときだけ読む。
const CLOCK: &str = concat!(
    r"(?P<hour>\d{1,2})\s*(?:",
    r"時\s*(?P<jp_minute>\d{1,2})\s*分(?:\s*(?P<jp_second>\d{1,2})\s*秒)?",
    r"|[:時]\s*(?P<minute>\d{2})(?::(?P<second>\d{2})(?:[.,]\d+)?)?)",
);

fn date_with_time(date: &str, separator: &str) -> Regex {
    let weekday = r"(?:\s*[(（][^)）]{1,4}[)）])?";
    Regex::new(&format!(r"{date}{weekday}(?:{separator}{CLOCK})?")).expect("regex")
}

static FULL_DATE: LazyLock<Regex> = LazyLock::new(|| {
    date_with_time(
        r"(?P<year>\d{4})\s*[年/.\-]\s*(?P<month>\d{1,2})\s*[月/.\-]\s*(?P<day>\d{1,2})\s*日?",
        r"(?:\s*|(?P<t>T))",
    )
});

static MONTH_DAY: LazyLock<Regex> = LazyLock::new(|| {
    date_with_time(
        r"(?P<month>\d{1,2})\s*[月/]\s*(?P<day>\d{1,2})\s*日?",
        r"\s*",
    )
});

/// 文中で見つけた日付 (と時刻)。
struct Found {
    stamp: Stamp,
    /// 見つけた部分の終わり。
    end: usize,
    /// 時刻が `T` のあとに書かれていたか、秒まで書かれていたか ([`leading_zone`])。
    iso: bool,
}

/// 「2026年11月6日(木) 12:00」「11月6日」のような書き方を文中から探す。
fn find_japanese(text: &str, ctx: DateContext) -> Option<Found> {
    let (caps, date) = match FULL_DATE.captures(text) {
        Some(caps) => {
            let date = NaiveDate::from_ymd_opt(
                caps["year"].parse().ok()?,
                caps["month"].parse().ok()?,
                caps["day"].parse().ok()?,
            )?;
            (caps, date)
        }
        None => {
            let caps = MONTH_DAY.captures(text)?;
            let date = infer_year(caps["month"].parse().ok()?, caps["day"].parse().ok()?, ctx)?;
            (caps, date)
        }
    };
    let time = caps
        .name("hour")
        .zip(caps.name("minute").or_else(|| caps.name("jp_minute")))
        .and_then(|(hour, minute)| {
            let second = match caps.name("second").or_else(|| caps.name("jp_second")) {
                Some(second) => second.as_str().parse().ok()?,
                None => 0,
            };
            NaiveTime::from_hms_opt(
                hour.as_str().parse().ok()?,
                minute.as_str().parse().ok()?,
                second,
            )
        });
    Some(Found {
        stamp: Stamp { date, time },
        end: caps.get(0)?.end(),
        iso: caps.name("t").is_some() || caps.name("second").is_some(),
    })
}

/// 時間帯の終わりの時刻 (`12:00〜15:00 UTC` の `〜15:00`)。
static RANGE_END: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"^\s*[~〜\-–—―]\s*{CLOCK}")).expect("regex"));

/// 文中の日本語の書き方の日時を読む (最後の手段)。時刻のすぐ後ろ (時間帯ならその終わりの時刻のすぐ後ろ) に
/// 時差が書かれていればその時差で読み、どの時差か決められない名前なら推測せずに読まない。
fn search_japanese(text: &str, ctx: DateContext) -> Option<Published> {
    let found = find_japanese(text, ctx)?;
    let rest = &text[found.end..];
    let zone = leading_zone(rest, found.iso).or_else(|| {
        let range = RANGE_END
            .find(rest)
            .filter(|_| found.stamp.time.is_some())?;
        leading_zone(&rest[range.end()..], found.iso)
    });
    match zone {
        Some((Zone::Fixed(offset), _)) => found.stamp.at(offset, ctx.tz),
        Some((Zone::Mail(_) | Zone::Unknown, _)) => None,
        None => Some(found.stamp.local(ctx.tz)),
    }
}

/// 年のない日付の年を決める。今日より 31 日以上先になるなら前年とみなす。
fn infer_year(month: u32, day: u32, ctx: DateContext) -> Option<NaiveDate> {
    let today = ctx.now.with_timezone(&ctx.tz).date_naive();
    let date = NaiveDate::from_ymd_opt(today.year(), month, day)?;
    if date > today + Duration::days(31) {
        NaiveDate::from_ymd_opt(today.year() - 1, month, day)
    } else {
        Some(date)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gnn_core::TimePrecision;
    use pretty_assertions::assert_eq;

    fn ctx() -> DateContext {
        DateContext {
            tz: chrono_tz::Asia::Tokyo,
            now: Utc.with_ymd_and_hms(2026, 11, 6, 3, 0, 0).unwrap(),
        }
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    #[test]
    fn keeps_explicit_offsets() {
        // 元の Python 実装はタイムゾーンを捨てていたため 9 時間ずれていた。
        let published = parse("2026-11-04T05:18:00+00:00", ctx()).unwrap();
        assert_eq!(published, Published::datetime(utc(2026, 11, 4, 5, 18)));
        let published = parse("2026-09-03T09:08:00.000Z", ctx()).unwrap();
        assert_eq!(published.at, utc(2026, 9, 3, 9, 8));
        let published = parse("Fri, 06 Nov 2026 10:00:00 +0900", ctx()).unwrap();
        assert_eq!(published.at, utc(2026, 11, 6, 1, 0));
    }

    #[test]
    fn reads_naive_values_in_source_timezone() {
        assert_eq!(
            parse("2026-11-04 14:00:00", ctx()).unwrap().at,
            utc(2026, 11, 4, 5, 0)
        );
        assert_eq!(
            parse("2026/11/04 14:00", ctx()).unwrap().at,
            utc(2026, 11, 4, 5, 0)
        );
        assert_eq!(
            parse("２０２６年１１月４日 14:30", ctx()).unwrap().at,
            utc(2026, 11, 4, 5, 30)
        );
        assert_eq!(
            parse("2026.11.04(水) 9時05", ctx()).unwrap().at,
            utc(2026, 11, 4, 0, 5)
        );
    }

    #[test]
    fn date_only_values_have_date_precision() {
        for text in [
            "2026/10/27",
            "2026-11-06T00:00:00",
            "2026-11-05 00:00",
            "2026年10月27日",
            "2026年10月27日 0:00",
        ] {
            let published = parse(text, ctx()).unwrap();
            assert_eq!(published.precision, TimePrecision::Date, "{text}");
        }
        assert_eq!(
            parse("2026/10/27", ctx()).unwrap().at,
            utc(2026, 10, 26, 15, 0)
        );
    }

    #[test]
    fn infers_year_for_month_day() {
        assert_eq!(parse("11月5日", ctx()).unwrap().at, utc(2026, 11, 4, 15, 0));
        // 今日より 1 か月以上先の日付は前年の投稿とみなす。
        assert_eq!(
            parse("12月25日", ctx()).unwrap().at,
            utc(2025, 12, 24, 15, 0)
        );
        assert_eq!(
            parse("お知らせ 11/02(月) 12:00 更新", ctx()).unwrap().at,
            utc(2026, 11, 2, 3, 0)
        );
    }

    #[test]
    fn reads_offsets_written_after_the_time() {
        // 時刻の後ろの時差 (`UTC`・`Z`・コロンのない数・秒のない時刻のあとの数) を捨てて、ソースの地域時刻で読まない。
        for (text, expected) in [
            ("2026-11-06 03:00:00 UTC", utc(2026, 11, 6, 3, 0)),
            ("2026-11-06 03:00:00 +0000 UTC", utc(2026, 11, 6, 3, 0)),
            ("2026-11-05T20:00:00.000+0000", utc(2026, 11, 5, 20, 0)),
            ("2026-11-06T12:00+09:00", utc(2026, 11, 6, 3, 0)),
            ("2026-11-06T03:00Z", utc(2026, 11, 6, 3, 0)),
            ("2026-11-06 12:00:00+09", utc(2026, 11, 6, 3, 0)),
            ("2026/11/06 03:00 GMT", utc(2026, 11, 6, 3, 0)),
            ("2026-11-06 12:00:00 GMT+9", utc(2026, 11, 6, 3, 0)),
            ("2026/11/05 22:00 -05:00", utc(2026, 11, 6, 3, 0)),
            ("Thu, 05 Nov 2026 03:00:00 UTC", utc(2026, 11, 5, 3, 0)),
            (
                "Fri Nov 06 2026 12:00:00 GMT+0900 (日本標準時)",
                utc(2026, 11, 6, 3, 0),
            ),
            ("2026年11月6日 3:00 (UTC)", utc(2026, 11, 6, 3, 0)),
            ("2026年11月6日(金) 12:00(JST) 更新", utc(2026, 11, 6, 3, 0)),
            ("2026年11月6日 12:00(日本時間)", utc(2026, 11, 6, 3, 0)),
            ("11/06(金) 12:00 JST", utc(2026, 11, 6, 3, 0)),
            // 時間帯の後ろの時差は、始まりの時刻にも当てはめる。
            ("2026/11/06 03:00〜05:00 UTC", utc(2026, 11, 6, 3, 0)),
            ("2026/11/06 03:00:00-05:30:00 UTC", utc(2026, 11, 6, 3, 0)),
            ("2026/11/06 03:00:00〜05:30:00 UTC", utc(2026, 11, 6, 3, 0)),
            ("2026/11/06 03:00:00-05:30", utc(2026, 11, 6, 8, 30)),
            ("2026-11-06T03:00:00-05:30", utc(2026, 11, 6, 8, 30)),
            ("公開 2026/11/06 03:00:00-05:30:15", utc(2026, 11, 5, 18, 0)),
            ("2026年11月6日 3:00 - 5:00 (UTC)", utc(2026, 11, 6, 3, 0)),
            (
                "公開 2026-11-06T12:00:00+09:00[Asia/Tokyo]",
                utc(2026, 11, 6, 3, 0),
            ),
            // 今まで読めていた書き方。
            ("2026-11-06 12:00:00+0900", utc(2026, 11, 6, 3, 0)),
            ("2026-11-06 12:00:00 +0900", utc(2026, 11, 6, 3, 0)),
            ("2026/11/06 12:00:00 +0900", utc(2026, 11, 6, 3, 0)),
            ("2026-11-05 22:00:00-0500", utc(2026, 11, 6, 3, 0)),
        ] {
            let published = parse(text, ctx()).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(published, Published::datetime(expected), "{text}");
        }
        // 時差を書いた日時は、0 時 0 分でも日付だけにしない。
        assert_eq!(
            parse("2026-11-06 00:00 UTC", ctx()),
            Some(Published::datetime(utc(2026, 11, 6, 0, 0)))
        );
    }

    #[test]
    fn reads_offsets_after_japanese_minutes_and_seconds() {
        for (text, expected) in [
            (
                "2026年11月6日(金) 3時00分 (UTC) 更新",
                utc(2026, 11, 6, 3, 0),
            ),
            ("１１月６日 ０時０分 ＵＴＣ", utc(2026, 11, 6, 0, 0)),
            (
                "公開 11/06 3時5分9秒 UTC",
                utc(2026, 11, 6, 3, 5) + Duration::seconds(9),
            ),
            ("2026年11月6日 3時00分〜5時30分 UTC", utc(2026, 11, 6, 3, 0)),
        ] {
            assert_eq!(
                parse(text, ctx()),
                Some(Published::datetime(expected)),
                "{text}"
            );
        }
    }

    #[test]
    fn does_not_guess_offsets_after_japanese_minutes() {
        assert_eq!(parse("11月6日 3時00分 IST", ctx()), None);
        assert_eq!(parse("2026年11月6日 3時00分～5時00分 (BST)", ctx()), None);
        assert_eq!(
            parse("11月6日 3時00分 更新 UTC", ctx()),
            Some(Published::datetime(utc(2026, 11, 5, 18, 0)))
        );
    }

    #[test]
    fn does_not_guess_unknown_offsets() {
        // どの時差か決められない名前 (`IST` はインド・アイルランド・イスラエル、`PST` はフィリピンの時刻にも
        // 使われる) のあとの時刻は、推測せずに読まない。
        for text in [
            "2026-11-06 03:00:00 PST",
            "2026-11-06T03:00:00 IST",
            "2026年11月6日 12:00 BST 更新",
            "2026/11/06 12:00〜15:00 PDT",
        ] {
            assert_eq!(parse(text, ctx()), None, "{text}");
        }
        // 時差が決まる名前は読む。時差の名前ではない語 (`EVENT`・`West`) は時差にしない。
        assert_eq!(
            parse("2026-11-06 04:00 CET", ctx()),
            Some(Published::datetime(utc(2026, 11, 6, 3, 0)))
        );
        assert_eq!(
            parse("2026年11月6日 12:00 EVENT", ctx()),
            Some(Published::datetime(utc(2026, 11, 6, 3, 0)))
        );
        assert_eq!(
            parse("11/06 12:00 West", ctx()),
            Some(Published::datetime(utc(2026, 11, 6, 3, 0)))
        );
        // 時間帯 (`12:00-13:00`) の後ろの時刻や、時刻の後ろの語を時差と取り違えない。
        assert_eq!(
            parse("2026/11/06 12:00-13:00", ctx()).unwrap().at,
            utc(2026, 11, 6, 3, 0)
        );
        assert_eq!(
            parse("2026/11/06 12:00 更新", ctx()).unwrap().at,
            utc(2026, 11, 6, 3, 0)
        );
        // 時差が日付と離れて書かれていれば、今までどおり日付を読む。
        assert_eq!(
            parse("2026年11月6日 更新 12:00 UTC", ctx()),
            Some(Published::date(
                NaiveDate::from_ymd_opt(2026, 11, 6).unwrap(),
                chrono_tz::Asia::Tokyo
            ))
        );
        // メールの書き方の日時では、RFC 2822 の北米の時差の名前を読む (曜日が違っても読む)。
        assert_eq!(
            parse("Wednesday, 05 November 2026 10:00:00 PST", ctx()),
            Some(Published::datetime(utc(2026, 11, 5, 18, 0)))
        );
    }

    #[test]
    fn reads_loose_mail_dates() {
        // フィードに多い、RFC 2822 に沿わない書き方 (曜日の誤り・月の名前の綴り・1 桁の時・24 時)。
        for (text, expected) in [
            ("Wed, 05 Nov 2026 10:00:00 +0900", utc(2026, 11, 5, 1, 0)),
            (
                "Thursday, 05 November 2026 10:00:00 +0900",
                utc(2026, 11, 5, 1, 0),
            ),
            ("Thu, 5 Nov 2026 9:05:00 +0900", utc(2026, 11, 5, 0, 5)),
            ("Nov 05 2026 10:00:00 +0900", utc(2026, 11, 5, 1, 0)),
            ("Thu, 05 Nov 2026 24:30:00 +0900", utc(2026, 11, 5, 15, 30)),
            ("Thu, 05 Nov 2026 10:00:00 JST", utc(2026, 11, 5, 1, 0)),
            // 時差がなければソースの地域時刻で読む。
            ("Thu, 05 Nov 2026 10:00:00", utc(2026, 11, 5, 1, 0)),
        ] {
            assert_eq!(
                parse(text, ctx()),
                Some(Published::datetime(expected)),
                "{text}"
            );
        }
    }

    #[test]
    fn does_not_guess_times_skipped_or_repeated_by_daylight_saving() {
        let new_york = DateContext {
            tz: chrono_tz::America::New_York,
            now: utc(2026, 11, 6, 3, 0),
        };
        let date = |m, d| {
            Published::date(
                NaiveDate::from_ymd_opt(2026, m, d).unwrap(),
                chrono_tz::America::New_York,
            )
        };
        // 2026-03-08 は 2:00 から 3:00 に飛ぶ (2:30 はない)。2026-11-01 は 1:00 台が 2 回ある。
        // どちらも時刻を決めず、日付だけにする (UTC として読むと、日付まで前の日になる)。
        for (text, expected) in [
            ("2026-03-08 02:30", date(3, 8)),
            ("2026年3月8日 2:30", date(3, 8)),
            ("2026-11-01 01:30:00", date(11, 1)),
            ("11月1日 1:30", date(11, 1)),
        ] {
            assert_eq!(parse(text, new_york), Some(expected), "{text}");
        }
        // 切り替えの前後の時刻は、その日の時差で読む。
        assert_eq!(
            parse("2026-03-08 03:30", new_york),
            Some(Published::datetime(utc(2026, 3, 8, 7, 30)))
        );
    }

    #[test]
    fn reads_digit_only_dates_by_their_length() {
        let date = Published::date(
            NaiveDate::from_ymd_opt(2026, 11, 6).unwrap(),
            chrono_tz::Asia::Tokyo,
        );
        assert_eq!(parse("20261106", ctx()), Some(date));
        assert_eq!(
            parse("202611061200", ctx()),
            Some(Published::datetime(utc(2026, 11, 6, 3, 0)))
        );
        assert_eq!(
            parse("20261106120030", ctx()).unwrap().at,
            utc(2026, 11, 6, 3, 0) + Duration::seconds(30)
        );
        // 14 桁を UNIX 時刻 (ミリ秒) として 2612 年にしない。日付として正しくなければ読まない。
        assert_eq!(parse("20261340120000", ctx()), None);
        assert_eq!(parse("123456789", ctx()), None);
    }

    #[test]
    fn reads_unix_numbers() {
        assert_eq!(
            parse("1792983616", ctx()).unwrap().at.timestamp(),
            1_792_983_616
        );
        assert_eq!(
            from_number(1_792_983_616_000.0, ctx())
                .unwrap()
                .at
                .timestamp(),
            1_792_983_616
        );
        assert_eq!(
            parse("1792983616000", ctx()),
            from_number(1_792_983_616.0, ctx())
        );
        assert_eq!(from_number(0.0, ctx()), None);
        // 8 桁の数は文字列と同じく年月日。UNIX 時刻 (1970 年) にしない。
        assert_eq!(from_number(20_261_106.0, ctx()), parse("20261106", ctx()));
        // UNIX 時刻らしくない数 (1970 年代・2286 年より後) と、小数の年月日は読まない。
        assert_eq!(from_number(123_456_789.0, ctx()), None);
        assert_eq!(from_number(99_999_999_999.0, ctx()), None);
        assert_eq!(from_number(20_261_106.5, ctx()), None);
        assert_eq!(parse("0123456789", ctx()), None);
        assert_eq!(parse("not a date", ctx()), None);
        assert_eq!(parse("", ctx()), None);
    }
}
