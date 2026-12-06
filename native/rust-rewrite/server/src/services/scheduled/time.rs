//! Instants as the original writes and reads them: JavaScript's `toISOString`
//! and the scheduled-task contract's "ISO with offset" rule.

use std::time::{SystemTime, UNIX_EPOCH};

/// The current instant, injectable so tests can pin it.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
            .unwrap_or(0)
    }
}

const DAY_MS: i64 = 86_400_000;

/// `Date#toISOString` for years 0000 to 9999, the range the contract decodes
/// again; `None` beyond it, where the original has no storable next run.
pub fn iso_from_ms(ms: i64) -> Option<String> {
    let days = ms.div_euclid(DAY_MS);
    let in_day = ms.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    if !(0..=9999).contains(&year) {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        in_day / 3_600_000,
        in_day / 60_000 % 60,
        in_day / 1000 % 60,
        in_day % 1000
    ))
}

/// The contract's `isIsoWithOffset`: `YYYY-MM-DDTHH:mm[:ss[.f+]](Z|±HH:mm)`, a
/// real calendar day, and an instant in years 0000 to 9999 UTC. Returns the
/// instant in epoch milliseconds, fractions past milliseconds dropped as
/// `Date.parse` does.
pub fn parse_iso_with_offset(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = bytes.get(from..from + len)?;
        part.iter()
            .all(u8::is_ascii_digit)
            .then(|| part.iter().fold(0, |acc, b| acc * 10 + i64::from(b - b'0')))
    };
    let year = digits(0, 4)?;
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') || bytes.get(10) != Some(&b'T') {
        return None;
    }
    let month = digits(5, 2)?;
    let day = digits(8, 2)?;
    let hour = digits(11, 2)?;
    if bytes.get(13) != Some(&b':') {
        return None;
    }
    let minute = digits(14, 2)?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let mut at = 16;
    let (mut second, mut millis) = (0, 0);
    if bytes.get(at) == Some(&b':') {
        second = digits(at + 1, 2)?;
        if second > 59 {
            return None;
        }
        at += 3;
        if bytes.get(at) == Some(&b'.') {
            let start = at + 1;
            let mut end = start;
            while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
            if end == start {
                return None;
            }
            let kept = &bytes[start..end.min(start + 3)];
            millis = kept.iter().fold(0, |acc, b| acc * 10 + i64::from(b - b'0'))
                * 10_i64.pow(3 - kept.len() as u32);
            at = end;
        }
    }
    let offset_ms = match bytes.get(at) {
        Some(b'Z') if at + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) if at + 6 == bytes.len() && bytes[at + 3] == b':' => {
            let hours = digits(at + 1, 2)?;
            let minutes = digits(at + 4, 2)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let offset = (hours * 60 + minutes) * 60_000;
            if *sign == b'+' { offset } else { -offset }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    let ms = days_from_civil(year, month, day) * DAY_MS
        + hour * 3_600_000
        + minute * 60_000
        + second * 1000
        + millis
        - offset_ms;
    let year_0000 = days_from_civil(0, 1, 1) * DAY_MS;
    let year_10000 = days_from_civil(10_000, 1, 1) * DAY_MS;
    (year_0000..year_10000).contains(&ms).then_some(ms)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

// Howard Hinnant's civil calendar algorithms.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// JavaScript's `\s` and `String#trim` set.
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

pub fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_to_iso_string() {
        assert_eq!(iso_from_ms(0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            iso_from_ms(1_793_511_000_123).unwrap(),
            "2026-11-01T05:30:00.123Z"
        );
        assert_eq!(iso_from_ms(-1).unwrap(), "1969-12-31T23:59:59.999Z");
        assert!(iso_from_ms(253_402_300_800_000).is_none());
    }

    #[test]
    fn parses_the_contract_iso_with_offset() {
        let ms = parse_iso_with_offset("2026-11-01T03:00:00-05:00").unwrap();
        assert_eq!(iso_from_ms(ms).unwrap(), "2026-11-01T08:00:00.000Z");
        assert_eq!(
            parse_iso_with_offset("2026-11-01T08:00Z"),
            parse_iso_with_offset("2026-11-01T08:00:00.0009Z")
        );
        assert_eq!(
            parse_iso_with_offset("2026-11-01T08:00:00.123456Z").map(|ms| ms % 1000),
            Some(123)
        );
        for invalid in [
            "2026-02-30T00:00Z",
            "2026-13-01T00:00Z",
            "2026-11-01T24:00Z",
            "2026-11-01T08:00",
            "2026-11-01 08:00Z",
            "2026-11-01T08:00:00.Z",
            "2026-11-01T08:00.5Z",
            "26-11-01T08:00Z",
            "0000-01-01T00:00+01:00",
        ] {
            assert_eq!(parse_iso_with_offset(invalid), None, "{invalid}");
        }
        assert!(parse_iso_with_offset("2024-02-29T00:00Z").is_some());
        assert!(parse_iso_with_offset("9999-12-31T23:59:59.999Z").is_some());
    }

    #[test]
    fn trims_javascript_whitespace() {
        assert_eq!(js_trim("\u{FEFF} a b\u{3000}"), "a b");
    }
}
