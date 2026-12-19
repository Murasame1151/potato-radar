//! Numbers and dates as the page writes them.
use super::*;

/// Thousands with a space: `117 781`.
pub fn sp(v: Option<f64>) -> String {
    int(v).replace(',', " ")
}
/// `73.08%` of a percent.
pub fn p2(v: Option<f64>) -> String {
    pct(v, 2)
}
pub fn f2(v: Option<f64>) -> String {
    v.map_or("–".into(), |v| format!("{v:.2}"))
}
/// `48%` of a 0..1 chance.
pub fn pc(v: Option<f64>) -> String {
    v.map_or("–".into(), |v| format!("{}%", (v * 100.0).round()))
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}
fn civil(z: i64) -> String {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}
/// `2026-12-17` of Unix seconds, on the machine's clock (its offset from UTC now; the tests' is 0).
pub fn local_date(secs: u64) -> String {
    static OFFSET: std::sync::LazyLock<i64> = std::sync::LazyLock::new(|| {
        if cfg!(test) {
            return 0;
        }
        // SAFETY: takes nothing
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let local = days_from_civil(t.wYear.into(), t.wMonth.into(), t.wDay.into()) * 86_400 + i64::from(t.wHour) * 3600 + i64::from(t.wMinute) * 60 + i64::from(t.wSecond);
        let utc = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        ((local - utc) as f64 / 900.0).round() as i64 * 900
    });
    civil((secs as i64 + *OFFSET).div_euclid(86_400))
}
/// `2026-12-11` or `2026-12-11T06:09:57` -> days since 1970-01-01 of its date.
fn day_number(s: &str) -> i64 {
    let n = |a: usize, b: usize| s.get(a..b).and_then(|x| x.parse().ok()).unwrap_or(0);
    days_from_civil(n(0, 4), n(5, 7), n(8, 10))
}
fn parse_day(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse().ok();
    Some(days_from_civil(n(0, 4)?, n(5, 7)?, n(8, 10)?))
}
/// The calendar date and time of a battle (`12-12 02:55`): `day` is the 06:00 game day, so 00:00–05:59 is the next day.
pub(super) fn battle_when(day: &str, t: &str) -> String {
    let early = !t.is_empty() && t < "06:00";
    let date = match (early, parse_day(day)) {
        (true, Some(d)) => civil(d + 1)[5..10].to_string(),
        _ => day.get(5..).unwrap_or("").to_string(),
    };
    if date.is_empty() { t.to_string() } else if t.is_empty() { date } else { format!("{date} {t}") }
}
/// `12-11 周五`
pub fn day_name(day: &str) -> String {
    const WEEK: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];
    // 1970-01-01 was a Thursday
    format!("{} 周{}", day.get(5..10).unwrap_or(day), WEEK[(day_number(day) + 4).rem_euclid(7) as usize])
}
/// The day key `now` counts for: a day starts at 06:00, so 04:30 is still the day before.
pub fn today(now: &str) -> String {
    let early = now.get(11..13).and_then(|h| h.parse::<u32>().ok()).is_some_and(|h| h < 6);
    civil(day_number(now) - i64::from(early))
}
/// `12-11 06:09 – 21:30`, `12-11 06:09 – 次日 02:55` (only for one day: `one_day`), `12-06 10:00 – 12-12 02:55`.
pub fn span(from: &str, to: &str, one_day: bool) -> String {
    let f = |s: &str| format!("{} {}", s.get(5..10).unwrap_or(""), s.get(11..16).unwrap_or(""));
    let end = if from.get(..10) == to.get(..10) {
        to.get(11..16).unwrap_or("").to_string()
    } else if one_day && day_number(to) - day_number(from) == 1 {
        format!("次日 {}", to.get(11..16).unwrap_or(""))
    } else {
        f(to)
    };
    format!("{} – {end}", f(from))
}
