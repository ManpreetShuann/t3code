//! `server.getProcessDiagnostics` and `server.signalProcess`, as
//! apps/server/src/diagnostics/ProcessDiagnostics.ts serves them: the server's
//! descendant processes, and SIGINT/SIGKILL for one of them only. A process is
//! signalled only when it is still a descendant of this server with the same
//! start time the client saw; the server itself and any other PID are refused.
//! Linux reads `/proc`; elsewhere the list is empty with an error message.

use std::{collections::HashMap, time::Duration};

use serde_json::{Value, json};

use super::host::{iso_millis, now_millis};

const MAX_SCANNED: usize = 32_768;
const MAX_COMMAND_CHARS: usize = 4_096;
const CPU_SAMPLE_GAP: Duration = Duration::from_millis(200);
/// `USER_HZ`, fixed at 100 on every Linux ABI.
const CLOCK_TICKS: u64 = 100;

#[derive(Clone)]
struct Process {
    pid: u32,
    ppid: u32,
    state: char,
    cpu_ticks: u64,
    start_ticks: u64,
    rss_pages: u64,
    comm: String,
}

fn parse_stat(pid: u32, text: &str) -> Option<Process> {
    // The command name sits in parentheses and may itself hold spaces or ')'.
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?.to_owned();
    let fields: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    let number = |index: usize| {
        fields
            .get(index)
            .and_then(|field| field.parse::<u64>().ok())
    };
    Some(Process {
        pid,
        state: fields.first()?.chars().next()?,
        ppid: number(1)? as u32,
        cpu_ticks: number(11)? + number(12)?,
        start_ticks: number(19)?,
        rss_pages: number(21)?,
        comm,
    })
}

fn scan() -> Vec<Process> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .take(MAX_SCANNED)
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
            parse_stat(
                pid,
                &std::fs::read_to_string(entry.path().join("stat")).ok()?,
            )
        })
        .collect()
}

/// Descendants of `root`, breadth first, with their depth below it.
fn descendants(processes: &[Process], root: u32) -> Vec<(Process, usize)> {
    let mut children: HashMap<u32, Vec<&Process>> = HashMap::new();
    for process in processes {
        children.entry(process.ppid).or_default().push(process);
    }
    let mut found = Vec::new();
    let mut frontier = vec![(root, 0)];
    while let Some((pid, depth)) = frontier.pop() {
        for child in children.get(&pid).into_iter().flatten() {
            if child.pid == root
                || found
                    .iter()
                    .any(|(seen, _): &(Process, usize)| seen.pid == child.pid)
            {
                continue;
            }
            found.push(((*child).clone(), depth + 1));
            frontier.push((child.pid, depth + 1));
        }
    }
    found.sort_by_key(|(process, depth)| (*depth, process.pid));
    found
}

fn boot_time_secs() -> Option<u64> {
    std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
}

fn start_time_ms(boot: u64, process: &Process) -> u64 {
    boot * 1000 + process.start_ticks * 1000 / CLOCK_TICKS
}

fn status(state: char) -> &'static str {
    match state {
        'R' => "Running",
        'S' => "Sleeping",
        'D' => "Waiting",
        'Z' => "Zombie",
        'T' | 't' => "Stopped",
        'I' => "Idle",
        'X' | 'x' => "Dead",
        _ => "Unknown",
    }
}

fn format_elapsed(run_time_ms: u64) -> String {
    let total = run_time_ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn command(process: &Process) -> String {
    let raw = std::fs::read(format!("/proc/{}/cmdline", process.pid)).unwrap_or_default();
    let joined: String = String::from_utf8_lossy(&raw)
        .split('\0')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_COMMAND_CHARS)
        .collect();
    let joined = joined.trim();
    if !joined.is_empty() {
        joined.to_owned()
    } else if !process.comm.trim().is_empty() {
        process.comm.trim().to_owned()
    } else {
        "unknown".into()
    }
}

/// Resident memory from `VmRSS`, falling back to the stat page count.
fn rss_bytes(process: &Process) -> u64 {
    std::fs::read_to_string(format!("/proc/{}/status", process.pid))
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmRSS:")?
                    .trim()
                    .strip_suffix(" kB")?
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
        })
        .map(|kib| kib * 1024)
        .unwrap_or(process.rss_pages * 4096)
}

fn option(value: Option<Value>) -> Value {
    match value {
        Some(value) => json!({"_tag": "Some", "value": value}),
        None => json!({"_tag": "None"}),
    }
}

pub async fn read() -> Value {
    let server_pid = std::process::id();
    if !cfg!(target_os = "linux") {
        return json!({
            "serverPid": server_pid,
            "readAt": iso_millis(now_millis()),
            "processCount": 0,
            "totalRssBytes": 0,
            "totalCpuPercent": 0,
            "processes": [],
            "error": option(Some(json!({"message": "Process diagnostics are only available on Linux."}))),
        });
    }
    let first: HashMap<u32, u64> = descendants(&scan(), server_pid)
        .into_iter()
        .map(|(process, _)| (process.pid, process.cpu_ticks))
        .collect();
    tokio::time::sleep(CPU_SAMPLE_GAP).await;
    let now = now_millis();
    let boot = boot_time_secs().unwrap_or(0);
    let found = descendants(&scan(), server_pid);
    let gap_ticks = CPU_SAMPLE_GAP.as_secs_f64() * CLOCK_TICKS as f64;
    let processes: Vec<Value> = found
        .iter()
        .map(|(process, depth)| {
            let started = start_time_ms(boot, process);
            let cpu_percent = first
                .get(&process.pid)
                .map(|before| process.cpu_ticks.saturating_sub(*before) as f64 / gap_ticks * 100.0)
                .unwrap_or(0.0);
            let child_pids: Vec<u32> = found
                .iter()
                .filter(|(child, _)| child.ppid == process.pid)
                .map(|(child, _)| child.pid)
                .collect();
            json!({
                "pid": process.pid,
                "startTimeMs": started,
                "ppid": process.ppid,
                "pgid": option(None),
                "status": status(process.state),
                "cpuPercent": cpu_percent,
                "rssBytes": rss_bytes(process),
                "elapsed": format_elapsed(now.saturating_sub(started)),
                "command": command(process),
                "depth": depth.saturating_sub(1),
                "childPids": child_pids,
            })
        })
        .collect();
    let total_rss: u64 = processes
        .iter()
        .filter_map(|entry| entry["rssBytes"].as_u64())
        .sum();
    let total_cpu: f64 = processes
        .iter()
        .filter_map(|entry| entry["cpuPercent"].as_f64())
        .sum();
    json!({
        "serverPid": server_pid,
        "readAt": iso_millis(now),
        "processCount": processes.len(),
        "totalRssBytes": total_rss,
        "totalCpuPercent": total_cpu,
        "processes": processes,
        "error": option(None),
    })
}

pub struct SignalInput {
    pub pid: u32,
    pub start_time_ms: u64,
    pub signal: &'static str,
}

fn positive_int(value: Option<&Value>) -> Option<u64> {
    value?.as_u64().filter(|n| *n > 0)
}

pub fn decode_signal(payload: &Value) -> Result<SignalInput, String> {
    let pid = positive_int(payload.get("pid"))
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or("pid: expected a positive integer")?;
    let start_time_ms = payload
        .get("startTimeMs")
        .and_then(Value::as_u64)
        .ok_or("startTimeMs: expected a non-negative integer")?;
    let signal = match payload.get("signal").and_then(Value::as_str) {
        Some("SIGINT") => "SIGINT",
        Some("SIGKILL") => "SIGKILL",
        _ => return Err("signal: expected \"SIGINT\" | \"SIGKILL\"".into()),
    };
    Ok(SignalInput {
        pid,
        start_time_ms,
        signal,
    })
}

fn signal_result(input: &SignalInput, signaled: bool, message: Option<String>) -> Value {
    json!({
        "pid": input.pid,
        "signal": input.signal,
        "signaled": signaled,
        "message": option(message.map(Value::String)),
    })
}

#[cfg(unix)]
fn send(pid: u32, signal: &str) -> std::io::Result<()> {
    use rustix::process::{Pid, Signal, kill_process};
    let pid = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| std::io::Error::other("invalid pid"))?;
    let signal = if signal == "SIGKILL" {
        Signal::KILL
    } else {
        Signal::INT
    };
    kill_process(pid, signal).map_err(Into::into)
}

#[cfg(not(unix))]
fn send(_pid: u32, _signal: &str) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "signals are not supported on this platform",
    ))
}

pub fn signal(input: &SignalInput) -> Value {
    if input.pid == std::process::id() {
        return signal_result(
            input,
            false,
            Some("Refusing to signal the T3 server process.".into()),
        );
    }
    if !cfg!(target_os = "linux") {
        return signal_result(
            input,
            false,
            Some(format!(
                "Could not refresh process {}; refusing to signal a stale identity.",
                input.pid
            )),
        );
    }
    let boot = boot_time_secs().unwrap_or(0);
    let selected = descendants(&scan(), std::process::id())
        .into_iter()
        .find(|(process, _)| {
            process.pid == input.pid && start_time_ms(boot, process) == input.start_time_ms
        });
    if selected.is_none() {
        return signal_result(
            input,
            false,
            Some(format!(
                "Process {} no longer matches the selected process identity.",
                input.pid
            )),
        );
    }
    match send(input.pid, input.signal) {
        Ok(()) => signal_result(input, true, None),
        Err(_) => signal_result(
            input,
            false,
            Some(format!(
                "Failed to signal process {} with {}.",
                input.pid, input.signal
            )),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_with_odd_names_parse() {
        let line = "42 (a) b (c)) S 7 42 42 0 -1 0 0 0 0 0 30 12 0 0 20 0 1 0 5000 1000 300 0";
        let process = parse_stat(42, line).unwrap();
        assert_eq!(process.comm, "a) b (c)");
        assert_eq!(
            (process.ppid, process.state, process.cpu_ticks),
            (7, 'S', 42)
        );
        assert_eq!((process.start_ticks, process.rss_pages), (5000, 300));
    }

    #[test]
    fn elapsed_formats_like_the_original() {
        assert_eq!(format_elapsed(59_999), "0:59");
        assert_eq!(format_elapsed(3_600_000 + 61_000), "1:01:01");
    }
}
