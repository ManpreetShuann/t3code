//! `server.getDatabaseStorage`, `server.getStorageCleanupReport` and
//! `server.runStorageCleanup`, after apps/server/src/persistence/
//! DatabaseStorage.ts and apps/server/src/storageCleanup.ts.
//!
//! The database is only inspected, read-only; nothing here compacts or
//! vacuums it. Cleanup removes expired browser artifacts and rotated logs
//! under the state directory with the retention days in settings; worktree
//! cleanup needs the orchestration projections and is not run.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, UNIX_EPOCH},
};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::{
    host::{iso_millis, now_millis},
    store,
};

const STATUS_INTERVAL: Duration = Duration::from_secs(60);
const DAY_MS: u64 = 86_400_000;
const REPORT_ENTRY_LIMIT: usize = 200;
const MAX_VISITED: usize = 100_000;

/// `hostShellWord` for POSIX shells.
fn shell_word(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c));
    if plain {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

/// The current status, or null when `t3 doctor --base-dir` would not target
/// this database or there is no database yet.
pub fn database_status(state_dir: &Path) -> Option<Value> {
    // doctor --base-dir targets <base>/userdata; other homes stay silent like the original.
    if state_dir.file_name()? != "userdata" {
        return None;
    }
    let base_dir = state_dir.parent()?;
    let database = state_dir.join("statev2.sqlite");
    if !database.is_file() {
        return None;
    }
    let connection = rusqlite::Connection::open_with_flags(
        &database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let pragma = |name: &str| -> Option<i64> {
        connection
            .query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))
            .ok()
    };
    let page_size = pragma("page_size")?;
    let auto_vacuum = pragma("auto_vacuum").unwrap_or(0);
    let page_count = pragma("page_count")?;
    let freelist = pragma("freelist_count").unwrap_or(0);
    let mut status = json!({
        "databaseBytes": page_count * page_size,
        "reclaimableBytes": freelist * page_size,
        "incrementalVacuumEnabled": auto_vacuum == 2,
        "compactCommand": format!("t3 doctor --base-dir {}", shell_word(&base_dir.to_string_lossy())),
        "canReclaim": false,
    });
    if let Ok(failure) = fs::read_to_string(state_dir.join("reclaim-failed")) {
        status["reclaimFailure"] = failure.into();
    }
    Some(status)
}

/// The status now, then again whenever a minute's re-read changes it.
pub fn database_stream(state_dir: &Path) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
    let current = database_status(state_dir);
    let (sender, receiver) = mpsc::channel(4);
    let state_dir = state_dir.to_path_buf();
    let mut last = current.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = sender.closed() => return,
                () = tokio::time::sleep(STATUS_INTERVAL) => {}
            }
            let directory = state_dir.clone();
            let next = tokio::task::spawn_blocking(move || database_status(&directory))
                .await
                .unwrap_or(None);
            if next != last {
                last = next.clone();
                if sender
                    .send(vec![next.unwrap_or(Value::Null)])
                    .await
                    .is_err()
                {
                    return;
                }
            }
        }
    });
    (vec![current.unwrap_or(Value::Null)], receiver)
}

fn reports(state_dir: &Path) -> watch::Sender<Option<Value>> {
    static REPORTS: OnceLock<Mutex<HashMap<PathBuf, watch::Sender<Option<Value>>>>> =
        OnceLock::new();
    let mut reports = REPORTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    reports
        .entry(state_dir.to_path_buf())
        .or_insert_with(|| watch::channel(None).0)
        .clone()
}

/// The latest report (null before the first run), then each new one.
pub fn report_stream(state_dir: &Path) -> (Vec<Value>, mpsc::Receiver<Vec<Value>>) {
    let mut changes = reports(state_dir).subscribe();
    let current = changes.borrow_and_update().clone();
    let (sender, receiver) = mpsc::channel(4);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = sender.closed() => return,
                changed = changes.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
            let next = changes.borrow_and_update().clone().unwrap_or(Value::Null);
            if sender.send(vec![next]).await.is_err() {
                return;
            }
        }
    });
    (vec![current.unwrap_or(Value::Null)], receiver)
}

#[derive(Default)]
struct Removed {
    files: u64,
    bytes: u64,
}

fn retention_days(state_dir: &Path, rotated_logs: bool) -> Option<u64> {
    let settings = store::load(state_dir).ok()?.settings;
    let key = if rotated_logs {
        "logsAfterDays"
    } else {
        "browserArtifactsAfterDays"
    };
    settings["storageCleanup"][key].as_u64()
}

fn is_rotated_log(name: &str) -> bool {
    let Some((stem, digits)) = name.rsplit_once('.') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (stem.ends_with(".log") || stem.ends_with(".ndjson"))
}

/// `cleanFiles`: expired files under `root`, never following a symlink.
fn clean_files(
    state_dir: &Path,
    root: &Path,
    days: u64,
    now: u64,
    rotated_logs: bool,
    removed: &mut Removed,
) -> io::Result<()> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(());
    }
    // A symlinked parent (a linked T3 home) is fine; a symlinked folder is not.
    let real_root = fs::canonicalize(root)?;
    let real_parent = fs::canonicalize(root.parent().unwrap_or(root))?;
    if Some(real_root.as_path())
        != root
            .file_name()
            .map(|name| real_parent.join(name))
            .as_deref()
    {
        return Ok(());
    }
    let cutoff = now.saturating_sub(days * DAY_MS);
    let mut pending = vec![real_root.clone()];
    let mut visited = 0;
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            visited += 1;
            if visited > MAX_VISITED {
                return Ok(());
            }
            let target = entry?.path();
            if !target.starts_with(&real_root) {
                continue;
            }
            let meta = fs::symlink_metadata(&target)?;
            if meta.file_type().is_symlink() || fs::canonicalize(&target)? != target {
                continue;
            }
            let name = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if meta.is_dir() && rotated_logs {
                pending.push(target);
            } else if meta.is_file() && (!rotated_logs || is_rotated_log(name)) {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                    .map(|at| at.as_millis() as u64);
                if modified.is_some_and(|at| at < cutoff) {
                    // Settings may have changed since the sweep began.
                    if retention_days(state_dir, rotated_logs) != Some(days) {
                        return Ok(());
                    }
                    fs::remove_file(&target)?;
                    removed.files += 1;
                    removed.bytes += meta.len();
                }
            }
        }
    }
    Ok(())
}

fn entry(kind: &str, outcome: &str, reason: String, removed: &Removed) -> Value {
    let some = |value: u64| {
        if removed.files > 0 {
            json!(value)
        } else {
            Value::Null
        }
    };
    json!({
        "kind": kind,
        "outcome": outcome,
        "reason": reason,
        "path": null,
        "projectPath": null,
        "threadId": null,
        "threadTitle": null,
        "bytes": some(removed.bytes),
        "files": some(removed.files),
    })
}

fn sweep(state_dir: &Path, trigger: &str, storage_cleanup: &Value) -> Value {
    let now = now_millis();
    let mut entries = Vec::new();
    for (kind, root, key, label, singular) in [
        (
            "browser-artifacts",
            state_dir.join("browser-artifacts"),
            "browserArtifactsAfterDays",
            "browser artifacts",
            "browser artifact",
        ),
        (
            "logs",
            state_dir.join("logs"),
            "logsAfterDays",
            "rotated logs",
            "rotated log",
        ),
    ] {
        let Some(days) = storage_cleanup[key].as_u64() else {
            continue;
        };
        let mut removed = Removed::default();
        let result = clean_files(state_dir, &root, days, now, kind == "logs", &mut removed);
        entries.push(match result {
            Ok(()) if removed.files == 0 => {
                entry(kind, "kept", "No expired files".into(), &removed)
            }
            Ok(()) => {
                let noun = if removed.files == 1 { singular } else { label };
                entry(
                    kind,
                    "removed",
                    format!("Removed {} {noun}", removed.files),
                    &removed,
                )
            }
            Err(error) => {
                let message = error.to_string();
                let reason = message.lines().next().unwrap_or_default().to_owned();
                entry(kind, "failed", reason, &removed)
            }
        });
    }
    let (mut removed, mut kept, mut failed, mut bytes_freed) = (0, 0, 0, 0);
    for entry in &entries {
        match entry["outcome"].as_str() {
            Some("removed") => removed += 1,
            Some("failed") => failed += 1,
            _ => kept += 1,
        }
        if entry["outcome"] != "kept" {
            bytes_freed += entry["bytes"].as_u64().unwrap_or(0);
        }
    }
    let priority = |entry: &Value| match entry["outcome"].as_str() {
        Some("failed") => 0,
        Some("removed") => 1,
        _ => 3,
    };
    entries.sort_by_key(priority);
    let omitted = entries.len().saturating_sub(REPORT_ENTRY_LIMIT);
    entries.truncate(REPORT_ENTRY_LIMIT);
    json!({
        "trigger": trigger,
        "startedAt": iso_millis(now),
        "finishedAt": iso_millis(now_millis()),
        "entries": entries,
        "counts": {"removed": removed, "kept": kept, "failed": failed},
        "omittedCount": omitted,
        "bytesFreed": bytes_freed,
    })
}

/// `runNow`: one manual sweep at a time, then published to report subscribers.
pub async fn run_now(state_dir: &Path) -> Result<Value, store::SettingsError> {
    let lock = store::write_lock(&state_dir.join(".storage-cleanup"));
    let _guard = lock.lock().await;
    let settings = store::load(state_dir)?.settings;
    let storage_cleanup = settings["storageCleanup"].clone();
    let directory = state_dir.to_path_buf();
    let report = tokio::task::spawn_blocking(move || sweep(&directory, "manual", &storage_cleanup))
        .await
        .map_err(|error| store::SettingsError::new("read-file", error.to_string()))?;
    reports(state_dir).send_replace(Some(report.clone()));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotated_log_names_match_the_original_pattern() {
        for name in ["server.log.1", "trace.ndjson.12"] {
            assert!(is_rotated_log(name), "{name}");
        }
        for name in ["server.log", "server.log.", "server.txt.1", "server.log.1a"] {
            assert!(!is_rotated_log(name), "{name}");
        }
    }

    #[test]
    fn shell_words_quote_like_the_original() {
        assert_eq!(shell_word("/home/a/.t3"), "/home/a/.t3");
        assert_eq!(shell_word("/tmp/it's here"), "'/tmp/it'\"'\"'s here'");
    }
}
