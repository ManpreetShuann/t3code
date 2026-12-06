//! `server.getHostResources`: the snapshot apps/server/src/resourceTelemetry/
//! HostResources.ts samples. On Linux it reads `/proc` and the server's
//! cgroup v2 limits; elsewhere CPU use and memory read as unknown (null and
//! zero) and only the disk figures come from `statvfs`. Snapshots are cached
//! for five seconds like the original's `Cache`.

use std::{
    path::Path,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

const SAMPLE_GAP: Duration = Duration::from_millis(200);
const CACHE_TTL: Duration = Duration::from_secs(5);
const STATFS_TIMEOUT: Duration = Duration::from_secs(1);

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

/// `Date.prototype.toISOString` for epoch milliseconds.
pub fn iso_millis(millis: u64) -> String {
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(millis) * 1_000_000)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

#[derive(Clone, Copy, Default)]
struct CpuTimes {
    idle: u64,
    total: u64,
    count: usize,
}

#[derive(Clone, Copy, Default)]
struct CpuLimit {
    quota: Option<f64>,
    usage: Option<u64>,
}

struct CpuReading {
    times: CpuTimes,
    limit: CpuLimit,
    at: Instant,
}

fn read(path: impl AsRef<Path>) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn parse_cpu_list(list: &str) -> Option<Vec<usize>> {
    let mut cpus = Vec::new();
    for range in list.split(',') {
        let range = range.trim();
        let (start, end) = range.split_once('-').unwrap_or((range, range));
        let (start, end): (usize, usize) = (start.parse().ok()?, end.parse().ok()?);
        cpus.extend(start..=end.min(start + 4096));
    }
    Some(cpus)
}

/// Per-CPU lines of /proc/stat, only the CPUs the server may run on.
fn cpu_times(stat: &str, allowed: Option<&[usize]>) -> Option<CpuTimes> {
    let mut cpu = CpuTimes::default();
    for line in stat.lines() {
        let Some((id, fields)) = line
            .strip_prefix("cpu")
            .and_then(|rest| rest.split_once(' '))
        else {
            continue;
        };
        let Ok(id) = id.parse::<usize>() else {
            continue;
        };
        if allowed.is_some_and(|allowed| !allowed.contains(&id)) {
            continue;
        }
        let counters: Vec<u64> = fields
            .split_whitespace()
            .map(|n| n.parse().unwrap_or(0))
            .collect();
        let at = |index: usize| counters.get(index).copied().unwrap_or(0);
        let idle = at(3) + at(4);
        cpu.idle += idle;
        cpu.total += idle + at(0) + at(1) + at(2) + at(5) + at(6) + at(7);
        cpu.count += 1;
    }
    (cpu.count > 0).then_some(cpu)
}

/// The server's own cgroup v2 directory, `/sys/fs/cgroup` inside a container.
fn server_cgroup() -> Option<String> {
    let text = read("/proc/self/cgroup");
    let path = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    path.starts_with('/')
        .then(|| format!("/sys/fs/cgroup{}", path.trim_end_matches('/')))
}

fn cgroup_number(text: &str, prefix: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix)?.trim().parse().ok())
}

fn cpu_limit(cgroup: Option<&str>) -> CpuLimit {
    let Some(cgroup) = cgroup else {
        return CpuLimit::default();
    };
    let max = read(format!("{cgroup}/cpu.max"));
    let mut parts = max.split_whitespace();
    match (
        parts.next().and_then(|q| q.parse::<f64>().ok()),
        parts.next().and_then(|p| p.parse::<f64>().ok()),
    ) {
        (Some(quota), Some(period)) if period > 0.0 => CpuLimit {
            quota: Some(quota / period),
            usage: cgroup_number(&read(format!("{cgroup}/cpu.stat")), "usage_usec "),
        },
        _ => CpuLimit::default(),
    }
}

fn read_cpu(cgroup: Option<&str>) -> Option<CpuReading> {
    let status = read("/proc/self/status");
    let allowed = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .and_then(|list| parse_cpu_list(list.trim()));
    let stat = read("/proc/stat");
    let times = cpu_times(&stat, allowed.as_deref()).or_else(|| cpu_times(&stat, None))?;
    Some(CpuReading {
        times,
        limit: cpu_limit(cgroup),
        at: Instant::now(),
    })
}

fn cpu_utilization(before: &CpuReading, after: &CpuReading) -> (Option<f64>, usize) {
    let total = after.times.total.saturating_sub(before.times.total);
    let host = (before.times.count == after.times.count
        && total > 0
        && after.times.idle >= before.times.idle)
        .then(|| {
            (1.0 - (after.times.idle - before.times.idle) as f64 / total as f64).clamp(0.0, 1.0)
        });
    let Some(quota) = after.limit.quota else {
        return (host, after.times.count);
    };
    let capacity = quota.min(after.times.count as f64);
    let cpu_count = (capacity.floor() as usize).max(1);
    let elapsed_micros = after.at.duration_since(before.at).as_secs_f64() * 1e6;
    let cgroup_idle = match (before.limit.usage, after.limit.usage) {
        (Some(earlier), Some(later)) if elapsed_micros > 0.0 => {
            Some(capacity - later.saturating_sub(earlier) as f64 / elapsed_micros)
        }
        _ => None,
    };
    let host_idle = host.map(|utilization| after.times.count as f64 * (1.0 - utilization));
    let idle = match (cgroup_idle, host_idle) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    (
        idle.map(|idle| (1.0 - idle / capacity).clamp(0.0, 1.0)),
        cpu_count,
    )
}

fn meminfo_kib(text: &str, field: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        line.strip_prefix(field)?
            .trim()
            .strip_suffix(" kB")?
            .trim()
            .parse()
            .ok()
    })
}

/// Total and available memory, capped by the cgroup's `memory.max`.
fn memory(cgroup: Option<&str>) -> (u64, u64) {
    let meminfo = read("/proc/meminfo");
    let mut total = meminfo_kib(&meminfo, "MemTotal:").unwrap_or(0) * 1024;
    let mut available = meminfo_kib(&meminfo, "MemAvailable:")
        .or_else(|| meminfo_kib(&meminfo, "MemFree:"))
        .unwrap_or(0)
        * 1024;
    if let Some(cgroup) = cgroup {
        let max = read(format!("{cgroup}/memory.max"))
            .trim()
            .parse::<u64>()
            .ok();
        let current = max.and_then(|_| {
            read(format!("{cgroup}/memory.current"))
                .trim()
                .parse::<u64>()
                .ok()
        });
        if let (Some(max), Some(current)) = (max, current) {
            total = total.min(max);
            let reclaimable =
                cgroup_number(&read(format!("{cgroup}/memory.stat")), "inactive_file ")
                    .unwrap_or(0);
            available = available.min(max.saturating_sub(current.saturating_sub(reclaimable)));
        }
    }
    (total, available.min(total))
}

#[cfg(unix)]
fn disk_space(directory: &Path) -> Option<(u64, u64)> {
    let stats = rustix::fs::statvfs(directory).ok()?;
    let block = if stats.f_frsize > 0 {
        stats.f_frsize
    } else {
        stats.f_bsize
    };
    Some((
        stats.f_bavail.saturating_mul(block),
        stats.f_blocks.saturating_mul(block),
    ))
}

#[cfg(not(unix))]
fn disk_space(_directory: &Path) -> Option<(u64, u64)> {
    None
}

async fn sample(state_dir: &Path) -> Value {
    let linux = cfg!(target_os = "linux");
    let cgroup = if linux { server_cgroup() } else { None };
    let before = if linux {
        read_cpu(cgroup.as_deref())
    } else {
        None
    };
    tokio::time::sleep(SAMPLE_GAP).await;
    let after = if linux {
        read_cpu(cgroup.as_deref())
    } else {
        None
    };
    let fallback_count = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let (cpu_utilization, cpu_count) = match (&before, &after) {
        (Some(before), Some(after)) => cpu_utilization(before, after),
        _ => (None, fallback_count),
    };
    let (total, available) = if linux {
        memory(cgroup.as_deref())
    } else {
        (0, 0)
    };
    // A hung mount must not hold the sample.
    let directory = state_dir.to_path_buf();
    let disk = tokio::time::timeout(
        STATFS_TIMEOUT,
        tokio::task::spawn_blocking(move || disk_space(&directory)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    json!({
        "sampledAt": now_millis(),
        "cpuUtilization": cpu_utilization,
        "cpuCount": cpu_count,
        "availableMemoryBytes": available,
        "totalMemoryBytes": total,
        "diskFreeBytes": disk.map(|(free, _)| free),
        "diskTotalBytes": disk.map(|(_, total)| total),
    })
}

pub async fn read_snapshot(state_dir: &Path) -> Value {
    static CACHE: Mutex<Option<(Instant, std::path::PathBuf, Value)>> = Mutex::new(None);
    if let Some((at, dir, value)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && at.elapsed() < CACHE_TTL
        && dir == state_dir
    {
        return value.clone();
    }
    let value = sample(state_dir).await;
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((Instant::now(), state_dir.to_path_buf(), value.clone()));
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_strings_match_javascript() {
        assert_eq!(iso_millis(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_millis(1_780_000_000_123), "2026-05-28T20:26:40.123Z");
    }

    #[test]
    fn cpu_lines_respect_affinity() {
        let stat = "cpu  9 9 9 9 9 9 9 9\ncpu0 1 0 1 6 2 0 0 0\ncpu1 5 0 5 0 0 0 0 0\n";
        let only_first = cpu_times(stat, Some(&[0])).unwrap();
        assert_eq!(
            (only_first.idle, only_first.total, only_first.count),
            (8, 10, 1)
        );
        assert_eq!(cpu_times(stat, None).unwrap().count, 2);
        assert_eq!(parse_cpu_list("0-2,5"), Some(vec![0, 1, 2, 5]));
    }
}
