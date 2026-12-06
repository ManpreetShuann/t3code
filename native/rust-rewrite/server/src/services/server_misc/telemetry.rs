//! Resource telemetry: a `/proc` sampler in place of the original's native
//! resource-monitor sidecar, the process merge model of
//! apps/server/src/resourceTelemetry/Model.ts, the history builder of
//! ResourceTelemetryHistory.ts, and the legacy backend view that
//! apps/server/src/diagnostics/ProcessResourceMonitor.ts serves.
//!
//! This lane has no Electron host and no sidecar, so every sampled process is
//! `server` or `server-child`; the Electron and desktop branches of the
//! original merge are therefore not ported.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{LazyLock, Mutex},
    time::Instant,
};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::wire;

const MAX_DELTA_INTERVAL_MS: i64 = 30_000;
const MAX_HISTORY_WINDOW_MS: i64 = 60 * 60_000;
/// `SAMPLE_INTERVAL_MS` and `IDLE_SAMPLE_INTERVAL_MS` in NativeTelemetryClient.ts.
const SAMPLE_INTERVAL_MS: i64 = 1_000;
const IDLE_SAMPLE_INTERVAL_MS: i64 = 0;
const MAX_SCANNED: usize = 32_768;
const MAX_COMMAND_CHARS: usize = 4_096;
/// `USER_HZ`, fixed at 100 on every Linux ABI.
const CLOCK_TICKS: i64 = 100;

// ── Sampling ─────────────────────────────────────────────────────────

/// One process as the original's `ResourceMonitorProcessSample` carries it.
#[derive(Clone)]
struct Raw {
    pid: u32,
    ppid: u32,
    start_time_ms: i64,
    run_time_ms: i64,
    name: String,
    command: String,
    status: &'static str,
    cpu_percent: f64,
    cpu_time_ms: i64,
    resident_bytes: u64,
    virtual_bytes: u64,
    io_read_bytes: u64,
    io_write_bytes: u64,
    io_semantics: &'static str,
}

#[derive(Clone)]
struct Sample {
    sampled_at_ms: i64,
    processes: Vec<Raw>,
}

struct Stat {
    pid: u32,
    ppid: u32,
    state: char,
    cpu_ticks: i64,
    start_ticks: i64,
    vsize: u64,
    rss_pages: u64,
    comm: String,
}

fn parse_stat(pid: u32, text: &str) -> Option<Stat> {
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
    Some(Stat {
        pid,
        state: fields.first()?.chars().next()?,
        ppid: number(1)? as u32,
        cpu_ticks: (number(11)? + number(12)?) as i64,
        start_ticks: number(19)? as i64,
        vsize: number(20)?,
        rss_pages: number(21)?,
        comm,
    })
}

fn status_name(state: char) -> &'static str {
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

fn boot_time_secs() -> Option<i64> {
    std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
}

fn resident_bytes(pid: u32, stat: &Stat) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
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
        .unwrap_or(stat.rss_pages * 4096)
}

/// `read_bytes`/`write_bytes` are storage I/O; an unreadable file means the
/// original's `unavailable` semantics.
fn io_bytes(pid: u32) -> (u64, u64, &'static str) {
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/io")) else {
        return (0, 0, "unavailable");
    };
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    (field("read_bytes:"), field("write_bytes:"), "storage")
}

fn command(pid: u32, stat: &Stat) -> String {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let joined: String = String::from_utf8_lossy(&raw)
        .split('\0')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_COMMAND_CHARS)
        .collect();
    let joined = joined.trim();
    if joined.is_empty() {
        stat.comm.trim().to_owned()
    } else {
        joined.to_owned()
    }
}

struct Scan {
    sample: Sample,
    scanned: usize,
    inaccessible: usize,
    error: Option<String>,
}

/// The server and its descendants, which is what the original's monitor
/// retains for the `backend` group.
fn scan() -> Scan {
    let now_ms = wire::now_millis();
    if !cfg!(target_os = "linux") {
        return Scan {
            sample: Sample {
                sampled_at_ms: now_ms,
                processes: Vec::new(),
            },
            scanned: 0,
            inaccessible: 0,
            error: Some("Resource telemetry is only available on Linux.".to_owned()),
        };
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Scan {
            sample: Sample {
                sampled_at_ms: now_ms,
                processes: Vec::new(),
            },
            scanned: 0,
            inaccessible: 0,
            error: Some("Could not read /proc.".to_owned()),
        };
    };
    let mut stats: Vec<Stat> = Vec::new();
    let mut scanned = 0_usize;
    let mut inaccessible = 0_usize;
    for entry in entries.flatten().take(MAX_SCANNED) {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        scanned += 1;
        match std::fs::read_to_string(entry.path().join("stat"))
            .ok()
            .and_then(|text| parse_stat(pid, &text))
        {
            Some(stat) => stats.push(stat),
            None => inaccessible += 1,
        }
    }
    let boot = boot_time_secs().unwrap_or(0);
    let kept = retain_tree(&stats, std::process::id());
    let processes = kept
        .iter()
        .map(|stat| {
            let start_time_ms = boot * 1000 + stat.start_ticks * 1000 / CLOCK_TICKS;
            let run_time_ms = (now_ms - start_time_ms).max(0);
            let cpu_time_ms = stat.cpu_ticks * 1000 / CLOCK_TICKS;
            let (io_read_bytes, io_write_bytes, io_semantics) = io_bytes(stat.pid);
            Raw {
                pid: stat.pid,
                ppid: stat.ppid,
                start_time_ms,
                run_time_ms,
                name: stat.comm.clone(),
                command: command(stat.pid, stat),
                status: status_name(stat.state),
                // The sidecar reports an interval rate; with one /proc read the
                // process's lifetime average is the honest stand-in, and the
                // merge replaces it with the CPU-time delta on later samples.
                cpu_percent: if run_time_ms > 0 {
                    (cpu_time_ms as f64 / run_time_ms as f64) * 100.0
                } else {
                    0.0
                },
                cpu_time_ms,
                resident_bytes: resident_bytes(stat.pid, stat),
                virtual_bytes: stat.vsize,
                io_read_bytes,
                io_write_bytes,
                io_semantics,
            }
        })
        .collect();
    Scan {
        sample: Sample {
            sampled_at_ms: now_ms,
            processes,
        },
        scanned,
        inaccessible,
        error: None,
    }
}

/// `root` and every descendant of it.
fn retain_tree(stats: &[Stat], root: u32) -> Vec<&Stat> {
    let mut children: HashMap<u32, Vec<&Stat>> = HashMap::new();
    let mut by_pid: HashMap<u32, &Stat> = HashMap::new();
    for stat in stats {
        children.entry(stat.ppid).or_default().push(stat);
        by_pid.insert(stat.pid, stat);
    }
    let mut kept = Vec::new();
    let mut seen = HashSet::new();
    let mut frontier = vec![root];
    while let Some(pid) = frontier.pop() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(stat) = by_pid.get(&pid) {
            kept.push(*stat);
        }
        for child in children.get(&pid).into_iter().flatten() {
            frontier.push(child.pid);
        }
    }
    kept.sort_by_key(|stat| stat.pid);
    kept
}

// ── The merge model ──────────────────────────────────────────────────

#[derive(Clone)]
struct Merged {
    pid: u32,
    start_time_ms: i64,
    ppid: u32,
    child_pids: Vec<u32>,
    depth: usize,
    name: String,
    command: String,
    status: &'static str,
    category: &'static str,
    cpu_percent: f64,
    cpu_time_ms: i64,
    resident_bytes: u64,
    peak_resident_bytes: u64,
    virtual_bytes: u64,
    io_read_bytes: u64,
    io_write_bytes: u64,
    io_read_bytes_per_second: f64,
    io_write_bytes_per_second: f64,
    io_semantics: &'static str,
    run_time_ms: i64,
    first_seen_at_ms: i64,
    last_seen_at_ms: i64,
}

#[derive(Clone)]
struct State {
    process: Merged,
    sampled_at_ms: i64,
}

struct Delta {
    key: String,
    category: &'static str,
    cpu_time_ms: i64,
    io_read_bytes: u64,
    io_write_bytes: u64,
}

#[derive(Clone, Copy, Default)]
struct GroupCounters {
    cpu_time_ms: i64,
    io_read_bytes: u64,
    io_write_bytes: u64,
    process_starts: u64,
    process_exits: u64,
}

#[derive(Clone, Copy, Default)]
struct Counters {
    backend: GroupCounters,
    electron: GroupCounters,
    monitor: GroupCounters,
    all: GroupCounters,
}

fn identity_key(pid: u32, start_time_ms: i64) -> String {
    format!("{pid}:{start_time_ms}")
}

fn category_group(category: &str) -> &'static str {
    if category == "resource-monitor" {
        "monitor"
    } else if category.starts_with("electron-") {
        "electron"
    } else {
        "backend"
    }
}

/// `delta` in Model.ts: a counter that went backwards, or a gap wider than
/// `MAX_DELTA_INTERVAL_MS`, contributes nothing.
fn counter_delta(current: i64, previous: i64, elapsed_ms: i64) -> i64 {
    if elapsed_ms <= 0 || elapsed_ms > MAX_DELTA_INTERVAL_MS || current < previous {
        0
    } else {
        current - previous
    }
}

fn byte_delta(current: u64, previous: u64, elapsed_ms: i64) -> u64 {
    if elapsed_ms <= 0 || elapsed_ms > MAX_DELTA_INTERVAL_MS || current < previous {
        0
    } else {
        current - previous
    }
}

/// Breadth-first depths from the roots, as `processDepths` computes them.
fn depths(processes: &[Raw], roots: &[u32]) -> HashMap<u32, usize> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in processes {
        children.entry(process.ppid).or_default().push(process.pid);
    }
    let mut found: HashMap<u32, usize> = HashMap::new();
    let mut queue: VecDeque<(u32, usize)> = roots.iter().map(|pid| (*pid, 0)).collect();
    while let Some((pid, depth)) = queue.pop_front() {
        if found.contains_key(&pid) {
            continue;
        }
        found.insert(pid, depth);
        for child in children.get(&pid).into_iter().flatten() {
            queue.push_back((*child, depth + 1));
        }
    }
    found
}

/// `orderProcessTree`: each root's subtree in PID order, then whatever the
/// roots do not reach, shallowest first.
fn order_tree(processes: Vec<Merged>, root_pids: &[u32]) -> Vec<Merged> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in &processes {
        children.entry(process.ppid).or_default().push(process.pid);
    }
    for list in children.values_mut() {
        list.sort_unstable();
    }
    let by_pid: HashMap<u32, Merged> = processes
        .iter()
        .map(|process| (process.pid, process.clone()))
        .collect();
    let mut ordered: Vec<Merged> = Vec::with_capacity(processes.len());
    let mut visited: HashSet<u32> = HashSet::new();
    let visit = |pid: u32, ordered: &mut Vec<Merged>, visited: &mut HashSet<u32>| {
        let mut stack = vec![pid];
        while let Some(pid) = stack.pop() {
            let Some(process) = by_pid.get(&pid) else {
                continue;
            };
            if !visited.insert(pid) {
                continue;
            }
            ordered.push(process.clone());
            let mut kids = children.get(&pid).cloned().unwrap_or_default();
            kids.reverse();
            for child in kids {
                stack.push(child);
            }
        }
    };
    for root in root_pids {
        visit(*root, &mut ordered, &mut visited);
    }
    let mut rest: Vec<&Merged> = processes.iter().collect();
    rest.sort_by_key(|process| (process.depth, process.pid));
    for process in rest {
        visit(process.pid, &mut ordered, &mut visited);
    }
    ordered
}

struct MergeResult {
    processes: Vec<Merged>,
    previous: HashMap<String, State>,
    counters: Counters,
    deltas: Vec<Delta>,
}

fn merge(
    sample: &Sample,
    server_pid: u32,
    previous: &HashMap<String, State>,
    counters: Counters,
    accumulate: bool,
) -> MergeResult {
    let sampled_at_ms = sample.sampled_at_ms;
    let root_pids = [server_pid];
    let depth_by_pid = depths(&sample.processes, &root_pids);
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in &sample.processes {
        children.entry(process.ppid).or_default().push(process.pid);
    }
    let mut next: HashMap<String, State> = HashMap::new();
    let mut deltas: Vec<Delta> = Vec::new();
    let normalized: Vec<Merged> = sample
        .processes
        .iter()
        .map(|raw| {
            let key = identity_key(raw.pid, raw.start_time_ms);
            let before = previous.get(&key);
            let elapsed_ms = before.map_or(0, |state| sampled_at_ms - state.sampled_at_ms);
            let cpu_time_delta = before.map_or(0, |state| {
                counter_delta(raw.cpu_time_ms, state.process.cpu_time_ms, elapsed_ms)
            });
            let io_read_delta = before.map_or(0, |state| {
                byte_delta(raw.io_read_bytes, state.process.io_read_bytes, elapsed_ms)
            });
            let io_write_delta = before.map_or(0, |state| {
                byte_delta(raw.io_write_bytes, state.process.io_write_bytes, elapsed_ms)
            });
            let category = if raw.pid == server_pid {
                "server"
            } else {
                "server-child"
            };
            let cpu_percent = match before {
                Some(_) if elapsed_ms > 0 && elapsed_ms <= MAX_DELTA_INTERVAL_MS => {
                    (cpu_time_delta as f64 / elapsed_ms as f64) * 100.0
                }
                _ => raw.cpu_percent.max(0.0),
            };
            let mut child_pids = children.get(&raw.pid).cloned().unwrap_or_default();
            child_pids.sort_unstable();
            let process = Merged {
                pid: raw.pid,
                start_time_ms: raw.start_time_ms,
                ppid: raw.ppid,
                child_pids,
                depth: depth_by_pid.get(&raw.pid).copied().unwrap_or(0),
                name: raw.name.clone(),
                command: raw.command.clone(),
                status: raw.status,
                category,
                cpu_percent: if cpu_percent.is_finite() {
                    cpu_percent.max(0.0)
                } else {
                    0.0
                },
                cpu_time_ms: raw.cpu_time_ms,
                resident_bytes: raw.resident_bytes,
                peak_resident_bytes: raw
                    .resident_bytes
                    .max(before.map_or(0, |state| state.process.peak_resident_bytes)),
                virtual_bytes: raw.virtual_bytes,
                io_read_bytes: raw.io_read_bytes,
                io_write_bytes: raw.io_write_bytes,
                io_read_bytes_per_second: if elapsed_ms > 0 {
                    (io_read_delta as f64 * 1_000.0) / elapsed_ms as f64
                } else {
                    0.0
                },
                io_write_bytes_per_second: if elapsed_ms > 0 {
                    (io_write_delta as f64 * 1_000.0) / elapsed_ms as f64
                } else {
                    0.0
                },
                io_semantics: raw.io_semantics,
                run_time_ms: raw.run_time_ms,
                first_seen_at_ms: before
                    .map_or(sampled_at_ms, |state| state.process.first_seen_at_ms),
                last_seen_at_ms: sampled_at_ms,
            };
            next.insert(
                key.clone(),
                State {
                    process: process.clone(),
                    sampled_at_ms,
                },
            );
            deltas.push(Delta {
                key,
                category,
                cpu_time_ms: cpu_time_delta,
                io_read_bytes: io_read_delta,
                io_write_bytes: io_write_delta,
            });
            process
        })
        .collect();
    let ordered = order_tree(normalized, &root_pids);
    let counters = if accumulate {
        lifecycle_counters(counters, &deltas, &next, previous)
    } else {
        counters
    };
    MergeResult {
        processes: ordered,
        previous: next,
        counters,
        deltas,
    }
}

fn lifecycle_counters(
    mut counters: Counters,
    deltas: &[Delta],
    current: &HashMap<String, State>,
    previous: &HashMap<String, State>,
) -> Counters {
    let add = |group: &mut GroupCounters, delta: &Delta| {
        group.cpu_time_ms += delta.cpu_time_ms;
        group.io_read_bytes += delta.io_read_bytes;
        group.io_write_bytes += delta.io_write_bytes;
    };
    for delta in deltas {
        match category_group(delta.category) {
            "electron" => add(&mut counters.electron, delta),
            "monitor" => add(&mut counters.monitor, delta),
            _ => add(&mut counters.backend, delta),
        }
        add(&mut counters.all, delta);
    }
    for (key, state) in current {
        if previous.contains_key(key) {
            continue;
        }
        match category_group(state.process.category) {
            "electron" => counters.electron.process_starts += 1,
            "monitor" => counters.monitor.process_starts += 1,
            _ => counters.backend.process_starts += 1,
        }
        counters.all.process_starts += 1;
    }
    for (key, state) in previous {
        if current.contains_key(key) {
            continue;
        }
        match category_group(state.process.category) {
            "electron" => counters.electron.process_exits += 1,
            "monitor" => counters.monitor.process_exits += 1,
            _ => counters.backend.process_exits += 1,
        }
        counters.all.process_exits += 1;
    }
    counters
}

fn aggregate(processes: &[&Merged], counters: GroupCounters) -> Value {
    json!({
        "processCount": processes.len(),
        "currentCpuPercent": wire::float(processes.iter().map(|p| p.cpu_percent).sum()),
        "cpuTimeMs": counters.cpu_time_ms.max(0),
        "currentRssBytes": processes.iter().map(|p| p.resident_bytes).sum::<u64>(),
        "peakRssBytes": processes.iter().map(|p| p.peak_resident_bytes).sum::<u64>(),
        "ioReadBytes": counters.io_read_bytes,
        "ioWriteBytes": counters.io_write_bytes,
        "ioReadBytesPerSecond": wire::float(processes.iter().map(|p| p.io_read_bytes_per_second).sum()),
        "ioWriteBytesPerSecond": wire::float(processes.iter().map(|p| p.io_write_bytes_per_second).sum()),
        "processStarts": counters.process_starts,
        "processExits": counters.process_exits,
    })
}

fn groups(processes: &[Merged], counters: Counters) -> Value {
    let of = |group: &str| -> Vec<&Merged> {
        processes
            .iter()
            .filter(|process| category_group(process.category) == group)
            .collect()
    };
    let all: Vec<&Merged> = processes.iter().collect();
    json!({
        "backend": aggregate(&of("backend"), counters.backend),
        "electron": aggregate(&of("electron"), counters.electron),
        "monitor": aggregate(&of("monitor"), counters.monitor),
        "allT3": aggregate(&all, counters.all),
    })
}

fn process_json(process: &Merged) -> Value {
    json!({
        "identity": { "pid": process.pid, "startTimeMs": process.start_time_ms },
        "ppid": process.ppid,
        "childPids": process.child_pids,
        "depth": process.depth,
        "name": process.name,
        "command": process.command,
        "status": process.status,
        "category": process.category,
        "cpuPercent": wire::float(process.cpu_percent),
        "cpuTimeMs": process.cpu_time_ms.max(0),
        "residentBytes": process.resident_bytes,
        "peakResidentBytes": process.peak_resident_bytes,
        "virtualBytes": process.virtual_bytes,
        "ioReadBytes": process.io_read_bytes,
        "ioWriteBytes": process.io_write_bytes,
        "ioReadBytesPerSecond": wire::float(process.io_read_bytes_per_second),
        "ioWriteBytesPerSecond": wire::float(process.io_write_bytes_per_second),
        "ioSemantics": process.io_semantics,
        "runTimeMs": process.run_time_ms,
        "firstSeenAt": wire::iso_millis(process.first_seen_at_ms),
        "lastSeenAt": wire::iso_millis(process.last_seen_at_ms),
    })
}

// ── The retained store ───────────────────────────────────────────────

struct Store {
    samples: VecDeque<Sample>,
    live: HashMap<String, State>,
    counters: Counters,
    last_sample_at_ms: Option<i64>,
    last_error: Option<String>,
    subscribers: usize,
    scanned: usize,
    inaccessible: usize,
    collection_micros: u64,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| {
    Mutex::new(Store {
        samples: VecDeque::new(),
        live: HashMap::new(),
        counters: Counters::default(),
        last_sample_at_ms: None,
        last_error: None,
        subscribers: 0,
        scanned: 0,
        inaccessible: 0,
        collection_micros: 0,
    })
});

/// Takes one sample, folds it into the live state and keeps the raw sample for
/// the history window.
fn record() -> (i64, Value, usize) {
    let started = Instant::now();
    let scan = scan();
    let micros = started.elapsed().as_micros() as u64;
    let server_pid = std::process::id();
    let mut store = STORE.lock().expect("telemetry store");
    let result = merge(
        &scan.sample,
        server_pid,
        &store.live.clone(),
        store.counters,
        true,
    );
    store.live = result.previous;
    store.counters = result.counters;
    store.last_sample_at_ms = scan.error.as_ref().map_or_else(
        || Some(scan.sample.sampled_at_ms),
        |_| store.last_sample_at_ms,
    );
    store.last_error = scan.error.clone();
    store.scanned = scan.scanned;
    store.inaccessible = scan.inaccessible;
    store.collection_micros = micros;
    store.samples.push_back(scan.sample.clone());
    let cutoff = scan.sample.sampled_at_ms - MAX_HISTORY_WINDOW_MS;
    while store
        .samples
        .front()
        .is_some_and(|sample| sample.sampled_at_ms < cutoff)
    {
        store.samples.pop_front();
    }
    let retained = result.processes.len();
    let snapshot = snapshot_json(
        scan.sample.sampled_at_ms,
        &result.processes,
        result.counters,
        sample_interval(store.subscribers),
        health_json(&store, retained),
    );
    (scan.sample.sampled_at_ms, snapshot, retained)
}

fn sample_interval(subscribers: usize) -> i64 {
    if subscribers == 0 {
        IDLE_SAMPLE_INTERVAL_MS
    } else {
        SAMPLE_INTERVAL_MS
    }
}

fn health_json(store: &Store, retained: usize) -> Value {
    let native_status = if store.last_error.is_some() {
        "unavailable"
    } else if store.last_sample_at_ms.is_some() {
        "healthy"
    } else {
        "starting"
    };
    json!({
        "native": {
            "status": native_status,
            "lastSampleAt": wire::option(store.last_sample_at_ms.map(|at| json!(wire::iso_millis(at)))),
            "lastError": wire::option(store.last_error.clone().map(Value::String)),
        },
        // No desktop telemetry sidecar reports into this lane.
        "desktop": {
            "status": "unavailable",
            "lastSampleAt": wire::option(None),
            "lastError": wire::option(None),
        },
        "sidecarVersion": wire::option(None),
        "sidecarPid": wire::option(None),
        "restartCount": 0,
        "collectionDurationMicros": store.collection_micros,
        "scannedProcessCount": store.scanned,
        "retainedProcessCount": retained,
        "inaccessibleProcessCount": store.inaccessible,
    })
}

/// The host's power state. Linux exposes the AC line; idle, lock and thermal
/// state have no portable source, so they stay `unknown`, as the original's
/// own unknown snapshot does.
fn power_json(now_ms: i64) -> Value {
    let mut on_battery = "unknown";
    let mut source = "unknown";
    if cfg!(target_os = "linux") {
        source = "node-linux";
        if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
            for entry in entries.flatten() {
                let online = std::fs::read_to_string(entry.path().join("online"));
                if let Ok(text) = online {
                    on_battery = if text.trim() == "1" { "false" } else { "true" };
                    break;
                }
            }
        }
    }
    json!({
        "source": source,
        "idle": "unknown",
        "idleSeconds": Value::Null,
        "locked": "unknown",
        "suspended": false,
        "onBattery": on_battery,
        "lowPowerMode": "unknown",
        "thermalState": "unknown",
        "stale": on_battery == "unknown",
        "updatedAt": wire::iso_millis(now_ms),
    })
}

fn snapshot_json(
    read_at_ms: i64,
    processes: &[Merged],
    counters: Counters,
    sample_interval_ms: i64,
    health: Value,
) -> Value {
    json!({
        "readAt": wire::iso_millis(read_at_ms),
        "sampleIntervalMs": sample_interval_ms,
        "processes": processes.iter().map(process_json).collect::<Vec<_>>(),
        "groups": groups(processes, counters),
        "power": power_json(read_at_ms),
        "speedLimitPercent": wire::option(None),
        // Per-component I/O attribution has no instrumented source here.
        "attribution": { "readAt": wire::iso_millis(read_at_ms), "entries": [] },
        "health": health,
    })
}

// ── The history builder ──────────────────────────────────────────────

pub struct HistoryInput {
    pub window_ms: i64,
    pub bucket_ms: i64,
}

pub fn decode_history_input(payload: &Value) -> Result<HistoryInput, String> {
    let fields = wire::object(payload, "payload")?;
    Ok(HistoryInput {
        window_ms: wire::non_negative_int(fields.get("windowMs"), "windowMs")?,
        bucket_ms: wire::non_negative_int(fields.get("bucketMs"), "bucketMs")?,
    })
}

/// `normalizeResourceTelemetryHistoryInput`.
fn normalize(input: &HistoryInput) -> (i64, i64) {
    let window_ms = input.window_ms.clamp(1_000, MAX_HISTORY_WINDOW_MS);
    (window_ms, input.bucket_ms.clamp(1_000, window_ms))
}

#[derive(Clone, Copy)]
struct AggregateSample {
    sampled_at_ms: i64,
    cpu_percent: f64,
    rss_bytes: u64,
    process_count: usize,
    io_read_bytes: u64,
    io_write_bytes: u64,
}

struct ProcessSample {
    sampled_at_ms: i64,
    process: Merged,
    cpu_time_ms: i64,
    io_read_bytes: u64,
    io_write_bytes: u64,
}

fn build_buckets(
    samples: &[AggregateSample],
    now_ms: i64,
    window_ms: i64,
    bucket_ms: i64,
) -> Vec<Value> {
    let window_start = now_ms - window_ms;
    let mut buckets = Vec::new();
    let mut index = 0_usize;
    let mut started_at = window_start;
    while started_at < now_ms {
        let ended_at = now_ms.min(started_at + bucket_ms);
        let is_last = ended_at == now_ms;
        while index < samples.len() && samples[index].sampled_at_ms < started_at {
            index += 1;
        }
        let mut count = 0_usize;
        let mut cpu_total = 0.0_f64;
        let mut max_cpu = 0.0_f64;
        let mut max_rss = 0_u64;
        let mut max_processes = 0_usize;
        let mut io_read = 0_u64;
        let mut io_write = 0_u64;
        while index < samples.len() {
            let sample = samples[index];
            let past = if is_last {
                sample.sampled_at_ms > ended_at
            } else {
                sample.sampled_at_ms >= ended_at
            };
            if past {
                break;
            }
            count += 1;
            cpu_total += sample.cpu_percent;
            max_cpu = max_cpu.max(sample.cpu_percent);
            max_rss = max_rss.max(sample.rss_bytes);
            max_processes = max_processes.max(sample.process_count);
            io_read += sample.io_read_bytes;
            io_write += sample.io_write_bytes;
            index += 1;
        }
        buckets.push(json!({
            "startedAt": wire::iso_millis(started_at),
            "endedAt": wire::iso_millis(ended_at),
            "avgCpuPercent": wire::float(if count == 0 { 0.0 } else { cpu_total / count as f64 }),
            "maxCpuPercent": wire::float(if count == 0 { 0.0 } else { max_cpu }),
            "maxRssBytes": if count == 0 { 0 } else { max_rss },
            "ioReadBytes": io_read,
            "ioWriteBytes": io_write,
            "maxProcessCount": if count == 0 { 0 } else { max_processes },
        }));
        started_at += bucket_ms;
    }
    buckets
}

/// `summarizeProcesses`, sorted by CPU time then peak resident bytes.
fn summarize(samples: Vec<ProcessSample>) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<ProcessSample>> = HashMap::new();
    for sample in samples {
        let key = identity_key(sample.process.pid, sample.process.start_time_ms);
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(sample);
    }
    let mut summaries: Vec<(i64, u64, Value)> = Vec::new();
    for key in order {
        let mut group = groups.remove(&key).unwrap_or_default();
        group.sort_by_key(|sample| sample.sampled_at_ms);
        let first = group.first().expect("a group holds a sample");
        let latest = group.last().expect("a group holds a sample");
        let cpu_total: f64 = group.iter().map(|s| s.process.cpu_percent).sum();
        let cpu_time_ms: i64 = group.iter().map(|s| s.cpu_time_ms).sum();
        let peak_rss = group
            .iter()
            .map(|s| s.process.resident_bytes)
            .max()
            .unwrap_or(0);
        let max_cpu = group
            .iter()
            .map(|s| s.process.cpu_percent)
            .fold(f64::NEG_INFINITY, f64::max);
        summaries.push((
            cpu_time_ms,
            peak_rss,
            json!({
                "identity": { "pid": latest.process.pid, "startTimeMs": latest.process.start_time_ms },
                "ppid": latest.process.ppid,
                "depth": latest.process.depth,
                "name": latest.process.name,
                "command": latest.process.command,
                "category": latest.process.category,
                "firstSeenAt": wire::iso_millis(first.process.first_seen_at_ms),
                "lastSeenAt": wire::iso_millis(latest.process.last_seen_at_ms),
                "currentCpuPercent": wire::float(latest.process.cpu_percent),
                "avgCpuPercent": wire::float(cpu_total / group.len() as f64),
                "maxCpuPercent": wire::float(if max_cpu.is_finite() { max_cpu } else { 0.0 }),
                "cpuTimeMs": cpu_time_ms.max(0),
                "currentRssBytes": latest.process.resident_bytes,
                "peakRssBytes": peak_rss,
                "ioReadBytes": group.iter().map(|s| s.io_read_bytes).sum::<u64>(),
                "ioWriteBytes": group.iter().map(|s| s.io_write_bytes).sum::<u64>(),
                "ioSemantics": latest.process.io_semantics,
                "sampleCount": group.len(),
            }),
        ));
    }
    summaries.sort_by(|left, right| right.0.cmp(&left.0).then(right.1.cmp(&left.1)));
    summaries.into_iter().map(|(_, _, value)| value).collect()
}

struct History {
    read_at_ms: i64,
    window_ms: i64,
    bucket_ms: i64,
    sample_interval_ms: i64,
    retained_sample_count: usize,
    buckets: Vec<Value>,
    legacy_backend_buckets: Vec<Value>,
    top_processes: Vec<Value>,
    health: Value,
}

fn build_history(input: &HistoryInput) -> History {
    let (read_at_ms, _, retained) = record();
    let (window_ms, bucket_ms) = normalize(input);
    let window_start = read_at_ms - window_ms;
    let (samples, sample_interval_ms, health) = {
        let store = STORE.lock().expect("telemetry store");
        (
            store.samples.iter().cloned().collect::<Vec<_>>(),
            sample_interval(store.subscribers),
            health_json(&store, retained),
        )
    };
    let mut eligible: Vec<Sample> = samples
        .into_iter()
        .filter(|sample| sample.sampled_at_ms <= read_at_ms)
        .collect();
    eligible.sort_by_key(|sample| sample.sampled_at_ms);
    let preceding = eligible
        .iter()
        .rposition(|sample| sample.sampled_at_ms < window_start);
    let replayed: Vec<Sample> = match preceding {
        Some(index) => eligible[index..]
            .iter()
            .filter(|sample| {
                sample.sampled_at_ms >= window_start
                    || sample.sampled_at_ms == eligible[index].sampled_at_ms
            })
            .cloned()
            .collect(),
        None => eligible
            .into_iter()
            .filter(|sample| sample.sampled_at_ms >= window_start)
            .collect(),
    };

    let server_pid = std::process::id();
    let mut previous: HashMap<String, State> = HashMap::new();
    let counters = Counters::default();
    let mut aggregate_samples: Vec<AggregateSample> = Vec::new();
    let mut backend_samples: Vec<AggregateSample> = Vec::new();
    let mut process_samples: Vec<ProcessSample> = Vec::new();
    let mut previous_at: Option<i64> = None;

    for sample in &replayed {
        let fraction = match previous_at {
            Some(before) if before < window_start && sample.sampled_at_ms > before => {
                (((sample.sampled_at_ms - window_start) as f64)
                    / ((sample.sampled_at_ms - before) as f64))
                    .clamp(0.0, 1.0)
            }
            _ => 1.0,
        };
        previous_at = Some(sample.sampled_at_ms);
        let merged = merge(sample, server_pid, &previous, counters, false);
        for (key, state) in &merged.previous {
            previous.insert(key.clone(), state.clone());
        }
        if sample.sampled_at_ms < window_start {
            continue;
        }
        let deltas: Vec<Delta> = merged
            .deltas
            .iter()
            .map(|delta| Delta {
                key: delta.key.clone(),
                category: delta.category,
                cpu_time_ms: if fraction == 1.0 {
                    delta.cpu_time_ms
                } else {
                    (delta.cpu_time_ms as f64 * fraction).round() as i64
                },
                io_read_bytes: if fraction == 1.0 {
                    delta.io_read_bytes
                } else {
                    (delta.io_read_bytes as f64 * fraction).round() as u64
                },
                io_write_bytes: if fraction == 1.0 {
                    delta.io_write_bytes
                } else {
                    (delta.io_write_bytes as f64 * fraction).round() as u64
                },
            })
            .collect();
        let by_key: HashMap<&str, &Delta> = deltas
            .iter()
            .map(|delta| (delta.key.as_str(), delta))
            .collect();
        let all: Vec<&Merged> = merged.processes.iter().collect();
        let backend: Vec<&Merged> = merged
            .processes
            .iter()
            .filter(|process| category_group(process.category) == "backend")
            .collect();
        aggregate_samples.push(AggregateSample {
            sampled_at_ms: sample.sampled_at_ms,
            cpu_percent: all.iter().map(|p| p.cpu_percent).sum(),
            rss_bytes: all.iter().map(|p| p.resident_bytes).sum(),
            process_count: all.len(),
            io_read_bytes: deltas.iter().map(|d| d.io_read_bytes).sum(),
            io_write_bytes: deltas.iter().map(|d| d.io_write_bytes).sum(),
        });
        let legacy = |delta: &&Delta| {
            matches!(
                delta.category,
                "server" | "server-child" | "provider-root" | "terminal-root"
            )
        };
        backend_samples.push(AggregateSample {
            sampled_at_ms: sample.sampled_at_ms,
            cpu_percent: backend.iter().map(|p| p.cpu_percent).sum(),
            rss_bytes: backend.iter().map(|p| p.resident_bytes).sum(),
            process_count: backend.len(),
            io_read_bytes: deltas.iter().filter(legacy).map(|d| d.io_read_bytes).sum(),
            io_write_bytes: deltas.iter().filter(legacy).map(|d| d.io_write_bytes).sum(),
        });
        for process in &merged.processes {
            let delta = by_key
                .get(identity_key(process.pid, process.start_time_ms).as_str())
                .copied();
            process_samples.push(ProcessSample {
                sampled_at_ms: sample.sampled_at_ms,
                process: process.clone(),
                cpu_time_ms: delta.map_or(0, |delta| delta.cpu_time_ms),
                io_read_bytes: delta.map_or(0, |delta| delta.io_read_bytes),
                io_write_bytes: delta.map_or(0, |delta| delta.io_write_bytes),
            });
        }
    }

    History {
        read_at_ms,
        window_ms,
        bucket_ms,
        sample_interval_ms,
        retained_sample_count: aggregate_samples.len() + process_samples.len(),
        buckets: build_buckets(&aggregate_samples, read_at_ms, window_ms, bucket_ms),
        legacy_backend_buckets: build_buckets(&backend_samples, read_at_ms, window_ms, bucket_ms),
        top_processes: summarize(process_samples),
        health,
    }
}

// ── The four methods ─────────────────────────────────────────────────

pub fn resource_telemetry_history(input: &HistoryInput) -> Value {
    let history = build_history(input);
    json!({
        "readAt": wire::iso_millis(history.read_at_ms),
        "windowMs": history.window_ms,
        "bucketMs": history.bucket_ms,
        "sampleIntervalMs": history.sample_interval_ms,
        "retainedSampleCount": history.retained_sample_count,
        "buckets": history.buckets,
        "topProcesses": history.top_processes,
        "health": history.health,
    })
}

pub fn process_resource_history(input: &HistoryInput) -> Value {
    let history = build_history(input);
    let top: Vec<Value> = history
        .top_processes
        .iter()
        .filter(|entry| {
            matches!(
                entry["category"].as_str(),
                Some("server" | "server-child" | "provider-root" | "terminal-root")
            )
        })
        .map(|entry| {
            let command = [
                entry["command"].as_str().unwrap_or_default(),
                entry["name"].as_str().unwrap_or_default(),
                "unknown",
            ]
            .into_iter()
            .find(|candidate| !candidate.is_empty())
            .unwrap_or("unknown");
            json!({
                "processKey": format!("{}:{}", entry["identity"]["pid"], entry["identity"]["startTimeMs"]),
                "pid": entry["identity"]["pid"],
                "ppid": entry["ppid"],
                "command": command,
                "depth": entry["depth"],
                "isServerRoot": entry["category"] == "server",
                "firstSeenAt": entry["firstSeenAt"],
                "lastSeenAt": entry["lastSeenAt"],
                "currentCpuPercent": entry["currentCpuPercent"],
                "avgCpuPercent": entry["avgCpuPercent"],
                "maxCpuPercent": entry["maxCpuPercent"],
                "cpuSecondsApprox": wire::float(entry["cpuTimeMs"].as_f64().unwrap_or(0.0) / 1_000.0),
                "currentRssBytes": entry["currentRssBytes"],
                "maxRssBytes": entry["peakRssBytes"],
                "sampleCount": entry["sampleCount"],
            })
        })
        .collect();
    let total_cpu_seconds: f64 = top
        .iter()
        .filter_map(|entry| entry["cpuSecondsApprox"].as_f64())
        .sum();
    let buckets: Vec<Value> = history
        .legacy_backend_buckets
        .iter()
        .map(|bucket| {
            json!({
                "startedAt": bucket["startedAt"],
                "endedAt": bucket["endedAt"],
                "avgCpuPercent": bucket["avgCpuPercent"],
                "maxCpuPercent": bucket["maxCpuPercent"],
                "maxRssBytes": bucket["maxRssBytes"],
                "maxProcessCount": bucket["maxProcessCount"],
            })
        })
        .collect();
    let error = match history.health["native"]["lastError"]["_tag"].as_str() {
        Some("Some") => wire::option(Some(json!({
            "failureTag": "ProcessDiagnosticsQueryFailedError",
            "message": history.health["native"]["lastError"]["value"],
        }))),
        _ => wire::option(None),
    };
    json!({
        "readAt": wire::iso_millis(history.read_at_ms),
        "windowMs": history.window_ms,
        "bucketMs": history.bucket_ms,
        "sampleIntervalMs": history.sample_interval_ms,
        "retainedSampleCount": history.retained_sample_count,
        "totalCpuSecondsApprox": wire::float(total_cpu_seconds),
        "buckets": buckets,
        "topProcesses": top,
        "error": error,
    })
}

/// `server.retryResourceTelemetry`: ask the source for a fresh sample and
/// report whether it took.
pub fn retry() -> Value {
    let (_, snapshot, _) = record();
    let accepted = STORE.lock().expect("telemetry store").last_error.is_none();
    json!({ "accepted": accepted, "snapshot": snapshot })
}

pub fn snapshot() -> Value {
    record().1
}

/// `subscribeResourceTelemetry`: the snapshot now, then one each second while
/// the subscriber is attached.
pub fn subscribe() -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
    STORE.lock().expect("telemetry store").subscribers += 1;
    let initial = snapshot();
    let (sender, receiver) = mpsc::channel(8);
    tokio::spawn(async move {
        let mut ticker =
            tokio::time::interval(std::time::Duration::from_millis(SAMPLE_INTERVAL_MS as u64));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if sender.send(vec![snapshot()]).await.is_err() {
                break;
            }
        }
        STORE.lock().expect("telemetry store").subscribers -= 1;
    });
    (vec![initial], receiver)
}
