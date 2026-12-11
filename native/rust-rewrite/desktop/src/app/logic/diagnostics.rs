//! Data for the Diagnostics settings page: live server processes.
//!
//! Formatting follows `DiagnosticsSettings.logic.ts` and `lib/formatBytes.ts`;
//! the wire shapes are `ServerProcessDiagnosticsResult` and
//! `ServerSignalProcessResult` (packages/contracts/src/server.ts).

use std::collections::HashSet;

use serde_json::{Value, json};

pub(crate) fn format_bytes(value: f64) -> String {
    if value.round() < 1024.0 {
        return format!("{} B", value.round());
    }
    let scale = |value: f64| -> (f64, usize) {
        let two = format!("{value:.2}").parse::<f64>().unwrap_or(value);
        if two < 10.0 {
            return (two, 2);
        }
        let one = format!("{value:.1}").parse::<f64>().unwrap_or(value);
        if one < 100.0 {
            return (one, 1);
        }
        (format!("{value:.0}").parse::<f64>().unwrap_or(value), 0)
    };
    let units = ["KB", "MB", "GB", "TB"];
    let mut next = value / 1024.0;
    let mut unit = 0;
    let mut scaled = scale(next);
    while scaled.0 >= 1024.0 && unit < units.len() - 1 {
        next /= 1024.0;
        unit += 1;
        scaled = scale(next);
    }
    format!("{:.*} {}", scaled.1, scaled.0, units[unit])
}

pub(crate) fn format_duration(value: f64) -> String {
    let milliseconds = value.round();
    if milliseconds < 1000.0 {
        return format!("{milliseconds} ms");
    }
    let digits = if value >= 10_000.0 { 1 } else { 2 };
    let seconds = format!("{:.*}", digits, value / 1000.0);
    let trimmed = match seconds.split_once('.') {
        Some((whole, fraction)) if fraction.chars().all(|digit| digit == '0') => whole.to_owned(),
        _ => seconds,
    };
    format!("{trimmed} s")
}

pub(crate) fn process_name(command: &str) -> String {
    let Some(first) = command.split_whitespace().next() else { return command.to_owned() };
    let normalized = first.strip_prefix(['\'', '"']).unwrap_or(first);
    let normalized = normalized.strip_suffix(['\'', '"']).unwrap_or(normalized);
    normalized.split(['\\', '/']).rfind(|segment| !segment.is_empty()).unwrap_or(normalized).to_owned()
}

pub(crate) fn short_process_name(command: &str) -> String {
    let name = process_name(command);
    if name.chars().count() <= 42 {
        return name;
    }
    format!("{}...", name.chars().take(39).collect::<String>())
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Process {
    pub(crate) pid: u64,
    pub(crate) start_time_ms: u64,
    pub(crate) cpu_percent: f64,
    pub(crate) rss_bytes: f64,
    pub(crate) command: String,
    pub(crate) depth: u64,
    pub(crate) child_pids: Vec<u64>,
}

impl Process {
    /// `formatProcessType`.
    pub(crate) fn kind(&self) -> &'static str {
        if self.depth > 0 {
            return "Subprocess";
        }
        let lower = self.command.to_lowercase();
        let agent = ["codex", "claude", "opencode", "cursor"].iter().any(|word| {
            lower.match_indices(word).any(|(at, _)| {
                let word_char = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
                !word_char(lower[..at].chars().next_back()) && !word_char(lower[at + word.len()..].chars().next())
            })
        });
        if agent { "Agent" } else { "Process" }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Processes {
    pub(crate) server_pid: u64,
    pub(crate) read_at: String,
    pub(crate) count: u64,
    pub(crate) total_rss_bytes: f64,
    pub(crate) total_cpu_percent: f64,
    pub(crate) processes: Vec<Process>,
    pub(crate) error: Option<String>,
}

pub(crate) fn request() -> (&'static str, Value) {
    ("server.getProcessDiagnostics", json!({}))
}

pub(crate) fn option(value: Option<&Value>) -> Option<&Value> {
    let value = value?;
    (value.get("_tag").and_then(Value::as_str) == Some("Some")).then(|| value.get("value")).flatten()
}

pub(crate) fn parse(reply: &Value) -> Processes {
    let number = |value: &Value, key: &str| value.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let whole = |value: &Value, key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
    let processes = reply
        .get("processes")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| Process {
                    pid: whole(entry, "pid"),
                    start_time_ms: whole(entry, "startTimeMs"),
                    cpu_percent: number(entry, "cpuPercent"),
                    rss_bytes: number(entry, "rssBytes"),
                    command: entry.get("command").and_then(Value::as_str).unwrap_or("").to_owned(),
                    depth: whole(entry, "depth"),
                    child_pids: entry
                        .get("childPids")
                        .and_then(Value::as_array)
                        .map(|pids| pids.iter().filter_map(Value::as_u64).collect())
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();
    Processes {
        server_pid: whole(reply, "serverPid"),
        read_at: reply.get("readAt").and_then(Value::as_str).unwrap_or("").to_owned(),
        count: whole(reply, "processCount"),
        total_rss_bytes: number(reply, "totalRssBytes"),
        total_cpu_percent: number(reply, "totalCpuPercent"),
        processes,
        error: option(reply.get("error")).and_then(|error| error.get("message")).and_then(Value::as_str).map(str::to_owned),
    }
}

/// `visibleProcessTree`: a collapsed process hides everything deeper that follows it.
pub(crate) fn visible_tree<'a>(processes: &'a [Process], collapsed: &HashSet<u64>) -> Vec<&'a Process> {
    let mut visible = Vec::new();
    let mut hidden_below: Option<u64> = None;
    for process in processes {
        if let Some(depth) = hidden_below {
            if process.depth > depth {
                continue;
            }
            hidden_below = None;
        }
        visible.push(process);
        if collapsed.contains(&process.pid) {
            hidden_below = Some(process.depth);
        }
    }
    visible
}

pub(crate) fn signal_request(process: &Process, signal: &str) -> (&'static str, Value) {
    ("server.signalProcess", json!({"pid": process.pid, "startTimeMs": process.start_time_ms, "signal": signal}))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SignalOutcome {
    Sent,
    AlreadyExited,
    Failed(String),
}

pub(crate) fn signal_outcome(reply: &Value, signal: &str) -> SignalOutcome {
    if reply.get("signaled").and_then(Value::as_bool) == Some(true) {
        return SignalOutcome::Sent;
    }
    let message = option(reply.get("message")).and_then(Value::as_str);
    let stale = ["not a live descendant", "not a signalable T3 backend descendant", "no longer matches the selected process identity"];
    if message.is_some_and(|message| stale.iter().any(|text| message.contains(text))) {
        return SignalOutcome::AlreadyExited;
    }
    SignalOutcome::Failed(message.map_or_else(|| format!("Failed to send {signal}."), str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u64, depth: u64, command: &str) -> Process {
        Process { pid, start_time_ms: 1, cpu_percent: 0.0, rss_bytes: 0.0, command: command.into(), depth, child_pids: Vec::new() }
    }

    #[test]
    fn bytes_read_like_the_original_formatter() {
        let cases = [
            (0.0, "0 B"),
            (1023.0, "1023 B"),
            (1023.4, "1023 B"),
            (1024.0, "1.00 KB"),
            (1536.0, "1.50 KB"),
            (10240.0, "10.0 KB"),
            (1073322393.6, "1.00 GB"),
            (5905580032.0, "5.50 GB"),
            (123456789.0, "118 MB"),
            (1e13, "9.09 TB"),
            (104309024.0, "99.5 MB"),
        ];
        for (value, expected) in cases {
            assert_eq!(format_bytes(value), expected, "{value}");
        }
    }

    #[test]
    fn durations_trim_whole_seconds() {
        let cases = [(0.4, "0 ms"), (999.6, "1 s"), (1000.0, "1 s"), (1500.0, "1.50 s"), (2000.0, "2 s"), (9999.0, "10 s"), (12345.0, "12.3 s"), (60000.0, "60 s")];
        for (value, expected) in cases {
            assert_eq!(format_duration(value), expected, "{value}");
        }
    }

    #[test]
    fn process_names_come_from_the_first_token() {
        assert_eq!(process_name("/usr/bin/node --inspect x.js"), "node");
        assert_eq!(process_name("bash -lc ls"), "bash");
        assert_eq!(process_name("  "), "  ");
        assert_eq!(process_name("/"), "/");
        assert_eq!(short_process_name(&"a".repeat(50)), format!("{}...", "a".repeat(39)));
        assert_eq!(short_process_name("short"), "short");
    }

    #[test]
    fn process_types_follow_depth_and_agent_names() {
        assert_eq!(process(1, 1, "codex app-server").kind(), "Subprocess");
        assert_eq!(process(1, 0, "/opt/Codex app-server").kind(), "Agent");
        assert_eq!(process(1, 0, "claude --print").kind(), "Agent");
        assert_eq!(process(1, 0, "codexify").kind(), "Process");
        assert_eq!(process(1, 0, "node server.js").kind(), "Process");
    }

    #[test]
    fn collapsing_a_process_hides_its_deeper_followers() {
        let processes = [process(1, 0, "a"), process(2, 1, "b"), process(3, 2, "c"), process(4, 1, "d"), process(5, 0, "e")];
        let pids = |collapsed: &[u64]| -> Vec<u64> {
            visible_tree(&processes, &collapsed.iter().copied().collect()).iter().map(|process| process.pid).collect()
        };
        assert_eq!(pids(&[]), [1, 2, 3, 4, 5]);
        assert_eq!(pids(&[2]), [1, 2, 4, 5]);
        assert_eq!(pids(&[1]), [1, 5]);
    }

    #[test]
    fn replies_parse_with_option_errors_and_signal_outcomes() {
        let reply = json!({
            "serverPid": 7, "readAt": "2026-01-01T00:00:00Z", "processCount": 1,
            "totalRssBytes": 2048, "totalCpuPercent": 1.5,
            "processes": [{"pid": 7, "startTimeMs": 99, "ppid": 1, "pgid": {"_tag": "None"}, "status": "S",
                "cpuPercent": 1.5, "rssBytes": 2048, "elapsed": "01:00", "command": "node x", "depth": 0, "childPids": [8]}],
            "error": {"_tag": "Some", "value": {"message": "partial"}},
        });
        let parsed = parse(&reply);
        assert_eq!((parsed.server_pid, parsed.count, parsed.error.as_deref()), (7, 1, Some("partial")));
        assert_eq!(parsed.processes[0].child_pids, [8]);
        assert_eq!(parse(&json!({"error": {"_tag": "None"}})).error, None);
        let (tag, payload) = signal_request(&parsed.processes[0], "SIGINT");
        assert_eq!((tag, payload), ("server.signalProcess", json!({"pid": 7, "startTimeMs": 99, "signal": "SIGINT"})));
        assert_eq!(signal_outcome(&json!({"signaled": true}), "SIGINT"), SignalOutcome::Sent);
        assert_eq!(
            signal_outcome(&json!({"signaled": false, "message": {"_tag": "Some", "value": "Process 8 is not a live descendant of the server."}}), "SIGKILL"),
            SignalOutcome::AlreadyExited
        );
        let stale = json!({"signaled": false, "message": {"_tag": "Some", "value": "Process 8 is not a signalable T3 backend descendant."}});
        assert_eq!(signal_outcome(&stale, "SIGINT"), SignalOutcome::AlreadyExited);
        assert_eq!(signal_outcome(&json!({"signaled": false, "message": {"_tag": "None"}}), "SIGKILL"), SignalOutcome::Failed("Failed to send SIGKILL.".into()));
    }
}
