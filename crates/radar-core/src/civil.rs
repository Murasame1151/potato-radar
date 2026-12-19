//! Civil (proleptic Gregorian) dates and Unix time, after Howard Hinnant's `days_from_civil` / `civil_from_days`.

/// Unix seconds of a date and time; None when any component is out of range (1970..=9999, 1..=12, 1..=31, 0..=23, 0..=59, 0..=59).
pub(crate) fn unix(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> Option<i64> {
    let valid = (1970..=9999).contains(&y)
        && (1..=12).contains(&m)
        && (1..=31).contains(&d)
        && (0..=23).contains(&hh)
        && (0..=59).contains(&mm)
        && (0..=59).contains(&ss);
    if !valid {
        return None;
    }
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// YYYY-MM-DD of a Unix time.
pub(crate) fn day(unix_secs: u64) -> String {
    let z = (unix_secs / 86_400) as i64 + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + (m <= 2) as i64)
}

/// YYYY-MM-DDTHH:MM:SSZ of a Unix time.
pub(crate) fn utc_iso(unix_secs: u64) -> String {
    let rem = unix_secs % 86_400;
    format!("{}T{:02}:{:02}:{:02}Z", day(unix_secs), rem / 3600, (rem % 3600) / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days() {
        assert_eq!([day(0), day(951_782_400), day(1_797_033_600)], ["1970-01-01", "2000-02-29", "2026-12-12"]);
        assert_eq!(unix(2026, 12, 12, 0, 0, 0), Some(1_797_033_600));
        assert_eq!(utc_iso(1_797_033_600 + 3661), "2026-12-12T01:01:01Z");
    }

    #[test]
    fn unix_rejects_out_of_range_without_overflow() {
        assert_eq!(unix(1970, 1, 1, 0, 0, 0), Some(0));
        assert!(unix(9999, 12, 31, 23, 59, 59).is_some());
        assert_eq!(unix(1969, 12, 31, 23, 59, 59), None);
        assert_eq!(unix(10000, 1, 1, 0, 0, 0), None);
        assert_eq!(unix(999_999_999_999_999, 1, 1, 0, 0, 0), None);
        assert_eq!(unix(i64::MIN, 1, 1, 0, 0, 0), None);
        assert_eq!(unix(2026, 1, 1, -9_999_999_999_999_999, 0, 0), None);
        assert_eq!(unix(2026, 1, 1, 0, -1, 0), None);
        assert_eq!(unix(2026, 1, 1, 0, 0, -1), None);
        assert_eq!(unix(2026, 0, 1, 0, 0, 0), None);
        assert_eq!(unix(2026, 13, 1, 0, 0, 0), None);
        assert_eq!(unix(2026, 1, 0, 0, 0, 0), None);
        assert_eq!(unix(2026, 1, 32, 0, 0, 0), None);
    }
}
