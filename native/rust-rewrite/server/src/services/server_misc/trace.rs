//! `server.getTraceDiagnostics`, as apps/server/src/diagnostics/TraceDiagnostics.ts
//! reads it: the server's own NDJSON trace file and its rotated backups,
//! aggregated into span, failure and log summaries.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};

use super::wire;

const DEFAULT_SLOW_SPAN_THRESHOLD_MS: f64 = 1_000.0;
const TOP_LIMIT: usize = 10;
const RECENT_LIMIT: usize = 20;
/// `traceMaxFiles` in apps/server/src/config.ts.
const MAX_FILES: usize = 10;

/// The streaming requests of `WsRpcGroup`: a subscription's span lasts until
/// the client unsubscribes, so its duration is not latency.
const STREAMING_RPC_METHODS: [&str; 34] = [
    "cloud.installRelayClient",
    "git.runStackedAction",
    "orchestration.searchThreadStream",
    "orchestration.subscribeCommandOutput",
    "orchestration.subscribePromptSuggestion",
    "orchestration.subscribeShell",
    "orchestration.subscribeThread",
    "peerLinks.subscribeThread",
    "provider.auth.subscribe",
    "provider.chatgpt.handoff.subscribe",
    "provider.install.subscribe",
    "pullRequests.subscribeLinkedThreadRefreshes",
    "pullRequests.subscribeRefreshes",
    "scheduledTasks.subscribe",
    "server.getDatabaseStorage",
    "server.getStorageCleanupReport",
    "server.updateServerWithProgress",
    "subscribeAuthAccess",
    "subscribeDeviceState",
    "subscribeDiscoveredLocalServers",
    "subscribeHtmlPreviewTheme",
    "subscribePreviewEvents",
    "subscribeProjectClones",
    "subscribeResourceTelemetry",
    "subscribeServerConfig",
    "subscribeServerLifecycle",
    "subscribeTerminalMetadata",
    "subscribeVcsBranch",
    "subscribeVcsStatus",
    "subscribeWorktreeSetup",
    "terminal.attach",
    "terminal.observe",
    "workflows.counts",
    "workflows.subscribe",
];

pub fn trace_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("logs").join("server.trace.ndjson")
}

/// `toRotatedTracePaths`: the oldest backup first, the live file last.
fn rotated_paths(trace_file_path: &Path, max_files: usize) -> Vec<String> {
    let text = trace_file_path.to_string_lossy().into_owned();
    let mut paths: Vec<String> = (0..max_files)
        .map(|index| format!("{text}.{}", max_files - index))
        .collect();
    paths.push(text);
    paths
}

fn string_value(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn number_value(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

/// Nanoseconds as a decimal string, truncated to milliseconds.
fn unix_nano_millis(value: Option<&Value>) -> Option<i64> {
    let text = string_value(value)?;
    text.trim()
        .parse::<i128>()
        .ok()
        .map(|nanos| (nanos / 1_000_000) as i64)
}

#[derive(Default)]
struct SpanTotals {
    count: u64,
    failure_count: u64,
    total_duration_ms: f64,
    max_duration_ms: f64,
}

struct Occurrence {
    name: String,
    duration_ms: f64,
    ended_at_ms: i64,
    trace_id: String,
    span_id: String,
}

struct RecentFailure {
    occurrence: Occurrence,
    cause: String,
}

struct LogEvent {
    span_name: String,
    level: String,
    message: String,
    seen_at_ms: i64,
    trace_id: String,
    span_id: String,
}

struct FailureSummary {
    name: String,
    cause: String,
    count: u64,
    last_seen_at_ms: i64,
    trace_id: String,
    span_id: String,
}

#[derive(Default)]
struct Aggregator {
    slow_span_threshold_ms: f64,
    parse_error_count: u64,
    record_count: u64,
    failure_count: u64,
    interruption_count: u64,
    slow_span_count: u64,
    first_span_at_ms: Option<i64>,
    last_span_at_ms: Option<i64>,
    span_order: Vec<String>,
    spans_by_name: HashMap<String, SpanTotals>,
    failure_order: Vec<String>,
    failures_by_key: HashMap<String, FailureSummary>,
    latest_failures: Vec<RecentFailure>,
    slowest_spans: Vec<Occurrence>,
    latest_logs: Vec<LogEvent>,
    log_level_counts: HashMap<String, u64>,
}

/// `insertBounded`: keep the list sorted and no longer than `limit`.
fn insert_bounded<T>(
    items: &mut Vec<T>,
    item: T,
    limit: usize,
    order: impl Fn(&T, &T) -> std::cmp::Ordering,
) {
    if items.len() >= limit
        && items
            .last()
            .is_some_and(|last| order(&item, last) != std::cmp::Ordering::Less)
    {
        return;
    }
    items.push(item);
    items.sort_by(&order);
    items.truncate(limit);
}

impl Aggregator {
    fn new(slow_span_threshold_ms: f64) -> Self {
        Self {
            slow_span_threshold_ms,
            ..Self::default()
        }
    }

    fn add_line(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(line) else {
            self.parse_error_count += 1;
            return;
        };
        let Some(record) = parsed.as_object() else {
            self.parse_error_count += 1;
            return;
        };
        let name = string_value(record.get("name"));
        let trace_id = string_value(record.get("traceId"));
        let span_id = string_value(record.get("spanId"));
        let duration_ms = number_value(record.get("durationMs"));
        let ended_at_ms = unix_nano_millis(record.get("endTimeUnixNano"));
        let started_at_ms = unix_nano_millis(record.get("startTimeUnixNano"));
        let (Some(name), Some(trace_id), Some(span_id), Some(duration_ms), Some(ended_at_ms)) =
            (name, trace_id, span_id, duration_ms, ended_at_ms)
        else {
            self.parse_error_count += 1;
            return;
        };

        self.record_count += 1;
        if let Some(started_at_ms) = started_at_ms
            && self
                .first_span_at_ms
                .is_none_or(|first| started_at_ms < first)
        {
            self.first_span_at_ms = Some(started_at_ms);
        }
        if self.last_span_at_ms.is_none_or(|last| ended_at_ms > last) {
            self.last_span_at_ms = Some(ended_at_ms);
        }

        let empty = Map::new();
        let status = record
            .get("status")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let attributes = record
            .get("attributes")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let exit_tag = record
            .get("exit")
            .and_then(Value::as_object)
            .and_then(|exit| string_value(exit.get("_tag")));
        let status_code = status.get("code").and_then(Value::as_str);
        let status_message = status.get("message").and_then(Value::as_str);
        let is_failure = exit_tag.as_deref() == Some("Failure") || status_code == Some("2");
        let is_interrupted = exit_tag.as_deref() == Some("Interrupted")
            || attributes.get("effect.fiber.interrupted") == Some(&Value::Bool(true))
            || (status_code == Some("1") && status_message == Some("Interrupted"));
        if is_failure {
            self.failure_count += 1;
        }
        if is_interrupted {
            self.interruption_count += 1;
        }

        if !self.spans_by_name.contains_key(&name) {
            self.span_order.push(name.clone());
        }
        let totals = self.spans_by_name.entry(name.clone()).or_default();
        totals.count += 1;
        totals.total_duration_ms += duration_ms;
        totals.max_duration_ms = totals.max_duration_ms.max(duration_ms);
        if is_failure {
            totals.failure_count += 1;
        }

        let closed_subscription = is_interrupted
            && string_value(attributes.get("rpc.method"))
                .is_some_and(|method| STREAMING_RPC_METHODS.contains(&method.as_str()));
        if !closed_subscription {
            if duration_ms >= self.slow_span_threshold_ms {
                self.slow_span_count += 1;
            }
            insert_bounded(
                &mut self.slowest_spans,
                Occurrence {
                    name: name.clone(),
                    duration_ms,
                    ended_at_ms,
                    trace_id: trace_id.clone(),
                    span_id: span_id.clone(),
                },
                TOP_LIMIT,
                |left, right| {
                    right
                        .duration_ms
                        .partial_cmp(&left.duration_ms)
                        .unwrap_or(std::cmp::Ordering::Equal)
                },
            );
        }

        if is_failure {
            let cause = if exit_tag.as_deref() == Some("Failure") {
                record
                    .get("exit")
                    .and_then(Value::as_object)
                    .and_then(|exit| string_value(exit.get("cause")))
                    .map(|cause| cause.trim().to_owned())
                    .filter(|cause| !cause.is_empty())
                    .unwrap_or_else(|| "Failure".to_owned())
            } else {
                status_message
                    .map(|message| message.trim().to_owned())
                    .filter(|message| !message.is_empty())
                    .unwrap_or_else(|| "Failure".to_owned())
            };
            insert_bounded(
                &mut self.latest_failures,
                RecentFailure {
                    occurrence: Occurrence {
                        name: name.clone(),
                        duration_ms,
                        ended_at_ms,
                        trace_id: trace_id.clone(),
                        span_id: span_id.clone(),
                    },
                    cause: cause.clone(),
                },
                RECENT_LIMIT,
                |left, right| {
                    right
                        .occurrence
                        .ended_at_ms
                        .cmp(&left.occurrence.ended_at_ms)
                },
            );
            let key = format!("{name}\0{cause}");
            match self.failures_by_key.get_mut(&key) {
                Some(existing) => {
                    existing.count += 1;
                    if ended_at_ms > existing.last_seen_at_ms {
                        existing.last_seen_at_ms = ended_at_ms;
                        existing.trace_id = trace_id.clone();
                        existing.span_id = span_id.clone();
                    }
                }
                None => {
                    self.failure_order.push(key.clone());
                    self.failures_by_key.insert(
                        key,
                        FailureSummary {
                            name: name.clone(),
                            cause,
                            count: 1,
                            last_seen_at_ms: ended_at_ms,
                            trace_id: trace_id.clone(),
                            span_id: span_id.clone(),
                        },
                    );
                }
            }
        }

        if let Some(events) = record.get("events").and_then(Value::as_array) {
            for event in events {
                let Some(event) = event.as_object() else {
                    continue;
                };
                let event_attributes = event
                    .get("attributes")
                    .and_then(Value::as_object)
                    .unwrap_or(&empty);
                let Some(level) = string_value(event_attributes.get("effect.logLevel")) else {
                    continue;
                };
                *self.log_level_counts.entry(level.clone()).or_insert(0) += 1;
                if !matches!(
                    level.to_lowercase().as_str(),
                    "warning" | "warn" | "error" | "fatal"
                ) {
                    continue;
                }
                let seen_at_ms = unix_nano_millis(event.get("timeUnixNano")).unwrap_or(ended_at_ms);
                let message = string_value(event.get("name"))
                    .map(|name| name.trim().to_owned())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| "Log event".to_owned());
                insert_bounded(
                    &mut self.latest_logs,
                    LogEvent {
                        span_name: name.clone(),
                        level,
                        message,
                        seen_at_ms,
                        trace_id: trace_id.clone(),
                        span_id: span_id.clone(),
                    },
                    RECENT_LIMIT,
                    |left, right| right.seen_at_ms.cmp(&left.seen_at_ms),
                );
            }
        }
    }

    fn finish(
        self,
        trace_file_path: &str,
        scanned: &[String],
        read_at_ms: i64,
        error: Option<(&'static str, String)>,
        partial_failure: bool,
    ) -> Value {
        let mut top_spans: Vec<(u64, f64, Value)> = self
            .span_order
            .iter()
            .filter_map(|name| {
                let totals = self.spans_by_name.get(name)?;
                Some((
                    totals.count,
                    totals.max_duration_ms,
                    json!({
                        "name": name,
                        "count": totals.count,
                        "failureCount": totals.failure_count,
                        "totalDurationMs": wire::float(totals.total_duration_ms),
                        "averageDurationMs": wire::float(if totals.count > 0 {
                            totals.total_duration_ms / totals.count as f64
                        } else {
                            0.0
                        }),
                        "maxDurationMs": wire::float(totals.max_duration_ms),
                    }),
                ))
            })
            .collect();
        top_spans.sort_by(|left, right| {
            right.0.cmp(&left.0).then(
                right
                    .1
                    .partial_cmp(&left.1)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
        });
        top_spans.truncate(TOP_LIMIT);

        let mut common_failures: Vec<&FailureSummary> = self
            .failure_order
            .iter()
            .filter_map(|key| self.failures_by_key.get(key))
            .collect();
        common_failures.sort_by(|left, right| {
            right
                .count
                .cmp(&left.count)
                .then(right.last_seen_at_ms.cmp(&left.last_seen_at_ms))
        });
        common_failures.truncate(TOP_LIMIT);

        let mut level_counts = Map::new();
        for (level, count) in &self.log_level_counts {
            level_counts.insert(level.clone(), json!(count));
        }

        json!({
            "traceFilePath": trace_file_path,
            "scannedFilePaths": scanned,
            "readAt": wire::iso_millis(read_at_ms),
            "recordCount": self.record_count,
            "parseErrorCount": self.parse_error_count,
            "firstSpanAt": wire::option(self.first_span_at_ms.map(|at| json!(wire::iso_millis(at)))),
            "lastSpanAt": wire::option(self.last_span_at_ms.map(|at| json!(wire::iso_millis(at)))),
            "failureCount": self.failure_count,
            "interruptionCount": self.interruption_count,
            "slowSpanThresholdMs": self.slow_span_threshold_ms as i64,
            "slowSpanCount": self.slow_span_count,
            "logLevelCounts": Value::Object(level_counts),
            "topSpansByCount": top_spans.into_iter().map(|(_, _, value)| value).collect::<Vec<_>>(),
            "slowestSpans": self.slowest_spans.iter().map(|span| json!({
                "name": span.name,
                "durationMs": wire::float(span.duration_ms),
                "endedAt": wire::iso_millis(span.ended_at_ms),
                "traceId": span.trace_id,
                "spanId": span.span_id,
            })).collect::<Vec<_>>(),
            "commonFailures": common_failures.iter().map(|failure| json!({
                "name": failure.name,
                "cause": failure.cause,
                "count": failure.count,
                "lastSeenAt": wire::iso_millis(failure.last_seen_at_ms),
                "traceId": failure.trace_id,
                "spanId": failure.span_id,
            })).collect::<Vec<_>>(),
            "latestFailures": self.latest_failures.iter().map(|failure| json!({
                "name": failure.occurrence.name,
                "cause": failure.cause,
                "durationMs": wire::float(failure.occurrence.duration_ms),
                "endedAt": wire::iso_millis(failure.occurrence.ended_at_ms),
                "traceId": failure.occurrence.trace_id,
                "spanId": failure.occurrence.span_id,
            })).collect::<Vec<_>>(),
            "latestWarningAndErrorLogs": self.latest_logs.iter().map(|event| json!({
                "spanName": event.span_name,
                "level": event.level,
                "message": event.message,
                "seenAt": wire::iso_millis(event.seen_at_ms),
                "traceId": event.trace_id,
                "spanId": event.span_id,
            })).collect::<Vec<_>>(),
            "partialFailure": wire::option(partial_failure.then_some(json!(true))),
            "error": wire::option(error.map(|(kind, message)| json!({
                "kind": kind,
                "message": message,
            }))),
        })
    }
}

pub fn read(state_dir: &Path) -> Value {
    let trace_file_path = trace_file_path(state_dir);
    let trace_file_text = trace_file_path.to_string_lossy().into_owned();
    let scanned = rotated_paths(&trace_file_path, MAX_FILES);
    let mut aggregator = Aggregator::new(DEFAULT_SLOW_SPAN_THRESHOLD_MS);
    let read_at_ms = wire::now_millis();
    let mut found = false;
    let mut read_failure: Option<String> = None;
    for path in &scanned {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                found = true;
                for line in text.split('\n') {
                    aggregator.add_line(line);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) if read_failure.is_some() => {}
            Err(_) => {
                read_failure = Some(format!("Failed to read local trace file '{path}'."));
            }
        }
    }
    let error = read_failure
        .clone()
        .map(|message| ("trace-file-read-failed", message));
    if !found {
        let error = error.unwrap_or((
            "trace-file-not-found",
            "No local trace files were found.".to_owned(),
        ));
        return Aggregator::new(DEFAULT_SLOW_SPAN_THRESHOLD_MS).finish(
            &trace_file_text,
            &scanned,
            read_at_ms,
            Some(error),
            false,
        );
    }
    let partial = error.is_some();
    aggregator.finish(&trace_file_text, &scanned, read_at_ms, error, partial)
}
