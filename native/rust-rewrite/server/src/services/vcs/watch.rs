//! `subscribeVcsStatus` and `subscribeVcsBranch`. The original watches HEAD and the index
//! and republishes when another RPC changes the repository. This port polls a fingerprint
//! of the same files and wakes early on a process-wide change signal that the mutating
//! methods and the refresh methods raise. A stream's task ends when its receiver drops.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::git::GitCommandError;
use super::status::{branch_status, fingerprint, local_status, remote_status, watched_paths};

static CHANGES: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::channel(0).0);
const POLL: Duration = Duration::from_millis(500);
/// Remote counts are re-read every 15 seconds, the original's upstream refresh interval.
const REMOTE_EVERY_POLLS: u32 = 30;

/// Tells every open stream to re-read now instead of at its next poll.
pub fn notify_changed() {
    CHANGES.send_modify(|generation| *generation = generation.wrapping_add(1));
}

/// Re-reads the watched files' identity each poll. A folder that is not a repository yet has
/// no paths; it asks Git again every few polls, so a later `git init` is noticed.
struct Watched {
    cwd: PathBuf,
    paths: Option<Vec<PathBuf>>,
    polls: u32,
}

impl Watched {
    async fn new(cwd: PathBuf) -> Self {
        let paths = watched_paths(&cwd).await;
        Self {
            cwd,
            paths,
            polls: 0,
        }
    }

    fn current(&self) -> Option<String> {
        self.paths.as_deref().map(fingerprint)
    }

    /// Whether HEAD or the index moved since the last poll.
    async fn moved(&mut self, last: &mut Option<String>) -> bool {
        self.polls = self.polls.wrapping_add(1);
        if self.paths.is_none() && self.polls.is_multiple_of(4) {
            self.paths = watched_paths(&self.cwd).await;
        }
        let next = self.current();
        let moved = next != *last;
        *last = next;
        moved
    }
}

/// Waits for the next poll or change signal; `None` once the subscriber is gone.
async fn next_tick(
    tx: &mpsc::Sender<Vec<Value>>,
    changes: &mut watch::Receiver<u64>,
) -> Option<bool> {
    tokio::select! {
        () = tx.closed() => None,
        changed = changes.changed() => changed.ok().map(|()| true),
        () = tokio::time::sleep(POLL) => Some(false),
    }
}

pub async fn status_stream(
    cwd: PathBuf,
    include_remote: bool,
) -> Result<(Vec<Value>, mpsc::Receiver<Vec<Value>>), GitCommandError> {
    let mut changes = CHANGES.subscribe();
    changes.mark_unchanged();
    let mut watched = Watched::new(cwd.clone()).await;
    let mut last = watched.current();
    let mut local = local_status(&cwd).await?;
    let mut remote = if include_remote {
        remote_status(&cwd).await?
    } else {
        None
    };
    let snapshot = json!({"_tag": "snapshot", "local": local, "remote": remote});
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut polls = 0u32;
        while let Some(signalled) = next_tick(&tx, &mut changes).await {
            polls = polls.wrapping_add(1);
            let moved = watched.moved(&mut last).await;
            let mut batch = Vec::new();
            if (signalled || moved)
                && let Ok(next) = local_status(&cwd).await
                && next != local
            {
                batch.push(json!({"_tag": "localUpdated", "local": next}));
                local = next;
            }
            let remote_due = signalled || moved || polls.is_multiple_of(REMOTE_EVERY_POLLS);
            if include_remote
                && remote_due
                && let Ok(next) = remote_status(&cwd).await
                && next != remote
            {
                batch.push(json!({"_tag": "remoteUpdated", "remote": next}));
                remote = next;
            }
            if !batch.is_empty() && tx.send(batch).await.is_err() {
                return;
            }
        }
    });
    Ok((vec![snapshot], rx))
}

pub async fn branch_stream(
    cwd: PathBuf,
) -> Result<(Vec<Value>, mpsc::Receiver<Vec<Value>>), GitCommandError> {
    let mut changes = CHANGES.subscribe();
    changes.mark_unchanged();
    let mut watched = Watched::new(cwd.clone()).await;
    let mut last = watched.current();
    let mut branch = branch_status(&cwd).await?;
    let initial = vec![branch.clone()];
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        while let Some(signalled) = next_tick(&tx, &mut changes).await {
            let moved = watched.moved(&mut last).await;
            if !(signalled || moved) {
                continue;
            }
            let Ok(next) = branch_status(&cwd).await else {
                continue;
            };
            if next != branch {
                branch = next;
                if tx.send(vec![branch.clone()]).await.is_err() {
                    return;
                }
            }
        }
    });
    Ok((initial, rx))
}
