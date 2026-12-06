//! The original `ScheduledTaskSchedule` and its upsert form, plus
//! `Schedule.ts`: when a schedule next runs and whether two schedules match.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::{Map, Value, json};

use super::decode::{
    Decoded, array, int, invalid, literal, null_or, object, optional, required, string, trimmed,
};
use super::time::{is_js_space, iso_from_ms, js_trim, parse_iso_with_offset};

pub const MIN_INTERVAL_MS: i64 = 60_000;
const MAX_WEBHOOK_FILTERS: usize = 16;
const MAX_DELIVERY_AGE_MINUTES: i64 = 24 * 60;

#[derive(Clone, Debug, PartialEq)]
pub enum Schedule {
    Interval {
        every_ms: i64,
    },
    FixedTime {
        time_of_day: String,
        weekdays: Option<Vec<i64>>,
    },
    Once {
        run_at: String,
    },
    Webhook(WebhookSchedule),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WebhookSchedule {
    pub signature: Option<Signature>,
    pub max_delivery_age_minutes: Option<i64>,
    pub dedupe: Option<Value>,
    pub filters: Option<Vec<Value>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Signature {
    pub header: String,
    pub encoding: String,
    pub prefix: String,
}

/// An upsert's signature: the stored fields plus where its secret comes from.
#[derive(Clone, Debug)]
pub struct SignatureInput {
    pub signature: Signature,
    pub secret: Option<String>,
    pub secret_ref: Option<String>,
}

/// An upsert's webhook fields before they merge with the stored task.
#[derive(Clone, Debug)]
pub struct UpsertWebhook {
    pub signature: Option<SignatureInput>,
    pub max_delivery_age_minutes: Option<i64>,
    pub dedupe: Option<Value>,
    pub filters: Option<Vec<Value>>,
}

#[derive(Clone, Debug)]
pub enum UpsertSchedule {
    Plain(Schedule),
    Webhook(UpsertWebhook),
}

impl Schedule {
    pub fn is_webhook(&self) -> bool {
        matches!(self, Schedule::Webhook(_))
    }

    pub fn is_once(&self) -> bool {
        matches!(self, Schedule::Once { .. })
    }

    pub fn to_json(&self) -> Value {
        match self {
            Schedule::Interval { every_ms } => json!({"type": "interval", "everyMs": every_ms}),
            Schedule::FixedTime {
                time_of_day,
                weekdays,
            } => {
                let mut value = json!({"type": "fixed_time", "timeOfDay": time_of_day});
                if let Some(weekdays) = weekdays {
                    value["weekdays"] = json!(weekdays);
                }
                value
            }
            Schedule::Once { run_at } => json!({"type": "once", "runAt": run_at}),
            Schedule::Webhook(webhook) => {
                let mut value = json!({
                    "type": "webhook",
                    "signature": webhook.signature.as_ref().map(|signature| json!({
                        "header": signature.header,
                        "encoding": signature.encoding,
                        "prefix": signature.prefix,
                    })),
                    "maxDeliveryAgeMinutes": webhook.max_delivery_age_minutes,
                });
                if let Some(dedupe) = &webhook.dedupe {
                    value["dedupe"] = dedupe.clone();
                }
                if let Some(filters) = &webhook.filters {
                    value["filters"] = Value::Array(filters.clone());
                }
                value
            }
        }
    }

    /// A stored `schedule_json`, decoded as `ScheduledTaskSchedule`.
    pub fn from_stored(value: &Value) -> Decoded<Schedule> {
        match decode(value, "schedule", false)? {
            UpsertSchedule::Plain(schedule) => Ok(schedule),
            UpsertSchedule::Webhook(_) => invalid("schedule", "a stored schedule"),
        }
    }
}

/// `ScheduledTaskUpsertSchedule` when `upsert`, else `ScheduledTaskSchedule`.
pub fn decode(value: &Value, path: &str, upsert: bool) -> Decoded<UpsertSchedule> {
    let map = object(value, path)?;
    let kind = required(map, path, "type", |value, path| {
        literal(value, path, &["interval", "fixed_time", "once", "webhook"])
    })?;
    match kind {
        "interval" => {
            let every_ms = required(map, path, "everyMs", int)?;
            let minimum = if upsert { MIN_INTERVAL_MS } else { 1 };
            if every_ms < minimum {
                return invalid(&format!("{path}.everyMs"), &format!("at least {minimum}"));
            }
            Ok(UpsertSchedule::Plain(Schedule::Interval { every_ms }))
        }
        "fixed_time" => {
            let time_of_day = required(map, path, "timeOfDay", |value, path| {
                let text = trimmed(value, path)?;
                parse_time_of_day(&text)
                    .map_or_else(|| invalid(path, "a time as HH:MM"), |_| Ok(text))
            })?;
            let weekdays = optional(map, path, "weekdays", |value, path| {
                array(value, path)?
                    .iter()
                    .enumerate()
                    .map(|(index, day)| {
                        let path = format!("{path}[{index}]");
                        let day = int(day, &path)?;
                        if (0..=6).contains(&day) {
                            Ok(day)
                        } else {
                            invalid(&path, "0 to 6")
                        }
                    })
                    .collect()
            })?;
            Ok(UpsertSchedule::Plain(Schedule::FixedTime {
                time_of_day,
                weekdays,
            }))
        }
        "once" => {
            let run_at = required(map, path, "runAt", |value, path| {
                let text = trimmed(value, path)?;
                parse_iso_with_offset(&text).map_or_else(
                    || invalid(path, "an ISO date and time with an offset"),
                    |_| Ok(text),
                )
            })?;
            Ok(UpsertSchedule::Plain(Schedule::Once { run_at }))
        }
        _ => decode_webhook(map, path, upsert),
    }
}

fn decode_webhook(map: &Map<String, Value>, path: &str, upsert: bool) -> Decoded<UpsertSchedule> {
    let signature_field = |value: &Value, path: &str| -> Decoded<Option<SignatureInput>> {
        null_or(value, path, |value, path| {
            let map = object(value, path)?;
            let signature = Signature {
                header: required(map, path, "header", trimmed)?,
                encoding: required(map, path, "encoding", |value, path| {
                    literal(value, path, &["hex", "base64"])
                })?
                .to_owned(),
                prefix: required(map, path, "prefix", string)?,
            };
            let (secret, secret_ref) = if upsert {
                (
                    optional(map, path, "secret", trimmed)?,
                    optional(map, path, "secretRef", trimmed)?,
                )
            } else {
                (None, None)
            };
            Ok(SignatureInput {
                signature,
                secret,
                secret_ref,
            })
        })
    };
    let signature = if upsert {
        optional(map, path, "signature", signature_field)?.flatten()
    } else {
        required(map, path, "signature", signature_field)?
    };
    let max_delivery_age_minutes = optional(map, path, "maxDeliveryAgeMinutes", |value, path| {
        null_or(value, path, |value, path| {
            let minutes = int(value, path)?;
            if (1..=MAX_DELIVERY_AGE_MINUTES).contains(&minutes) {
                Ok(minutes)
            } else {
                invalid(path, "1 to 1440")
            }
        })
    })?
    .flatten();
    let dedupe = optional(map, path, "dedupe", decode_dedupe)?;
    let filters = optional(map, path, "filters", |value, path| {
        let items = array(value, path)?;
        if items.len() > MAX_WEBHOOK_FILTERS {
            return invalid(path, "at most 16 filters");
        }
        items
            .iter()
            .enumerate()
            .map(|(index, filter)| decode_filter(filter, &format!("{path}[{index}]")))
            .collect()
    })?;
    if upsert {
        return Ok(UpsertSchedule::Webhook(UpsertWebhook {
            signature,
            max_delivery_age_minutes,
            dedupe,
            filters,
        }));
    }
    Ok(UpsertSchedule::Plain(Schedule::Webhook(WebhookSchedule {
        signature: signature.map(|input| input.signature),
        max_delivery_age_minutes,
        dedupe,
        filters,
    })))
}

fn decode_dedupe(value: &Value, path: &str) -> Decoded<Value> {
    let map = object(value, path)?;
    let template = |value: &Value, path: &str| {
        let text = string(value, path)?;
        if is_dedupe_template(&text) {
            Ok(text)
        } else {
            invalid(
                path,
                "at least one request placeholder, such as {{body.id}}",
            )
        }
    };
    let mut dedupe = Map::new();
    if let Some(key) = optional(map, path, "replayKey", template)? {
        dedupe.insert("replayKey".into(), key.into());
    }
    if let Some(key) = optional(map, path, "coalesceKey", template)? {
        dedupe.insert("coalesceKey".into(), key.into());
    }
    let window = optional(map, path, "coalesceWindowSeconds", |value, path| {
        let seconds = int(value, path)?;
        if (10..=3600).contains(&seconds) {
            Ok(seconds)
        } else {
            invalid(path, "10 to 3600")
        }
    })?;
    if let Some(seconds) = window {
        dedupe.insert("coalesceWindowSeconds".into(), seconds.into());
    }
    Ok(Value::Object(dedupe))
}

fn decode_filter(value: &Value, path: &str) -> Decoded<Value> {
    let map = object(value, path)?;
    let filter_path = required(map, path, "path", |value, path| {
        let text = trimmed(value, path)?;
        let rest = ["body", "headers", "query"]
            .iter()
            .find_map(|root| text.strip_prefix(root));
        match rest {
            Some(rest) if rest.is_empty() || rest.starts_with('.') => Ok(text),
            _ => invalid(path, "a path under body, headers or query"),
        }
    })?;
    let op = required(map, path, "op", |value, path| {
        literal(
            value,
            path,
            &["equals", "notEquals", "startsWith", "in", "exists"],
        )
    })?;
    match op {
        "exists" => Ok(json!({"path": filter_path, "op": op})),
        "in" => {
            let values = required(map, path, "value", |value, path| {
                let items = array(value, path)?;
                if items.is_empty() {
                    return invalid(path, "at least one value");
                }
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        let path = format!("{path}[{index}]");
                        let text = string(item, &path)?;
                        if is_filter_list_value(&text) {
                            Ok(Value::String(text))
                        } else {
                            invalid(&path, "a value without commas or surrounding whitespace")
                        }
                    })
                    .collect::<Decoded<Vec<_>>>()
            })?;
            Ok(json!({"path": filter_path, "op": op, "value": values}))
        }
        _ => {
            let text = required(map, path, "value", string)?;
            Ok(json!({"path": filter_path, "op": op, "value": text}))
        }
    }
}

/// `^[^,\s](?:[^,]*[^,\s])?$`
fn is_filter_list_value(text: &str) -> bool {
    let edge = |c: Option<char>| c.is_some_and(|c| c != ',' && !is_js_space(c));
    !text.contains(',') && edge(text.chars().next()) && edge(text.chars().last())
}

/// The contract's `isWebhookDedupeTemplate`.
pub fn is_dedupe_template(template: &str) -> bool {
    let mut matched = 0;
    let mut remainder = String::new();
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(inner) = rest.strip_prefix("{{") {
            let end = inner.find(['{', '}']).unwrap_or(inner.len());
            if inner[end..].starts_with("}}") {
                if !is_placeholder_expression(js_trim(&inner[..end])) {
                    return false;
                }
                matched += 1;
                rest = &inner[end + 2..];
                continue;
            }
        }
        let next = rest.chars().next().map_or(1, char::len_utf8);
        remainder.push_str(&rest[..next]);
        rest = &rest[next..];
    }
    matched > 0 && !remainder.contains("{{") && !remainder.contains("}}")
}

/// `^(?:(?:body|headers|query)(?:\.\s*[^.\s][^.]*)*|request)$`
fn is_placeholder_expression(expression: &str) -> bool {
    if expression == "request" {
        return true;
    }
    let Some(rest) = ["body", "headers", "query"]
        .iter()
        .find_map(|root| expression.strip_prefix(root))
    else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(segments) = rest.strip_prefix('.') else {
        return false;
    };
    segments.split('.').all(|segment| {
        segment
            .trim_start_matches(is_js_space)
            .chars()
            .next()
            .is_some()
    })
}

/// `^([01]?\d|2[0-3]):([0-5]\d)$` on the trimmed value.
pub fn parse_time_of_day(value: &str) -> Option<(i8, i8)> {
    let (hour, minute) = js_trim(value).split_once(':')?;
    let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit()) && !part.is_empty();
    if !digits(hour) || !digits(minute) || hour.len() > 2 || minute.len() != 2 {
        return None;
    }
    let (hour, minute): (i8, i8) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour <= 23 && minute <= 59).then_some((hour, minute))
}

fn effective_interval_ms(every_ms: i64) -> i64 {
    every_ms.max(MIN_INTERVAL_MS)
}

/// `nextScheduledRunAt`: fixed times are wall-clock times in `tz`, resolved
/// as the original does (a skipped time moves later, a repeated one is the
/// first). `None` when there is no next run or it cannot be stored.
pub fn next_scheduled_run_at(schedule: &Schedule, from_ms: i64, tz: &TimeZone) -> Option<i64> {
    let next = match schedule {
        Schedule::Webhook(_) => return None,
        Schedule::Once { run_at } => parse_iso_with_offset(run_at).filter(|at| *at > from_ms)?,
        Schedule::Interval { every_ms } => from_ms.checked_add(effective_interval_ms(*every_ms))?,
        Schedule::FixedTime {
            time_of_day,
            weekdays,
        } => {
            let (hour, minute) = parse_time_of_day(time_of_day)?;
            let weekdays = weekdays.as_ref().filter(|days| !days.is_empty());
            let from = Timestamp::from_millisecond(from_ms)
                .ok()?
                .to_zoned_datetime(tz.clone());
            let mut date = from.date();
            let mut found = None;
            for offset in 0..=7 {
                if offset > 0 {
                    date = date.tomorrow().ok()?;
                }
                let candidate = tz.to_zoned_datetime(date.at(hour, minute, 0, 0)).ok()?;
                let at = candidate.timestamp().as_millisecond();
                if at <= from_ms {
                    continue;
                }
                let weekday = i64::from(candidate.weekday().to_sunday_zero_offset());
                if weekdays.is_some_and(|days| !days.contains(&weekday)) {
                    continue;
                }
                found = Some(at);
                break;
            }
            found?
        }
    };
    iso_from_ms(next).map(|_| next)
}

fn weekday_key(weekdays: Option<&Vec<i64>>) -> Vec<i64> {
    let mut unique: Vec<i64> = weekdays.cloned().unwrap_or_default();
    unique.sort_unstable();
    unique.dedup();
    if unique.len() == 7 {
        Vec::new()
    } else {
        unique
    }
}

/// `isSameSchedule`.
pub fn is_same_schedule(a: &Schedule, b: &Schedule) -> bool {
    match (a, b) {
        (Schedule::Interval { every_ms: a }, Schedule::Interval { every_ms: b }) => {
            effective_interval_ms(*a) == effective_interval_ms(*b)
        }
        (Schedule::Webhook(_), Schedule::Webhook(_)) => true,
        (Schedule::Once { run_at: a }, Schedule::Once { run_at: b }) => {
            matches!((parse_iso_with_offset(a), parse_iso_with_offset(b)), (Some(a), Some(b)) if a == b)
        }
        (
            Schedule::FixedTime {
                time_of_day: a_time,
                weekdays: a_days,
            },
            Schedule::FixedTime {
                time_of_day: b_time,
                weekdays: b_days,
            },
        ) => {
            matches!((parse_time_of_day(a_time), parse_time_of_day(b_time)), (Some(a), Some(b)) if a == b)
                && weekday_key(a_days.as_ref()) == weekday_key(b_days.as_ref())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tz(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    fn ms(iso: &str) -> i64 {
        parse_iso_with_offset(iso).unwrap()
    }

    fn fixed(time: &str, weekdays: Option<Vec<i64>>) -> Schedule {
        Schedule::FixedTime {
            time_of_day: time.into(),
            weekdays,
        }
    }

    #[test]
    fn skips_to_the_next_matching_fixed_time_weekday() {
        // Friday 2026-07-03 10:00 in Los Angeles, as the original's test.
        let next = next_scheduled_run_at(
            &fixed("09:00", Some(vec![1, 2, 3, 4, 5])),
            ms("2026-07-03T10:00:00-07:00"),
            &tz("America/Los_Angeles"),
        )
        .unwrap();
        assert_eq!(iso_from_ms(next).unwrap(), "2026-07-06T16:00:00.000Z");
    }

    #[test]
    fn schedules_a_repeated_fall_back_time_once() {
        for (from, expected) in [
            ("2026-11-01T05:00:00.000Z", "2026-11-01T05:30:00.000Z"),
            ("2026-11-01T05:31:00.000Z", "2026-11-08T06:30:00.000Z"),
            ("2026-11-01T06:00:00.000Z", "2026-11-08T06:30:00.000Z"),
        ] {
            let next = next_scheduled_run_at(
                &fixed("01:30", Some(vec![0])),
                ms(from),
                &tz("America/New_York"),
            )
            .unwrap();
            assert_eq!(iso_from_ms(next).unwrap(), expected, "from {from}");
        }
    }

    #[test]
    fn a_skipped_spring_forward_time_runs_after_the_gap() {
        let next = next_scheduled_run_at(
            &fixed("02:30", None),
            ms("2026-03-08T05:00:00.000Z"),
            &tz("America/New_York"),
        )
        .unwrap();
        assert_eq!(iso_from_ms(next).unwrap(), "2026-03-08T07:30:00.000Z");
    }

    #[test]
    fn intervals_once_and_webhooks() {
        let from = ms("2026-01-01T00:00:00Z");
        let utc = TimeZone::UTC;
        assert_eq!(
            next_scheduled_run_at(&Schedule::Interval { every_ms: 1 }, from, &utc),
            Some(from + MIN_INTERVAL_MS)
        );
        assert_eq!(
            next_scheduled_run_at(&Schedule::Interval { every_ms: i64::MAX }, from, &utc),
            None
        );
        let once = Schedule::Once {
            run_at: "2026-01-01T00:00:00.000Z".into(),
        };
        assert_eq!(next_scheduled_run_at(&once, from, &utc), None);
        assert_eq!(next_scheduled_run_at(&once, from - 1, &utc), Some(from));
        let webhook = Schedule::Webhook(WebhookSchedule {
            signature: None,
            max_delivery_age_minutes: None,
            dedupe: None,
            filters: None,
        });
        assert_eq!(next_scheduled_run_at(&webhook, from, &utc), None);
    }

    #[test]
    fn compares_schedules_structurally() {
        let once = |at: &str| Schedule::Once { run_at: at.into() };
        assert!(is_same_schedule(
            &once("2026-11-01T03:00:00-05:00"),
            &once("2026-11-01T08:00:00.000Z")
        ));
        let every = |every_ms| Schedule::Interval { every_ms };
        assert!(is_same_schedule(&every(60_000), &every(30_000)));
        assert!(!is_same_schedule(&every(60_000), &every(120_000)));
        assert!(is_same_schedule(
            &fixed("09:00", Some(vec![5, 1])),
            &fixed("09:00", Some(vec![1, 5, 5]))
        ));
        assert!(is_same_schedule(
            &fixed("09:00", None),
            &fixed("09:00", Some(vec![0, 1, 2, 3, 4, 5, 6]))
        ));
        assert!(is_same_schedule(
            &fixed("9:00", Some(vec![])),
            &fixed("09:00", None)
        ));
        assert!(!is_same_schedule(
            &fixed("09:00", Some(vec![1, 2])),
            &fixed("09:00", Some(vec![1, 3]))
        ));
        assert!(!is_same_schedule(
            &fixed("09:00", None),
            &fixed("09:30", None)
        ));
        assert!(!is_same_schedule(&every(60_000), &fixed("09:00", None)));
    }

    #[test]
    fn checks_dedupe_templates_like_the_contract() {
        for valid in [
            "{{body.id}}",
            "x-{{ headers.x-id }}-{{query.a}}",
            "{{request}}",
            "{{{body.id}}",
            "{{body. a b}}",
        ] {
            assert!(is_dedupe_template(valid), "{valid}");
        }
        for invalid in [
            "",
            "plain",
            "{{body.}}",
            "{{bodyx}}",
            "{{other}}",
            "{{body.id}} }}",
            "{{body.id}}{{",
            "{{body..id}}",
        ] {
            assert!(!is_dedupe_template(invalid), "{invalid}");
        }
    }

    #[test]
    fn parses_times_of_day() {
        assert_eq!(parse_time_of_day(" 9:05 "), Some((9, 5)));
        assert_eq!(parse_time_of_day("23:59"), Some((23, 59)));
        for invalid in ["24:00", "09:60", "009:00", "9:5", "", "ab:cd"] {
            assert_eq!(parse_time_of_day(invalid), None, "{invalid}");
        }
    }
}
