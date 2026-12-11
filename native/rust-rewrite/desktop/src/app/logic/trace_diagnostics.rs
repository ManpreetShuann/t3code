//! Data for the trace and resource-history sections of the Diagnostics page.
//!
//! Wire shapes are `ServerTraceDiagnosticsResult` and
//! `ServerProcessResourceHistoryResult` (packages/contracts/src/server.ts);
//! formatting follows ResourceTelemetryDiagnostics.logic.ts.

use serde_json::{Value, json};

use super::diagnostics::option;

pub(crate) const TRACE_REQUEST: &str = "server.getTraceDiagnostics";
pub(crate) const HISTORY_REQUEST: &str = "server.getProcessResourceHistory";

pub(crate) const WINDOWS: [(u64, u64); 4] = [(5 * 60_000, 30_000), (15 * 60_000, 60_000), (30 * 60_000, 2 * 60_000), (60 * 60_000, 5 * 60_000)];
pub(crate) const DEFAULT_WINDOW_MS: u64 = 15 * 60_000;

pub(crate) fn trace_request() -> (&'static str, Value) {
    (TRACE_REQUEST, json!({}))
}

pub(crate) fn history_request(window_ms: u64) -> (&'static str, Value) {
    let (window_ms, bucket_ms) = WINDOWS.iter().copied().find(|(window, _)| *window == window_ms).unwrap_or(WINDOWS[1]);
    (HISTORY_REQUEST, json!({"windowMs": window_ms, "bucketMs": bucket_ms}))
}

pub(crate) fn shorten_trace_id(trace_id: &str) -> String {
    let chars: Vec<char> = trace_id.chars().collect();
    if chars.len() <= 32 {
        return trace_id.to_owned();
    }
    format!("{}...{}", chars[..18].iter().collect::<String>(), chars[chars.len() - 10..].iter().collect::<String>())
}

pub(crate) fn format_count(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub(crate) fn format_cpu_time(seconds: f64) -> String {
    let format = |value: f64| {
        let text = format!("{:.*}", if value >= 10.0 { 1 } else { 2 }, value);
        match text.split_once('.') {
            Some((whole, fraction)) if fraction.chars().all(|digit| digit == '0') => whole.to_owned(),
            _ => text,
        }
    };
    let short_seconds = format(seconds);
    if short_seconds.parse::<f64>().unwrap_or(0.0) < 60.0 {
        return format!("{short_seconds}s");
    }
    let short_minutes = format(seconds / 60.0);
    if short_minutes.parse::<f64>().unwrap_or(0.0) < 60.0 {
        return format!("{short_minutes}m");
    }
    let hours = format!("{:.2}", seconds / 3600.0);
    let hours = match hours.split_once('.') {
        Some((whole, fraction)) if fraction.chars().all(|digit| digit == '0') => whole.to_owned(),
        _ => hours,
    };
    format!("{hours}h")
}

pub(crate) fn window_label(window_ms: u64) -> String {
    let minutes = (window_ms as f64 / 60_000.0).round() as u64;
    if minutes < 60 { format!("{minutes}m") } else { format!("{}h", (minutes as f64 / 60.0).round() as u64) }
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn whole(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn rows<T>(value: &Value, key: &str, read: impl Fn(&Value) -> T) -> Vec<T> {
    value.get(key).and_then(Value::as_array).map(|items| items.iter().map(read).collect()).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpanSummary {
    pub(crate) name: String,
    pub(crate) count: u64,
    pub(crate) failure_count: u64,
    pub(crate) average_ms: f64,
    pub(crate) max_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Occurrence {
    pub(crate) name: String,
    pub(crate) cause: String,
    pub(crate) duration_ms: f64,
    pub(crate) at: String,
    pub(crate) trace_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CommonFailure {
    pub(crate) name: String,
    pub(crate) cause: String,
    pub(crate) count: u64,
    pub(crate) last_seen_at: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LogEvent {
    pub(crate) span_name: String,
    pub(crate) level: String,
    pub(crate) message: String,
    pub(crate) seen_at: String,
    pub(crate) trace_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Trace {
    pub(crate) read_at: String,
    pub(crate) record_count: u64,
    pub(crate) failure_count: u64,
    pub(crate) slow_threshold_ms: u64,
    pub(crate) slow_count: u64,
    pub(crate) parse_error_count: u64,
    pub(crate) top_spans: Vec<SpanSummary>,
    pub(crate) slowest: Vec<Occurrence>,
    pub(crate) common_failures: Vec<CommonFailure>,
    pub(crate) latest_failures: Vec<Occurrence>,
    pub(crate) logs: Vec<LogEvent>,
    pub(crate) partial: bool,
    pub(crate) error: Option<String>,
}

impl Trace {
    /// The red or amber line the original shows under the stats.
    pub(crate) fn error_line(&self) -> Option<String> {
        let message = self.error.as_ref()?;
        Some(if self.partial { format!("Some trace files could not be read, so diagnostics may be incomplete. {message}") } else { message.clone() })
    }
}

pub(crate) fn parse_trace(reply: &Value) -> Trace {
    let occurrence = |entry: &Value| Occurrence {
        name: text(entry, "name"),
        cause: text(entry, "cause"),
        duration_ms: number(entry, "durationMs"),
        at: text(entry, "endedAt"),
        trace_id: text(entry, "traceId"),
    };
    Trace {
        read_at: text(reply, "readAt"),
        record_count: whole(reply, "recordCount"),
        failure_count: whole(reply, "failureCount"),
        slow_threshold_ms: whole(reply, "slowSpanThresholdMs"),
        slow_count: whole(reply, "slowSpanCount"),
        parse_error_count: whole(reply, "parseErrorCount"),
        top_spans: rows(reply, "topSpansByCount", |entry| SpanSummary {
            name: text(entry, "name"),
            count: whole(entry, "count"),
            failure_count: whole(entry, "failureCount"),
            average_ms: number(entry, "averageDurationMs"),
            max_ms: number(entry, "maxDurationMs"),
        }),
        slowest: rows(reply, "slowestSpans", occurrence),
        common_failures: rows(reply, "commonFailures", |entry| CommonFailure {
            name: text(entry, "name"),
            cause: text(entry, "cause"),
            count: whole(entry, "count"),
            last_seen_at: text(entry, "lastSeenAt"),
        }),
        latest_failures: rows(reply, "latestFailures", occurrence),
        logs: rows(reply, "latestWarningAndErrorLogs", |entry| LogEvent {
            span_name: text(entry, "spanName"),
            level: text(entry, "level"),
            message: text(entry, "message"),
            seen_at: text(entry, "seenAt"),
            trace_id: text(entry, "traceId"),
        }),
        partial: option(reply.get("partialFailure")).and_then(Value::as_bool).unwrap_or(false),
        error: option(reply.get("error")).and_then(|error| error.get("message")).and_then(Value::as_str).map(str::to_owned),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Bucket {
    pub(crate) avg_cpu_percent: f64,
    pub(crate) max_cpu_percent: f64,
    pub(crate) max_rss_bytes: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HistoryProcess {
    pub(crate) pid: u64,
    pub(crate) command: String,
    pub(crate) depth: u64,
    pub(crate) is_server_root: bool,
    pub(crate) cpu_seconds: f64,
    pub(crate) current_cpu: f64,
    pub(crate) avg_cpu: f64,
    pub(crate) max_cpu: f64,
    pub(crate) max_rss_bytes: f64,
}

impl HistoryProcess {
    /// Children indent relative to the shallowest child; the server root stays flush.
    pub(crate) fn visual_depth(&self, shallowest_child: Option<u64>) -> u64 {
        match (self.is_server_root, shallowest_child) {
            (false, Some(shallowest)) => self.depth.saturating_sub(shallowest) + 1,
            _ => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct History {
    pub(crate) read_at: String,
    pub(crate) sample_interval_ms: u64,
    pub(crate) retained_samples: u64,
    pub(crate) total_cpu_seconds: f64,
    pub(crate) buckets: Vec<Bucket>,
    pub(crate) processes: Vec<HistoryProcess>,
    pub(crate) error: Option<String>,
}

impl History {
    pub(crate) fn shallowest_child_depth(&self) -> Option<u64> {
        self.processes.iter().filter(|process| !process.is_server_root).map(|process| process.depth).min()
    }

    pub(crate) fn interval_label(&self) -> String {
        if self.sample_interval_ms == 0 { "On demand".into() } else { super::diagnostics::format_duration(self.sample_interval_ms as f64) }
    }
}

pub(crate) fn parse_history(reply: &Value) -> History {
    History {
        read_at: text(reply, "readAt"),
        sample_interval_ms: whole(reply, "sampleIntervalMs"),
        retained_samples: whole(reply, "retainedSampleCount"),
        total_cpu_seconds: number(reply, "totalCpuSecondsApprox"),
        buckets: rows(reply, "buckets", |entry| Bucket { avg_cpu_percent: number(entry, "avgCpuPercent"), max_cpu_percent: number(entry, "maxCpuPercent"), max_rss_bytes: number(entry, "maxRssBytes") }),
        processes: rows(reply, "topProcesses", |entry| HistoryProcess {
            pid: whole(entry, "pid"),
            command: text(entry, "command"),
            depth: whole(entry, "depth"),
            is_server_root: entry.get("isServerRoot").and_then(Value::as_bool).unwrap_or(false),
            cpu_seconds: number(entry, "cpuSecondsApprox"),
            current_cpu: number(entry, "currentCpuPercent"),
            avg_cpu: number(entry, "avgCpuPercent"),
            max_cpu: number(entry, "maxCpuPercent"),
            max_rss_bytes: number(entry, "maxRssBytes"),
        }),
        error: option(reply.get("error")).and_then(|error| error.get("message")).and_then(Value::as_str).map(str::to_owned),
    }
}

/// Bar heights in 0..=1 for the CPU chart: each bucket's peak against the highest peak shown.
pub(crate) fn bar_heights(buckets: &[Bucket]) -> Vec<f32> {
    let top = buckets.iter().map(|bucket| bucket.max_cpu_percent).fold(0.0, f64::max);
    buckets.iter().map(|bucket| if top > 0.0 { (bucket.max_cpu_percent / top) as f32 } else { 0.0 }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_time_picks_the_unit_after_rounding() {
        assert_eq!(format_cpu_time(0.0), "0s");
        assert_eq!(format_cpu_time(3.456), "3.46s");
        assert_eq!(format_cpu_time(12.04), "12s");
        assert_eq!(format_cpu_time(59.97), "1m");
        assert_eq!(format_cpu_time(90.0), "1.50m");
        assert_eq!(format_cpu_time(3600.0), "1h");
        assert_eq!(format_cpu_time(5400.0), "1.50h");
    }

    #[test]
    fn windows_and_ids_read_like_the_original() {
        assert_eq!(WINDOWS.map(|(window, _)| window_label(window)), ["5m", "15m", "30m", "1h"]);
        assert_eq!(history_request(60 * 60_000).1, json!({"windowMs": 3_600_000, "bucketMs": 300_000}));
        assert_eq!(history_request(1).1, json!({"windowMs": 900_000, "bucketMs": 60_000}));
        assert_eq!(shorten_trace_id("short"), "short");
        let long = "0123456789abcdef0123456789abcdef0123";
        assert_eq!(shorten_trace_id(long), "0123456789abcdef01...abcdef0123");
        assert_eq!(format_count(1234567), "1,234,567");
        assert_eq!(format_count(12), "12");
    }

    #[test]
    fn trace_replies_parse_with_option_errors() {
        let some = |value: Value| json!({"_tag": "Some", "value": value});
        let reply = json!({
            "readAt": "2026-01-01T00:00:00Z", "recordCount": 40, "failureCount": 2, "slowSpanThresholdMs": 1000, "slowSpanCount": 3, "parseErrorCount": 1,
            "topSpansByCount": [{"name": "a", "count": 5, "failureCount": 1, "averageDurationMs": 12.5, "maxDurationMs": 80.0}],
            "slowestSpans": [{"name": "b", "durationMs": 2500.0, "endedAt": "2026-01-01T00:00:00Z", "traceId": "t1", "spanId": "s1"}],
            "commonFailures": [{"name": "c", "cause": "boom", "count": 3, "lastSeenAt": "2026-01-01T00:00:00Z", "traceId": "t", "spanId": "s"}],
            "latestFailures": [{"name": "d", "cause": "bad", "durationMs": 5.0, "endedAt": "2026-01-01T00:00:00Z", "traceId": "t2", "spanId": "s2"}],
            "latestWarningAndErrorLogs": [{"spanName": "e", "level": "Warn", "message": "hmm", "seenAt": "2026-01-01T00:00:00Z", "traceId": "t3", "spanId": "s3"}],
            "partialFailure": some(json!(true)),
            "error": some(json!({"kind": "trace-file-read-failed", "message": "denied"})),
        });
        let trace = parse_trace(&reply);
        assert_eq!((trace.record_count, trace.failure_count, trace.slow_count, trace.parse_error_count), (40, 2, 3, 1));
        assert_eq!(trace.top_spans[0].average_ms, 12.5);
        assert_eq!(trace.slowest[0].trace_id, "t1");
        assert_eq!(trace.logs[0].level, "Warn");
        assert_eq!(trace.error_line().as_deref(), Some("Some trace files could not be read, so diagnostics may be incomplete. denied"));
        let none = parse_trace(&json!({"partialFailure": {"_tag": "None"}, "error": {"_tag": "None"}}));
        assert_eq!(none.error_line(), None);
        let failed = parse_trace(&json!({"error": some(json!({"message": "missing"}))}));
        assert_eq!(failed.error_line().as_deref(), Some("missing"));
    }

    #[test]
    fn history_replies_parse_and_indent_children_under_the_root() {
        let process = |pid: u64, depth: u64, root: bool| json!({"pid": pid, "command": "node x", "depth": depth, "isServerRoot": root, "cpuSecondsApprox": 61.0, "currentCpuPercent": 1.0, "avgCpuPercent": 2.0, "maxCpuPercent": 3.0, "maxRssBytes": 2048});
        let history = parse_history(&json!({
            "readAt": "x", "sampleIntervalMs": 0, "retainedSampleCount": 9, "totalCpuSecondsApprox": 5.0,
            "buckets": [{"avgCpuPercent": 1.0, "maxCpuPercent": 5.0, "maxRssBytes": 10}, {"avgCpuPercent": 0.0, "maxCpuPercent": 10.0, "maxRssBytes": 10}],
            "topProcesses": [process(1, 0, true), process(2, 2, false), process(3, 4, false)],
            "error": {"_tag": "None"},
        }));
        assert_eq!(history.interval_label(), "On demand");
        assert_eq!(bar_heights(&history.buckets), [0.5, 1.0]);
        let shallowest = history.shallowest_child_depth();
        assert_eq!(history.processes.iter().map(|p| p.visual_depth(shallowest)).collect::<Vec<_>>(), [0, 1, 3]);
        assert_eq!(history.error, None);
        assert_eq!(bar_heights(&[]), Vec::<f32>::new());
    }
}
