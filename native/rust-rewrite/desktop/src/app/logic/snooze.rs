//! Snooze presets, wake labels and custom snooze, ported from
//! `packages/client-runtime/src/state/threadSettled.ts`. Local time is an injected fixed UTC
//! offset, so a DST change between now and the wake is not modelled.

pub(crate) const INDEFINITE_SNOOZE_UNTIL: &str = "9999-12-31T23:59:59.000Z";
const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Day {
    Today,
    Tomorrow,
    Weekday(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PresetSetting {
    After { minutes: i64 },
    At { day: Day, hour: u8, minute: u8 },
}

pub(crate) const DEFAULT_PRESETS: [PresetSetting; 5] = [
    PresetSetting::After { minutes: 60 },
    PresetSetting::After { minutes: 180 },
    PresetSetting::At { day: Day::Today, hour: 18, minute: 0 },
    PresetSetting::At { day: Day::Tomorrow, hour: 9, minute: 0 },
    PresetSetting::At { day: Day::Weekday(1), hour: 9, minute: 0 },
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Preset {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) when_label: String,
    pub(crate) snoozed_until: i64,
}

/// A clock reading: unix milliseconds plus the local offset east of UTC in minutes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Clock {
    pub(crate) now_ms: i64,
    pub(crate) offset_minutes: i64,
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

impl Clock {
    fn local_ms(self, utc_ms: i64) -> i64 {
        utc_ms + self.offset_minutes * MINUTE_MS
    }

    fn local_day(self, utc_ms: i64) -> i64 {
        self.local_ms(utc_ms).div_euclid(DAY_MS)
    }

    /// Sunday is 0, as in JavaScript's `getDay`.
    fn weekday(self, utc_ms: i64) -> i64 {
        (self.local_day(utc_ms) + 4).rem_euclid(7)
    }

    fn at_local(self, day: i64, hour: i64, minute: i64) -> i64 {
        day * DAY_MS + (hour * 60 + minute) * MINUTE_MS - self.offset_minutes * MINUTE_MS
    }

    pub(crate) fn local_date(self, utc_ms: i64) -> String {
        let (y, m, d) = civil_from_days(self.local_day(utc_ms));
        format!("{y:04}-{m:02}-{d:02}")
    }

    pub(crate) fn local_time(self, utc_ms: i64) -> String {
        let minutes = self.local_ms(utc_ms).rem_euclid(DAY_MS) / MINUTE_MS;
        format!("{:02}:{:02}", minutes / 60, minutes % 60)
    }

    fn time_label(self, utc_ms: i64) -> String {
        let minutes = self.local_ms(utc_ms).rem_euclid(DAY_MS) / MINUTE_MS;
        let (hour, minute) = (minutes / 60, minutes % 60);
        let twelve = if hour % 12 == 0 { 12 } else { hour % 12 };
        format!("{twelve}:{minute:02} {}", if hour < 12 { "AM" } else { "PM" })
    }
}

pub(crate) const WEEKDAYS: [&str; 7] = [
    "Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday",
];

/// The wall clock with the machine's current UTC offset (zero where the platform gives none).
pub(crate) fn system_clock() -> Clock {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    #[cfg(unix)]
    let offset_minutes = {
        // SAFETY: localtime_r only writes the zeroed struct we hand it.
        let seconds = (now_ms / 1_000) as libc::time_t;
        let mut parts: libc::tm = unsafe { std::mem::zeroed() };
        let filled = unsafe { libc::localtime_r(&seconds, &mut parts) };
        if filled.is_null() { 0 } else { i64::from(parts.tm_gmtoff) / 60 }
    };
    #[cfg(not(unix))]
    let offset_minutes = 0;
    Clock { now_ms, offset_minutes }
}

pub(crate) const MAX_PRESET_MINUTES: i64 = 30 * 24 * 60;
pub(crate) const MAX_PRESETS: usize = 8;

fn parse_setting(entry: &serde_json::Value) -> Option<PresetSetting> {
    match entry.get("kind")?.as_str()? {
        "after" => {
            let minutes = entry.get("minutes")?.as_i64()?;
            (1..=MAX_PRESET_MINUTES)
                .contains(&minutes)
                .then_some(PresetSetting::After { minutes })
        }
        "at" => {
            let day = match entry.get("day")?.as_str()? {
                "today" => Day::Today,
                "tomorrow" => Day::Tomorrow,
                name => Day::Weekday(
                    WEEKDAYS.iter().position(|day| day.eq_ignore_ascii_case(name))? as u8,
                ),
            };
            let (hour, minute) = parse_time(entry.get("time")?.as_str()?)?;
            if hour > 23 || minute > 59 {
                return None;
            }
            Some(PresetSetting::At { day, hour: hour as u8, minute: minute as u8 })
        }
        _ => None,
    }
}

/// The `snoozePresets` setting: an invalid or oversized list falls back to the defaults.
pub(crate) fn presets_from_settings(settings: &serde_json::Value) -> Vec<PresetSetting> {
    let Some(entries) = settings.get("snoozePresets").and_then(serde_json::Value::as_array) else {
        return DEFAULT_PRESETS.to_vec();
    };
    let parsed: Option<Vec<PresetSetting>> = entries.iter().map(parse_setting).collect();
    match parsed {
        Some(parsed) if parsed.len() <= MAX_PRESETS => parsed,
        _ => DEFAULT_PRESETS.to_vec(),
    }
}

pub(crate) fn preset_id(setting: PresetSetting) -> String {
    match setting {
        PresetSetting::After { minutes } => format!("after:{minutes}"),
        PresetSetting::At { day, hour, minute } => {
            let day = match day {
                Day::Today => "today".to_owned(),
                Day::Tomorrow => "tomorrow".to_owned(),
                Day::Weekday(index) => WEEKDAYS[usize::from(index) % 7].to_lowercase(),
            };
            format!("at:{day}:{hour:02}:{minute:02}")
        }
    }
}

fn duration_label(minutes: i64) -> String {
    let (count, unit) = if minutes % (24 * 60) == 0 {
        (minutes / (24 * 60), "day")
    } else if minutes % 60 == 0 {
        (minutes / 60, "hour")
    } else {
        (minutes, "minute")
    };
    format!("In {count} {unit}{}", if count == 1 { "" } else { "s" })
}

pub(crate) fn resolve_preset(setting: PresetSetting, clock: Clock) -> Option<Preset> {
    let now = clock.now_ms;
    let (label, wake, names_day) = match setting {
        PresetSetting::After { minutes } => {
            (duration_label(minutes), now + minutes * MINUTE_MS, false)
        }
        PresetSetting::At { day, hour, minute } => {
            let ahead = match day {
                Day::Today => 0,
                Day::Tomorrow => 1,
                Day::Weekday(index) => {
                    let gap = (i64::from(index) - clock.weekday(now)).rem_euclid(7);
                    if gap == 0 { 7 } else { gap }
                }
            };
            let wake = clock.at_local(
                clock.local_day(now) + ahead,
                i64::from(hour),
                i64::from(minute),
            );
            if wake <= now {
                return None;
            }
            let label = if ahead == 0 {
                match hour {
                    0..=11 => "This morning",
                    12..=16 => "This afternoon",
                    _ => "This evening",
                }
                .to_owned()
            } else if ahead == 1 {
                "Tomorrow".to_owned()
            } else {
                match day {
                    Day::Weekday(1) => "Next week".to_owned(),
                    Day::Weekday(index) if ahead == 7 => {
                        format!("Next {}", WEEKDAYS[usize::from(index) % 7])
                    }
                    Day::Weekday(index) => WEEKDAYS[usize::from(index) % 7].to_owned(),
                    _ => String::new(),
                }
            };
            let names_day = !(ahead > 1 && matches!(day, Day::Weekday(1)));
            (label, wake, names_day)
        }
    };
    let time = clock.time_label(wake);
    let same_day = clock.local_day(wake) == clock.local_day(now);
    let when_label = if names_day || same_day {
        time
    } else {
        let short = &WEEKDAYS[clock.weekday(wake) as usize][..3];
        format!("{short} {time}")
    };
    Some(Preset {
        id: preset_id(setting),
        label,
        when_label,
        snoozed_until: wake,
    })
}

/// The snooze menu: soonest first, one row per wake minute, then "Indefinitely".
pub(crate) fn resolve_presets(settings: &[PresetSetting], clock: Clock) -> Vec<Preset> {
    let mut presets: Vec<Preset> = settings
        .iter()
        .filter_map(|setting| resolve_preset(*setting, clock))
        .collect();
    presets.sort_by_key(|preset| preset.snoozed_until.div_euclid(MINUTE_MS));
    let mut seen = std::collections::BTreeSet::new();
    presets.retain(|preset| seen.insert(preset.snoozed_until.div_euclid(MINUTE_MS)));
    presets.push(Preset {
        id: "indefinite".to_owned(),
        label: "Indefinitely".to_owned(),
        when_label: String::new(),
        snoozed_until: parse_iso(INDEFINITE_SNOOZE_UNTIL).unwrap_or(i64::MAX),
    });
    presets
}

/// A duration re-resolves from its setting so it starts at selection; a set time keeps the shown wake.
pub(crate) fn pick_preset(
    shown: &[Preset],
    id: &str,
    settings: &[PresetSetting],
    clock: Clock,
) -> Option<Preset> {
    let original = shown
        .iter()
        .find(|preset| preset.id == id && preset.snoozed_until > clock.now_ms)
        .cloned();
    settings
        .iter()
        .find(|setting| matches!(setting, PresetSetting::After { .. }) && preset_id(**setting) == id)
        .and_then(|setting| resolve_preset(*setting, clock))
        .or(original)
}

pub(crate) fn is_indefinite(snoozed_until_ms: i64) -> bool {
    parse_iso(INDEFINITE_SNOOZE_UNTIL).is_some_and(|forever| snoozed_until_ms >= forever)
}

pub(crate) fn wake_label(snoozed_until_ms: i64, now_ms: i64) -> String {
    if is_indefinite(snoozed_until_ms) {
        return "∞".to_owned();
    }
    if snoozed_until_ms <= now_ms {
        return "now".to_owned();
    }
    let minutes = (snoozed_until_ms.div_euclid(MINUTE_MS) - now_ms.div_euclid(MINUTE_MS)).max(1);
    if minutes < 60 {
        format!("{minutes}m")
    } else if minutes < 24 * 60 {
        format!("{}h", (minutes + 59) / 60)
    } else {
        format!("{}d", (minutes + 24 * 60 - 1) / (24 * 60))
    }
}

pub(crate) enum CustomSnooze<'a> {
    Date { date: &'a str, time: &'a str },
    Duration { amount: &'a str, unit: DurationUnit },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DurationUnit {
    Minutes,
    Hours,
    Days,
}

pub(crate) fn resolve_custom(input: CustomSnooze<'_>, clock: Clock) -> Option<i64> {
    let wake = match input {
        CustomSnooze::Duration { amount, unit } => {
            let amount: f64 = amount.trim().parse().ok()?;
            if !amount.is_finite() || amount <= 0. {
                return None;
            }
            let unit_ms = match unit {
                DurationUnit::Minutes => MINUTE_MS,
                DurationUnit::Hours => 60 * MINUTE_MS,
                DurationUnit::Days => DAY_MS,
            };
            clock.now_ms + (amount * unit_ms as f64) as i64
        }
        CustomSnooze::Date { date, time } => {
            let (year, month, day) = parse_date(date)?;
            let (hour, minute) = parse_time(time)?;
            if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                return None;
            }
            let wake = clock.at_local(days_from_civil(year, month, day), hour, minute);
            if clock.local_date(wake) != date || clock.local_time(wake) != time {
                return None;
            }
            wake
        }
    };
    (wake > clock.now_ms).then_some(wake)
}

fn parse_date(text: &str) -> Option<(i64, i64, i64)> {
    let bytes = text.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?
    };
    Some((number(0..4)?, number(5..7)?, number(8..10)?))
}

pub(crate) fn parse_time(text: &str) -> Option<(i64, i64)> {
    let bytes = text.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        part.bytes().all(|b| b.is_ascii_digit()).then(|| part.parse().ok())?
    };
    Some((number(0..2)?, number(3..5)?))
}

/// Parses `YYYY-MM-DDTHH:MM:SS(.mmm)Z` to unix milliseconds.
pub(crate) fn parse_iso(text: &str) -> Option<i64> {
    let (date, rest) = text.split_once('T')?;
    let rest = rest.strip_suffix('Z')?;
    let (year, month, day) = parse_date(date)?;
    let (clock, millis) = match rest.split_once('.') {
        Some((clock, fraction)) => {
            let padded = format!("{fraction:0<3}");
            (clock, padded.get(..3)?.parse::<i64>().ok()?)
        }
        None => (rest, 0),
    };
    let mut parts = clock.split(':');
    let hour: i64 = parts.next()?.parse().ok()?;
    let minute: i64 = parts.next()?.parse().ok()?;
    let second: i64 = parts.next()?.parse().ok()?;
    Some(
        days_from_civil(year, month, day) * DAY_MS
            + ((hour * 60 + minute) * 60 + second) * 1_000
            + millis,
    )
}

pub(crate) fn format_iso(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(DAY_MS));
    let rest = ms.rem_euclid(DAY_MS);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1_000 % 60,
        rest % 1_000
    )
}

/// A snooze holds only until its wake time, and a waiting request wakes it early.
pub(crate) fn effective_snoozed(
    snoozed_until: Option<&str>,
    has_pending_request: bool,
    now_ms: i64,
) -> bool {
    let Some(wake) = snoozed_until.and_then(parse_iso) else {
        return false;
    };
    wake > now_ms && !has_pending_request
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock(iso: &str, offset_minutes: i64) -> Clock {
        Clock {
            now_ms: parse_iso(iso).unwrap(),
            offset_minutes,
        }
    }

    fn local(iso_utc: &str, offset: i64, ms: i64) -> String {
        let clock = clock(iso_utc, offset);
        format!("{} {}", clock.local_date(ms), clock.local_time(ms))
    }

    #[test]
    fn the_system_clock_reads_a_plausible_time_and_offset() {
        let clock = system_clock();
        assert!(clock.now_ms > parse_iso("2025-01-01T00:00:00Z").unwrap());
        assert!(clock.offset_minutes.abs() <= 14 * 60);
    }

    #[test]
    fn iso_round_trips_and_weekdays_follow_the_calendar() {
        let ms = parse_iso("2026-03-15T09:30:15.250Z").unwrap();
        assert_eq!(format_iso(ms), "2026-03-15T09:30:15.250Z");
        assert_eq!(clock("2026-03-15T00:00:00Z", 0).weekday(ms), 0);
        assert_eq!(parse_iso("1970-01-01T00:00:00Z"), Some(0));
    }

    #[test]
    fn the_default_menu_is_soonest_first_with_indefinitely_last() {
        let clock = clock("2026-03-11T10:00:00Z", 0);
        let presets = resolve_presets(&DEFAULT_PRESETS, clock);
        let labels: Vec<_> = presets.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(
            labels,
            ["In 1 hour", "In 3 hours", "This evening", "Tomorrow", "Next week", "Indefinitely"]
        );
        assert_eq!(presets[0].when_label, "11:00 AM");
        assert_eq!(presets[2].when_label, "6:00 PM");
        assert_eq!(presets[4].when_label, "Mon 9:00 AM");
        assert_eq!(format_iso(presets[4].snoozed_until), "2026-03-16T09:00:00.000Z");
        assert_eq!(presets[5].snoozed_until, parse_iso(INDEFINITE_SNOOZE_UNTIL).unwrap());
    }

    #[test]
    fn a_today_option_that_has_passed_is_left_out() {
        let presets = resolve_presets(&DEFAULT_PRESETS, clock("2026-03-11T19:00:00Z", 0));
        assert!(presets.iter().all(|p| p.label != "This evening"));
    }

    #[test]
    fn the_monday_option_reads_tomorrow_on_a_sunday_and_next_week_otherwise() {
        let sunday = resolve_presets(&DEFAULT_PRESETS, clock("2026-03-15T10:00:00Z", 0));
        assert_eq!(sunday.iter().filter(|p| p.label == "Tomorrow").count(), 1);
        let monday = resolve_presets(&DEFAULT_PRESETS, clock("2026-03-16T10:00:00Z", 0));
        let next = monday.iter().find(|p| p.label == "Next week").unwrap();
        assert_eq!(format_iso(next.snoozed_until), "2026-03-23T09:00:00.000Z");
    }

    #[test]
    fn a_weekday_a_week_out_is_labelled_next() {
        let clock = clock("2026-03-11T10:00:00Z", 0);
        let wednesday = resolve_preset(
            PresetSetting::At { day: Day::Weekday(3), hour: 9, minute: 0 },
            clock,
        )
        .unwrap();
        assert_eq!(wednesday.label, "Next Wednesday");
        let friday = resolve_preset(
            PresetSetting::At { day: Day::Weekday(5), hour: 9, minute: 0 },
            clock,
        )
        .unwrap();
        assert_eq!(friday.label, "Friday");
        assert_eq!(friday.when_label, "9:00 AM");
    }

    #[test]
    fn set_times_use_the_local_offset() {
        let clock = clock("2026-03-11T10:00:00Z", -300);
        let evening = resolve_preset(
            PresetSetting::At { day: Day::Today, hour: 18, minute: 0 },
            clock,
        )
        .unwrap();
        assert_eq!(format_iso(evening.snoozed_until), "2026-03-11T23:00:00.000Z");
        assert_eq!(local("2026-03-11T10:00:00Z", -300, evening.snoozed_until), "2026-03-11 18:00");
    }

    #[test]
    fn menu_rows_with_the_same_wake_minute_collapse() {
        let settings = [
            PresetSetting::After { minutes: 480 },
            PresetSetting::At { day: Day::Today, hour: 18, minute: 0 },
        ];
        let presets = resolve_presets(&settings, clock("2026-03-11T10:00:00Z", 0));
        assert_eq!(presets.len(), 2);
        assert_eq!(presets[0].label, "In 8 hours");
    }

    #[test]
    fn a_picked_duration_starts_at_selection_and_a_set_time_keeps_its_wake() {
        let early = clock("2026-03-11T10:00:00Z", 0);
        let shown = resolve_presets(&DEFAULT_PRESETS, early);
        let later = Clock { now_ms: early.now_ms + 20 * MINUTE_MS, ..early };
        let hour = pick_preset(&shown, "after:60", &DEFAULT_PRESETS, later).unwrap();
        assert_eq!(hour.snoozed_until, later.now_ms + 60 * MINUTE_MS);
        let evening = pick_preset(&shown, "at:today:18:00", &DEFAULT_PRESETS, later).unwrap();
        assert_eq!(format_iso(evening.snoozed_until), "2026-03-11T18:00:00.000Z");
    }

    #[test]
    fn wake_labels_count_clock_minutes() {
        let now = parse_iso("2026-03-11T10:00:30Z").unwrap();
        assert_eq!(wake_label(now - 1, now), "now");
        assert_eq!(wake_label(now + 5 * MINUTE_MS, now), "5m");
        assert_eq!(wake_label(now + 61 * MINUTE_MS, now), "2h");
        assert_eq!(wake_label(now + 25 * 60 * MINUTE_MS, now), "2d");
        assert_eq!(wake_label(parse_iso(INDEFINITE_SNOOZE_UNTIL).unwrap(), now), "∞");
    }

    #[test]
    fn custom_snooze_validates_like_the_original() {
        let clock = clock("2026-03-11T10:00:00Z", 60);
        let wake = resolve_custom(
            CustomSnooze::Date { date: "2026-03-12", time: "08:30" },
            clock,
        )
        .unwrap();
        assert_eq!(format_iso(wake), "2026-03-12T07:30:00.000Z");
        for (date, time) in [("2026-02-30", "09:00"), ("2026-03-11", "10:00"), ("2026-3-12", "09:00"), ("2026-03-12", "9:00")] {
            assert_eq!(resolve_custom(CustomSnooze::Date { date, time }, clock), None, "{date} {time}");
        }
        assert_eq!(
            resolve_custom(CustomSnooze::Duration { amount: "90", unit: DurationUnit::Minutes }, clock),
            Some(clock.now_ms + 90 * MINUTE_MS)
        );
        for amount in ["0", "-1", "abc", ""] {
            assert_eq!(
                resolve_custom(CustomSnooze::Duration { amount, unit: DurationUnit::Hours }, clock),
                None
            );
        }
    }

    #[test]
    fn a_snooze_ends_at_its_wake_or_when_a_request_waits() {
        let now = parse_iso("2026-03-11T10:00:00Z").unwrap();
        assert!(effective_snoozed(Some("2026-03-11T11:00:00.000Z"), false, now));
        assert!(!effective_snoozed(Some("2026-03-11T11:00:00.000Z"), true, now));
        assert!(!effective_snoozed(Some("2026-03-11T09:00:00.000Z"), false, now));
        assert!(!effective_snoozed(None, false, now));
    }

    #[test]
    fn the_snooze_presets_setting_decodes_like_the_contract() {
        use serde_json::json;
        assert_eq!(presets_from_settings(&json!({})), DEFAULT_PRESETS.to_vec());
        let custom = presets_from_settings(&json!({"snoozePresets": [
            {"kind": "after", "minutes": 15},
            {"kind": "at", "day": "friday", "time": "17:30"},
            {"kind": "at", "day": "today", "time": "08:05"},
        ]}));
        assert_eq!(
            custom,
            vec![
                PresetSetting::After { minutes: 15 },
                PresetSetting::At { day: Day::Weekday(5), hour: 17, minute: 30 },
                PresetSetting::At { day: Day::Today, hour: 8, minute: 5 },
            ]
        );
        assert!(presets_from_settings(&json!({"snoozePresets": []})).is_empty());
        for bad in [
            json!([{"kind": "after", "minutes": 0}]),
            json!([{"kind": "at", "day": "someday", "time": "09:00"}]),
            json!([{"kind": "at", "day": "today", "time": "24:00"}]),
            json!(vec![json!({"kind": "after", "minutes": 5}); 9]),
        ] {
            assert_eq!(presets_from_settings(&json!({"snoozePresets": bad})), DEFAULT_PRESETS.to_vec());
        }
    }

    #[test]
    fn menus_labels_and_custom_wakes_match_the_original_on_the_recorded_cases() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/snooze.json")).unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let clock = Clock {
                now_ms: parse_iso(case["now"].as_str().unwrap()).unwrap(),
                offset_minutes: case["offsetMinutes"].as_i64().unwrap(),
            };
            let label = |preset: &Preset| {
                let mut words: Vec<&str> = preset.when_label.split(' ').collect();
                if !words.is_empty() {
                    words.truncate(words.len().saturating_sub(2));
                }
                words.join(" ")
            };
            let expected = case["presets"].as_array().unwrap();
            let got = resolve_presets(&DEFAULT_PRESETS, clock);
            let at = format!("{} {}", case["now"], case["offsetMinutes"]);
            assert_eq!(got.len(), expected.len(), "{at}");
            for (preset, want) in got.iter().zip(expected) {
                assert_eq!(preset.id, want["id"].as_str().unwrap(), "{at}");
                assert_eq!(preset.label, want["label"].as_str().unwrap(), "{at}");
                assert_eq!(format_iso(preset.snoozed_until), want["snoozedUntil"].as_str().unwrap(), "{at}");
                let day = want["whenLabel"].as_str().unwrap().trim_end_matches('T').trim();
                if want["id"] != "indefinite" {
                    assert_eq!(label(preset), day, "{at} {}", preset.id);
                }
            }
            for custom in case["custom"].as_array().unwrap() {
                let input = &custom["input"];
                let text = |name: &str| input[name].as_str().unwrap_or_default();
                let got = if input["mode"] == "date" {
                    resolve_custom(CustomSnooze::Date { date: text("date"), time: text("time") }, clock)
                } else {
                    let unit = match text("unit") {
                        "minutes" => DurationUnit::Minutes,
                        "hours" => DurationUnit::Hours,
                        _ => DurationUnit::Days,
                    };
                    resolve_custom(CustomSnooze::Duration { amount: text("amount"), unit }, clock)
                };
                assert_eq!(
                    got.map(format_iso).as_deref(),
                    custom["wake"].as_str(),
                    "{at} {input}"
                );
            }
        }
        for entry in fixture["wakeLabels"].as_array().unwrap() {
            let now = parse_iso(entry["now"].as_str().unwrap()).unwrap();
            let until = parse_iso(entry["until"].as_str().unwrap()).unwrap();
            assert_eq!(wake_label(until, now), entry["label"].as_str().unwrap(), "{entry}");
        }
    }
}
