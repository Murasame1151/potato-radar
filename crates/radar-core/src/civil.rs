//! Civil (proleptic Gregorian) dates and Unix time, after Howard Hinnant's `days_from_civil` / `civil_from_days`.

/// Unix seconds of a date and time; no range checks.
pub(crate) fn unix(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hh * 3600 + mm * 60 + ss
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days() {
        assert_eq!([day(0), day(951_782_400), day(1_797_033_600)], ["1970-01-01", "2000-02-29", "2026-12-12"]);
        assert_eq!(unix(2026, 12, 12, 0, 0, 0), 1_797_033_600);
    }
}
