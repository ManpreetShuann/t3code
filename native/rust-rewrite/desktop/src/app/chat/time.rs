//! Timestamps and durations as the transcript prints them.
//!
//! `format_duration` is shared/orchestrationTimingCopy.ts `formatDuration`;
//! `working_timer` is TimelineWorkGroupRows.logic.ts `formatWorkingTimerNow`;
//! `clock` honors the device clock preference in the machine’s local zone.

use std::sync::OnceLock;

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Milliseconds since the epoch of an ISO-8601 timestamp, or None when it is not one.
pub(crate) fn parse_iso_ms(iso: &str) -> Option<i64> {
    let (date, rest) = iso.split_once(['T', ' '])?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let split = rest.find(['Z', 'z', '+']).or_else(|| rest.rfind('-'));
    let (clock, zone) = match split {
        Some(at) => rest.split_at(at),
        None => (rest, ""),
    };
    let mut clock_parts = clock.split(':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let minute: i64 = clock_parts.next().unwrap_or("0").parse().ok()?;
    let seconds = clock_parts.next().unwrap_or("0");
    let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
    let second: i64 = whole.parse().ok()?;
    let millis: i64 = format!("{fraction:0<3}")[..3].parse().ok()?;
    let offset_minutes = match zone.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let digits: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            if digits.len() < 2 {
                return None;
            }
            let hours: i64 = digits[..2].parse().ok()?;
            let minutes: i64 = digits.get(2..4).map_or(Some(0), |m| m.parse().ok())?;
            let total = hours * 60 + minutes;
            if sign == '-' { -total } else { total }
        }
        _ => 0,
    };
    let days = days_from_civil(year, month, day);
    Some(((days * 24 + hour) * 60 + minute - offset_minutes) * 60_000 + second * 1_000 + millis)
}

/// The machine's offset from UTC in minutes, read once from `date +%z`.
fn local_offset_minutes() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        std::process::Command::new("date")
            .arg("+%z")
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .and_then(|text| parse_offset(text.trim()))
            .unwrap_or(0)
    })
}

fn parse_offset(text: &str) -> Option<i64> {
    let sign = match text.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let hours: i64 = text.get(1..3)?.parse().ok()?;
    let minutes: i64 = text.get(3..5)?.parse().ok()?;
    Some(sign * (hours * 60 + minutes))
}

pub(crate) fn clock_at(ms: i64, offset_minutes: i64) -> String {
    let local = ms.div_euclid(60_000) + offset_minutes;
    let minute_of_day = local.rem_euclid(24 * 60);
    let (hour, minute) = (minute_of_day / 60, minute_of_day % 60);
    let twelve = match hour % 12 {
        0 => 12,
        other => other,
    };
    format!("{twelve}:{minute:02} {}", if hour < 12 { "AM" } else { "PM" })
}

pub(crate) fn uses_24_hour_clock(preference: Option<&str>) -> bool {
    match preference {
        Some("24-hour") => true,
        Some("12-hour") => false,
        _ => {
            static FORMAT: OnceLock<bool> = OnceLock::new();
            *FORMAT.get_or_init(|| {
                std::process::Command::new("locale")
                    .arg("t_fmt")
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| String::from_utf8(output.stdout).ok())
                    .is_some_and(|format| ["%H", "%k", "%T", "%R"].iter().any(|token| format.contains(token)))
            })
        }
    }
}

pub(crate) fn clock(iso: &str, twenty_four: bool) -> String {
    let Some(ms) = parse_iso_ms(iso) else { return String::new(); };
    let zone = local_offset_minutes();
    if !twenty_four { return clock_at(ms, zone); }
    let minutes = (ms.div_euclid(60_000) + zone).rem_euclid(1440);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

pub(crate) fn format_duration(duration_ms: f64) -> String {
    if !duration_ms.is_finite() || duration_ms < 0.0 {
        return "0ms".into();
    }
    if duration_ms < 1_000.0 {
        return format!("{}ms", duration_ms.round().max(1.0) as i64);
    }
    if duration_ms < 10_000.0 {
        let tenths = (duration_ms / 100.0).round() / 10.0;
        return format!("{tenths}s");
    }
    let total = (duration_ms / 1_000.0).round() as i64;
    if total < 60 {
        return format!("{total}s");
    }
    let (hours, minutes, seconds) = (total / 3_600, (total % 3_600) / 60, total % 60);
    if hours == 0 {
        format!("{minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if seconds > 0 {
        format!("{hours}h {seconds}s")
    } else {
        format!("{hours}h")
    }
}

/// The "Working for" counter: whole seconds under a minute, then `format_duration`.
pub(crate) fn working_timer(started_iso: &str, now_ms: i64) -> String {
    let Some(started) = parse_iso_ms(started_iso) else {
        return "0s".into();
    };
    let elapsed = ((now_ms - started) / 1_000).max(0);
    if elapsed < 60 {
        format!("{elapsed}s")
    } else {
        format_duration((elapsed * 1_000) as f64)
    }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// `relativeElapsedLabel` in timestampFormat.ts: "just now", "5m ago", "3h ago", "2d ago".
pub(crate) fn relative_label(iso: &str, now_ms: i64) -> String {
    let Some(then) = parse_iso_ms(iso) else { return String::new() };
    let seconds = (now_ms - then).max(0) / 1000;
    if seconds < 60 {
        return "just now".into();
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m ago");
    }
    let hours = minutes / 60;
    if hours < 24 {
        return format!("{hours}h ago");
    }
    format!("{}d ago", hours / 24)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_timestamps_parse_with_zones_and_fractions() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_ms("2026-01-01T00:00:00.5Z"), Some(1_767_225_600_500));
        assert_eq!(
            parse_iso_ms("2026-01-01T02:00:00+02:00"),
            parse_iso_ms("2026-01-01T00:00:00Z")
        );
        assert_eq!(
            parse_iso_ms("2025-12-31T19:00:00-05:00"),
            parse_iso_ms("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(parse_iso_ms("later"), None);
    }

    #[test]
    fn clocks_use_a_twelve_hour_dial() {
        let noon = parse_iso_ms("2026-03-04T12:05:00Z").unwrap();
        assert_eq!(clock_at(noon, 0), "12:05 PM");
        assert_eq!(clock_at(noon, 60 * 5 + 30), "5:35 PM");
        let midnight = parse_iso_ms("2026-03-04T00:07:00Z").unwrap();
        assert_eq!(clock_at(midnight, 0), "12:07 AM");
        assert_eq!(clock_at(midnight, -60), "11:07 PM");
        assert_eq!(parse_offset("+0530"), Some(330));
        assert_eq!(parse_offset("-0800"), Some(-480));
    }

    #[test]
    fn durations_round_like_the_original() {
        assert_eq!(format_duration(0.0), "1ms");
        assert_eq!(format_duration(950.0), "950ms");
        assert_eq!(format_duration(2_340.0), "2.3s");
        assert_eq!(format_duration(9_999.0), "10s");
        assert_eq!(format_duration(59_500.0), "1m 0s");
        assert_eq!(format_duration(83_000.0), "1m 23s");
        assert_eq!(format_duration(3_723_000.0), "1h 2m 3s");
        assert_eq!(format_duration(3_605_000.0), "1h 5s");
        assert_eq!(format_duration(3_600_000.0), "1h");
    }

    #[test]
    fn the_working_timer_counts_whole_seconds_then_minutes() {
        let start = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        assert_eq!(working_timer("2026-01-01T00:00:00Z", start + 7_900), "7s");
        assert_eq!(working_timer("2026-01-01T00:00:00Z", start + 83_000), "1m 23s");
        assert_eq!(working_timer("2026-01-01T00:00:00Z", start - 5_000), "0s");
        assert_eq!(working_timer("nope", start), "0s");
    }

    #[test]
    fn relative_labels_follow_the_original_units() {
        let base = parse_iso_ms("2026-01-10T12:00:00Z").unwrap();
        let label = |iso: &str| relative_label(iso, base);
        assert_eq!(label("2026-01-10T11:59:30Z"), "just now");
        assert_eq!(label("2026-01-10T11:55:00Z"), "5m ago");
        assert_eq!(label("2026-01-10T09:00:00Z"), "3h ago");
        assert_eq!(label("2026-01-08T09:00:00Z"), "2d ago");
        assert_eq!(label("2026-01-11T09:00:00Z"), "just now");
        assert_eq!(label("nope"), "");
    }
}
