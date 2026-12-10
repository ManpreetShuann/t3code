//! When a pull request is read again: the cadence, the quiet and final
//! rules, the backoff after a failed read and the pause a rate limit asks
//! for. Ported from `isDue` and the state maps of `PullRequestSyncReactor.ts`.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::threads::ThreadRow;

pub const SLOW_SYNC_INTERVAL_MS: i64 = 15 * 60 * 1_000;
/// A pull request nobody has updated for this long is read on the quiet
/// cadence instead of each sweep.
pub const QUIET_AFTER_MS: i64 = 30 * 60 * 1_000;
pub const QUIET_SYNC_INTERVAL_MS: i64 = 5 * 60 * 1_000;
/// A pull request closed this long ago is rarely reopened, so the sweep stops
/// reading it, as it does merged ones.
pub const CLOSED_FINAL_AFTER_MS: i64 = 24 * 60 * 60 * 1_000;
/// A link whose host read failed waits a sweep, then twice as long after each
/// further failure.
pub const FAILED_READ_BACKOFF_MS: i64 = 60 * 1_000;

/// `Date.parse` of an ISO timestamp, in epoch milliseconds.
pub fn parse_ms(value: &str) -> Option<i64> {
    value
        .parse::<jiff::Timestamp>()
        .ok()
        .map(|at| at.as_millisecond())
}

/// A thread's link to a pull request, with the thread it belongs to.
#[derive(Clone)]
pub struct LinkEntry {
    pub thread: std::sync::Arc<ThreadRow>,
    pub link: Value,
}

impl LinkEntry {
    pub fn snapshot(&self) -> Option<&Value> {
        self.link.get("snapshot").filter(|value| !value.is_null())
    }

    pub fn stack(&self) -> Option<&Value> {
        self.link.get("stack").filter(|value| !value.is_null())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FailedRead {
    pub retry_at_ms: i64,
    pub backoff_ms: i64,
}

/// The reactor's memory between sweeps. Every key is
/// `projectId\0<threadPullRequestKeyOf>`, except `pending_requests`, which
/// holds host-level keys so a refresh reaches every project.
#[derive(Default)]
pub struct State {
    pub last_synced_at: HashMap<String, i64>,
    pub requested: HashSet<String>,
    /// Requests arriving during a host read wait for the next sweep.
    pub pending_requests: HashSet<String>,
    pub requested_sweep_queued: bool,
    pub retry_stacks: HashSet<String>,
    pub failed_reads: HashMap<String, FailedRead>,
    /// Group keys the host answered not-found for, or this server cannot read;
    /// they are read on the slow cadence until a read succeeds.
    pub missing: HashSet<String>,
    /// Pause per project and host, because credentials are project-specific.
    pub paused_until: HashMap<String, i64>,
}

impl State {
    /// `isDue`.
    pub fn is_due(&self, key: &str, entries: &[LinkEntry], now_ms: i64) -> bool {
        if self
            .failed_reads
            .get(key)
            .map_or(0, |failed| failed.retry_at_ms)
            > now_ms
        {
            return false;
        }
        if self.requested.contains(key) {
            return true;
        }
        let active: Vec<&LinkEntry> = entries
            .iter()
            .filter(|entry| entry.thread.is_unsettled())
            .collect();
        if active.is_empty() {
            return false;
        }
        let since_last_ms = self
            .last_synced_at
            .get(key)
            .map_or(i64::MAX, |last| now_ms - last);
        if self.missing.contains(key) {
            return since_last_ms >= SLOW_SYNC_INTERVAL_MS;
        }
        if self.retry_stacks.contains(key) || active.iter().any(|entry| entry.snapshot().is_none())
        {
            return true;
        }
        // Merged snapshots without mergedAt cannot settle threads; reread slowly until supplied.
        let is_final = |entry: &&LinkEntry| match entry.snapshot() {
            Some(snapshot) if snapshot.get("state").and_then(Value::as_str) == Some("merged") => {
                snapshot.get("mergedAt").is_some_and(|at| !at.is_null())
            }
            Some(snapshot) if snapshot.get("state").and_then(Value::as_str) == Some("closed") => {
                snapshot
                    .get("closedAt")
                    .and_then(Value::as_str)
                    .and_then(parse_ms)
                    .is_some_and(|closed| now_ms - closed >= CLOSED_FINAL_AFTER_MS)
            }
            _ => false,
        };
        if active.iter().all(is_final) {
            return false;
        }
        let open: Vec<&&LinkEntry> = active
            .iter()
            .filter(|entry| {
                entry
                    .snapshot()
                    .and_then(|snapshot| snapshot.get("state"))
                    .and_then(Value::as_str)
                    == Some("open")
            })
            .collect();
        if !open.is_empty() {
            let quiet = open.iter().all(|entry| {
                entry
                    .snapshot()
                    .and_then(|snapshot| snapshot.get("updatedAt"))
                    .and_then(Value::as_str)
                    .and_then(parse_ms)
                    .is_some_and(|updated| now_ms - updated >= QUIET_AFTER_MS)
            });
            return !quiet || since_last_ms >= QUIET_SYNC_INTERVAL_MS;
        }
        since_last_ms >= SLOW_SYNC_INTERVAL_MS
    }

    pub fn is_paused(&self, pause_key: &str, at_ms: i64) -> bool {
        self.paused_until.get(pause_key).copied().unwrap_or(0) > at_ms
    }

    /// A failed read that was not a rate limit: the first failure waits a
    /// minute, each further one twice as long, up to the slow cadence.
    pub fn back_off(&mut self, key: &str, now_ms: i64) {
        let backoff_ms = match self.failed_reads.get(key) {
            None => FAILED_READ_BACKOFF_MS,
            Some(previous) => (previous.backoff_ms * 2).min(SLOW_SYNC_INTERVAL_MS),
        };
        self.failed_reads.insert(
            key.to_owned(),
            FailedRead {
                retry_at_ms: now_ms + backoff_ms,
                backoff_ms,
            },
        );
    }

    /// A rate-limited read pauses the whole project and host until the limit
    /// lifts, and does not count as a failure.
    pub fn pause(&mut self, pause_key: &str, retry_at_ms: i64) {
        let until = self.paused_until.entry(pause_key.to_owned()).or_insert(0);
        *until = (*until).max(retry_at_ms);
    }
}
