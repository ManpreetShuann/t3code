//! The rows of Settings -> Scheduled tasks: scheduledTasksSettings.logic.ts's
//! `scheduleLabel` and `scheduledRelativeLabel`, plus the wire shapes of
//! `scheduledTasks.subscribe`, `setEnabled`, `runNow` and `delete`
//! (packages/contracts/src/scheduledTask.ts).

use serde_json::{Value, json};

use crate::app::chat::time::{parse_iso_ms, relative_label};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Task {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) enabled: bool,
    pub(crate) schedule: String,
    pub(crate) next_run_at: Option<String>,
    pub(crate) last_run_at: Option<String>,
    pub(crate) last_run_status: String,
    pub(crate) last_run_error: Option<String>,
    pub(crate) run_count: u64,
    pub(crate) blocked_by_policy: Option<String>,
    /// The task as the server sent it, for the editor.
    pub(crate) raw: Value,
}

pub(crate) struct Listing {
    pub(crate) tasks: Vec<Task>,
    pub(crate) time_zone: Option<String>,
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `formatTimeOfDay` for the default (locale, en-US) format: "9:05 AM".
fn time_of_day(value: &str) -> String {
    let mut parts = value.split(':');
    let (Some(hour), Some(minute)) = (parts.next().and_then(|h| h.parse::<u32>().ok()), parts.next()) else {
        return value.to_owned();
    };
    let suffix = if hour < 12 { "AM" } else { "PM" };
    let shown = match hour % 12 {
        0 => 12,
        other => other,
    };
    format!("{shown}:{minute} {suffix}")
}

fn once_label(run_at: &str) -> String {
    let (Some((date, rest)), true) = (run_at.split_once('T'), run_at.len() > 16) else {
        return run_at.to_owned();
    };
    let mut parts = date.split('-');
    let (_, month, day) = (parts.next(), parts.next().and_then(|m| m.parse::<usize>().ok()), parts.next().and_then(|d| d.parse::<u32>().ok()));
    match (month.and_then(|m| MONTHS.get(m.wrapping_sub(1))), day) {
        (Some(month), Some(day)) => format!("{month} {day}, {}", time_of_day(&rest[..5])),
        _ => run_at.to_owned(),
    }
}

pub(crate) fn schedule_label(schedule: &Value, time_zone: Option<&str>) -> String {
    match schedule.get("type").and_then(Value::as_str) {
        Some("webhook") => "On webhook".into(),
        Some("once") => format!("Once, {}", once_label(schedule.get("runAt").and_then(Value::as_str).unwrap_or(""))),
        Some("interval") => {
            let ms = schedule.get("everyMs").and_then(Value::as_u64).unwrap_or(0);
            if ms % 60_000 == 0 { format!("Every {} min", ms / 60_000) } else { format!("Every {} sec", (ms as f64 / 1000.0).round() as u64) }
        }
        Some("fixed_time") => {
            let mut days: Vec<u64> = schedule
                .get("weekdays")
                .and_then(Value::as_array)
                .map(|days| days.iter().filter_map(Value::as_u64).filter(|day| *day <= 6).collect())
                .unwrap_or_default();
            days.sort_unstable();
            days.dedup();
            let time = time_of_day(schedule.get("timeOfDay").and_then(Value::as_str).unwrap_or(""));
            let zone = time_zone.map(|zone| format!(" {zone}")).unwrap_or_default();
            if days.is_empty() || days.len() == 7 {
                format!("Daily at {time}{zone}")
            } else if days == [1, 2, 3, 4, 5] {
                format!("Weekdays at {time}{zone}")
            } else {
                let names: Vec<&str> = days.iter().map(|day| WEEKDAYS[*day as usize]).collect();
                format!("{} at {time}{zone}", names.join(", "))
            }
        }
        _ => String::new(),
    }
}

/// `scheduledRelativeLabel`: past times read "5m ago", future ones "in 3h".
pub(crate) fn scheduled_relative_label(value: Option<&str>, now_ms: i64) -> String {
    let Some(at) = value.and_then(parse_iso_ms) else { return "Not scheduled".into() };
    let diff = at - now_ms;
    if diff <= 0 {
        return value.map(|iso| relative_label(iso, now_ms)).filter(|label| !label.is_empty()).unwrap_or_else(|| "Not scheduled".into());
    }
    let minutes = (diff + 59_999) / 60_000;
    if minutes < 2 {
        return "in under a minute".into();
    }
    if minutes < 60 {
        return format!("in {minutes}m");
    }
    let hours = (minutes as f64 / 60.0).round() as i64;
    if hours < 24 {
        return format!("in {hours}h");
    }
    format!("in {}d", (hours as f64 / 24.0).round() as i64)
}

pub(crate) fn parse_listing(chunk: &Value) -> Listing {
    let time_zone = chunk.get("timeZone").and_then(Value::as_str).map(str::to_owned);
    let tasks = chunk
        .get("tasks")
        .and_then(Value::as_array)
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|task| {
                    let text = |key: &str| task.get(key).and_then(Value::as_str).map(str::to_owned);
                    Some(Task {
                        id: text("id")?,
                        title: text("title")?,
                        enabled: task.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                        schedule: schedule_label(task.get("schedule")?, time_zone.as_deref()),
                        next_run_at: text("nextRunAt"),
                        last_run_at: text("lastRunAt"),
                        last_run_status: text("lastRunStatus").unwrap_or_else(|| "never".into()),
                        last_run_error: text("lastRunError"),
                        run_count: task.get("runCount").and_then(Value::as_u64).unwrap_or(0),
                        blocked_by_policy: text("blockedByPolicy"),
                        raw: task.clone(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Listing { tasks, time_zone }
}

pub(crate) fn set_enabled_request(id: &str, enabled: bool) -> (&'static str, Value) {
    ("scheduledTasks.setEnabled", json!({"id": id, "enabled": enabled}))
}

pub(crate) fn run_now_request(id: &str) -> (&'static str, Value) {
    ("scheduledTasks.runNow", json!({"id": id}))
}

pub(crate) fn delete_request(id: &str) -> (&'static str, Value) {
    ("scheduledTasks.delete", json!({"id": id}))
}

impl Task {
    /// The status line under the title: when it last ran and when it runs next.
    pub(crate) fn summary(&self, now_ms: i64) -> String {
        let mut parts = vec![self.schedule.clone()];
        if self.enabled && self.blocked_by_policy.is_none() {
            parts.push(format!("Next {}", scheduled_relative_label(self.next_run_at.as_deref(), now_ms)));
        }
        if self.last_run_status != "never" {
            let when = scheduled_relative_label(self.last_run_at.as_deref(), now_ms);
            parts.push(format!("Last run {} {when}", self.last_run_status));
        }
        parts.join(" \u{b7} ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_labels_follow_the_original() {
        assert_eq!(schedule_label(&json!({"type": "webhook"}), None), "On webhook");
        assert_eq!(schedule_label(&json!({"type": "interval", "everyMs": 300_000}), None), "Every 5 min");
        assert_eq!(schedule_label(&json!({"type": "interval", "everyMs": 90_500}), None), "Every 91 sec");
        let daily = json!({"type": "fixed_time", "timeOfDay": "09:05"});
        assert_eq!(schedule_label(&daily, Some("PST")), "Daily at 9:05 AM PST");
        let weekdays = json!({"type": "fixed_time", "timeOfDay": "17:30", "weekdays": [5, 1, 2, 3, 4]});
        assert_eq!(schedule_label(&weekdays, None), "Weekdays at 5:30 PM");
        let some = json!({"type": "fixed_time", "timeOfDay": "00:00", "weekdays": [6, 0, 6]});
        assert_eq!(schedule_label(&some, None), "Sun, Sat at 12:00 AM");
        let once = json!({"type": "once", "runAt": "2026-03-04T21:15:00Z"});
        assert_eq!(schedule_label(&once, None), "Once, Mar 4, 9:15 PM");
    }

    #[test]
    fn relative_labels_cover_past_and_future() {
        let now = parse_iso_ms("2026-01-10T12:00:00Z").unwrap();
        assert_eq!(scheduled_relative_label(None, now), "Not scheduled");
        assert_eq!(scheduled_relative_label(Some("2026-01-10T12:00:30Z"), now), "in under a minute");
        assert_eq!(scheduled_relative_label(Some("2026-01-10T12:20:00Z"), now), "in 20m");
        assert_eq!(scheduled_relative_label(Some("2026-01-10T15:00:00Z"), now), "in 3h");
        assert_eq!(scheduled_relative_label(Some("2026-01-12T12:00:00Z"), now), "in 2d");
        assert_eq!(scheduled_relative_label(Some("2026-01-10T11:00:00Z"), now), "1h ago");
    }

    #[test]
    fn listing_decodes_the_subscribe_chunk() {
        let chunk = json!({"timeZone": "UTC", "tasks": [{
            "id": "t1", "title": "Nightly", "enabled": true,
            "schedule": {"type": "fixed_time", "timeOfDay": "02:00"},
            "nextRunAt": "2026-01-11T02:00:00Z", "lastRunAt": null, "lastRunStatus": "never",
            "lastRunError": null, "runCount": 0
        }, {"bad": true}]});
        let listing = parse_listing(&chunk);
        assert_eq!(listing.tasks.len(), 1);
        let now = parse_iso_ms("2026-01-10T12:00:00Z").unwrap();
        assert_eq!(listing.tasks[0].summary(now), "Daily at 2:00 AM UTC \u{b7} Next in 14h");
    }

    #[test]
    fn mutation_requests_carry_the_task_id() {
        assert_eq!(set_enabled_request("t1", false), ("scheduledTasks.setEnabled", json!({"id": "t1", "enabled": false})));
        assert_eq!(run_now_request("t1").1, json!({"id": "t1"}));
        assert_eq!(delete_request("t1").0, "scheduledTasks.delete");
    }
}
