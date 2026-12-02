use std::time::{SystemTime, UNIX_EPOCH};

/// Converts days since the Unix epoch (`1970-01-01`) to a proleptic Gregorian `(year, month, day)`
/// using Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// Formats a Unix timestamp in seconds as canonical OOXML UTC `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_unix_secs_iso8601(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Returns the current UTC wall-clock time formatted as canonical OOXML `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_secs_iso8601(secs)
}

#[cfg(test)]
mod tests {
    use super::{format_unix_secs_iso8601, utc_now_iso8601};

    #[test]
    fn formats_epoch_leap_years_and_2026_timestamps() {
        assert_eq!(format_unix_secs_iso8601(0), "1970-01-01T00:00:00Z");
        // 1972-02-29T23:59:59Z (2*365 + 31 + 28 = 789 days; 789*86400 + 86399 = 68255999)
        assert_eq!(format_unix_secs_iso8601(68_255_999), "1972-02-29T23:59:59Z");
        // 2000-02-29T12:34:56Z (leap year divisible by 400: 11016 days * 86400 + 45296)
        assert_eq!(
            format_unix_secs_iso8601(11_016 * 86_400 + 12 * 3_600 + 34 * 60 + 56),
            "2000-02-29T12:34:56Z"
        );
        // 2024-02-29T00:00:00Z (1709164800)
        assert_eq!(
            format_unix_secs_iso8601(1_709_164_800),
            "2024-02-29T00:00:00Z"
        );
        // 2100-02-28T23:59:59Z and 2100-03-01T00:00:00Z (century non-leap year)
        // Days from 1970-01-01 to 2100-03-01: 47541 days (4107542400)
        assert_eq!(
            format_unix_secs_iso8601(4_107_542_399),
            "2100-02-28T23:59:59Z"
        );
        assert_eq!(
            format_unix_secs_iso8601(4_107_542_400),
            "2100-03-01T00:00:00Z"
        );
        // 2026-01-01T00:00:00Z (1767225600) and 2026-12-02T07:00:00Z (1796194800)
        assert_eq!(
            format_unix_secs_iso8601(1_767_225_600),
            "2026-01-01T00:00:00Z"
        );
        assert_eq!(
            format_unix_secs_iso8601(1_796_194_800),
            "2026-12-02T07:00:00Z"
        );
    }

    #[test]
    fn utc_now_iso8601_matches_canonical_ooxml_shape() {
        let now = utc_now_iso8601();
        let b = now.as_bytes();
        assert_eq!(b.len(), 20, "unexpected timestamp format: {now}");
        assert_eq!(b[4], b'-');
        assert_eq!(b[7], b'-');
        assert_eq!(b[10], b'T');
        assert_eq!(b[13], b':');
        assert_eq!(b[16], b':');
        assert_eq!(b[19], b'Z');
    }
}
