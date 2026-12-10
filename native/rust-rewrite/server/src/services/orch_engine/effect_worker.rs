//! The outbox worker for the effects this server can run today.
//!
//! One worker per state directory starts the first time the live dispatch
//! path commits there and is woken after every commit; a slow poll also picks
//! up rows another connection wrote. Effects of one thread still run in the
//! order the outbox claims them.
//!
//! This server hosts no provider runtime yet, so a session detach, a title
//! change or a model selection for a live session has nothing to act on and
//! settles at once. Once provider runtimes move here, those need real
//! handlers. Title generation calls a model, and checkpoint capture and the
//! provider effects need a workspace or runtime, so they are left pending for
//! a server that can. The one exception is `provider-turn.start` for an
//! instance with an ACP adapter registered in `acp_turn`, which nothing
//! registers in production.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use serde_json::json;
use tokio::sync::Notify;

#[path = "attachment_cleanup.rs"]
mod attachment_cleanup;
#[path = "delegated_stop.rs"]
mod delegated_stop;

use super::{
    effect::EffectKind,
    outbox::{ClaimRequest, EffectRow, Outbox},
    outbox_sqlite::SqliteOutbox,
    purge_sqlite, sqlite_store,
    store::BoxFut,
    worker::{ExecutionFailure, NonProviderExecutor, run_once_for},
};
use crate::services::{self, Dispatch, Lane};

/// `EffectWorker`'s default retry budget.
const MAX_ATTEMPTS: u32 = 5;
const POLL: Duration = Duration::from_secs(5);

/// Effects with a local handler below.
const LOCAL: &[&str] = &[
    "scheduled-tasks.cleanup",
    "terminal.cleanup",
    "preview.cleanup",
    "thread-content.purge",
    "attachment.cleanup",
    "delegated-tasks.stop",
];

/// Provider-session effects with no runtime here to act on.
const RUNTIMELESS: &[&str] = &[
    "provider-session.detach",
    "provider-session.apply-thread-title",
    "provider-session.apply-model-selection",
];

fn kinds(tags: &[&str]) -> Vec<EffectKind> {
    tags.iter()
        .map(|tag| EffectKind::parse(tag).expect("effect belongs to original catalog"))
        .collect()
}

/// Starts the worker for `state_dir` if it is not running, and wakes it.
pub fn wake(state_dir: &Path) {
    static WORKERS: OnceLock<Mutex<HashMap<PathBuf, Arc<Notify>>>> = OnceLock::new();
    let mut workers = WORKERS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let notify = workers.entry(state_dir.to_path_buf()).or_insert_with(|| {
        let notify = Arc::new(Notify::new());
        tokio::spawn(run(state_dir.to_path_buf(), Arc::clone(&notify)));
        notify
    });
    notify.notify_one();
}

async fn run(state_dir: PathBuf, notify: Arc<Notify>) {
    let outbox = match open(&state_dir) {
        Ok(outbox) => outbox,
        Err(error) => {
            eprintln!("orchestration effect worker could not open its outbox: {error}");
            return;
        }
    };
    let executor = LocalEffects {
        state_dir: state_dir.clone(),
    };
    loop {
        drain_with(&outbox, &executor).await;
        tokio::select! {
            () = notify.notified() => {}
            () = tokio::time::sleep(POLL) => {}
        }
    }
}

/// Runs every claimable effect for `state_dir` now and returns how many
/// settled, for a caller that needs the outbox quiet.
pub async fn drain(state_dir: &Path) -> rusqlite::Result<usize> {
    let outbox = open(state_dir)?;
    let executor = LocalEffects {
        state_dir: state_dir.to_path_buf(),
    };
    Ok(drain_with(&outbox, &executor).await)
}

async fn drain_with(outbox: &SqliteOutbox, executor: &LocalEffects) -> usize {
    let mut settled = 0;
    loop {
        let progressed = match settle_runtimeless(outbox).await {
            Ok(true) => true,
            Ok(false) => {
                let local =
                    run_once_for(outbox, executor, Some(0), MAX_ATTEMPTS, Some(kinds(LOCAL)))
                        .await
                        .unwrap_or_else(|error| {
                            eprintln!("orchestration effect worker step failed: {}", error.0);
                            false
                        });
                local
                    || super::acp_turn::run_next(outbox, &executor.state_dir)
                        .await
                        .unwrap_or_else(|error| {
                            eprintln!("orchestration effect worker step failed: {}", error.0);
                            false
                        })
            }
            Err(error) => {
                eprintln!("orchestration effect worker step failed: {}", error.0);
                false
            }
        };
        if !progressed {
            return settled;
        }
        settled += 1;
    }
}

fn open(state_dir: &Path) -> rusqlite::Result<SqliteOutbox> {
    let connection = rusqlite::Connection::open(state_dir.join("statev2.sqlite"))?;
    connection.busy_timeout(Duration::from_secs(5))?;
    Ok(SqliteOutbox::new(connection))
}

async fn settle_runtimeless(outbox: &SqliteOutbox) -> super::store::Stored<bool> {
    let worker_id = uuid::Uuid::new_v4().to_string();
    let Some(row) = outbox
        .claim_next(&ClaimRequest {
            worker_id: worker_id.clone(),
            exclude_restart_continuations: true,
            max_running_title_generations: Some(0),
            only_kinds: Some(kinds(RUNTIMELESS)),
        })
        .await?
    else {
        return Ok(false);
    };
    outbox.succeed(&row.id, &worker_id).await?;
    Ok(true)
}

struct LocalEffects {
    state_dir: PathBuf,
}

impl LocalEffects {
    /// Runs a cleanup through the service that owns it, as the original's
    /// `ResourceCleanupService` calls its managers.
    async fn close(&self, tag: &str, payload: serde_json::Value) -> Result<(), ExecutionFailure> {
        let ctx = Lane {
            state_dir: self.state_dir.clone(),
            workspace_root: std::env::temp_dir(),
        }
        .context(&["terminal:operate", "preview:operate"]);
        match services::route(&ctx, "orchestration-effect-worker", tag, &payload).await {
            Some(Dispatch::Success(_)) | None => Ok(()),
            Some(Dispatch::Failure(error)) => Err(ExecutionFailure::Retryable(error.to_string())),
            Some(Dispatch::Stream { .. }) => Ok(()),
        }
    }

    /// `ResourceCleanupService.cleanupDevices`: one `device.close` per session
    /// the thread holds, all tried, failing with the first failure. Sessions
    /// live in the device service's memory, so with none started there is
    /// nothing to release.
    async fn cleanup_devices(&self, thread: &str) -> Result<(), ExecutionFailure> {
        let Some(devices) = services::device::existing_device_services(&self.state_dir) else {
            return Ok(());
        };
        let sessions: Vec<serde_json::Value> = devices.snapshot()["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|session| session["threadId"].as_str() == Some(thread))
            .cloned()
            .collect();
        let ctx = Lane {
            state_dir: self.state_dir.clone(),
            workspace_root: std::env::temp_dir(),
        }
        .context(&["orchestration:operate"]);
        let mut failure = None;
        for session in sessions {
            let payload = json!({
                "threadId": thread,
                "hostId": session["hostId"],
                "deviceId": session["deviceId"],
            });
            if let Some(Dispatch::Failure(error)) = services::route(
                &ctx,
                "orchestration-effect-worker",
                "device.close",
                &payload,
            )
            .await
            {
                failure.get_or_insert(ExecutionFailure::Retryable(error.to_string()));
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

impl NonProviderExecutor for LocalEffects {
    fn supports(&self, kind: EffectKind) -> bool {
        LOCAL.contains(&kind.as_str())
    }

    fn execute<'a>(&'a self, row: &'a EffectRow) -> BoxFut<'a, Result<(), ExecutionFailure>> {
        Box::pin(async move {
            let thread = row.thread_id.as_str().to_owned();
            match row.request.kind.as_str() {
                // Archive and delete queue this one per-thread teardown, so it
                // also releases the thread's device claims.
                "terminal.cleanup" => {
                    let terminals = self
                        .close(
                            "terminal.close",
                            json!({ "threadId": thread, "deleteHistory": true }),
                        )
                        .await;
                    let devices = self.cleanup_devices(&thread).await;
                    terminals.and(devices)
                }
                "preview.cleanup" => {
                    self.close("preview.close", json!({ "threadId": thread }))
                        .await
                }
                "scheduled-tasks.cleanup" => {
                    let state_dir = self.state_dir.clone();
                    blocking(move || {
                        services::scheduled::store::Store::open(&state_dir)
                            .and_then(|store| store.delete_for_thread(&thread))
                            .map(drop)
                            .map_err(|error| format!("{error:?}"))
                    })
                    .await
                }
                "thread-content.purge" => {
                    let path = self.state_dir.join("statev2.sqlite");
                    blocking(move || {
                        let connection =
                            rusqlite::Connection::open(path).map_err(|error| error.to_string())?;
                        connection
                            .busy_timeout(Duration::from_secs(5))
                            .map_err(|error| error.to_string())?;
                        purge_sqlite::purge_deleted_thread(&connection, &thread)
                            .map(drop)
                            .map_err(|error| error.to_string())
                    })
                    .await
                }
                "attachment.cleanup" => {
                    let state_dir = self.state_dir.clone();
                    let arguments = row.request.arguments.clone();
                    blocking(move || {
                        let dir = services::server_misc::attachments::attachments_dir(&state_dir);
                        attachment_cleanup::run(&dir, &arguments, |candidates| {
                            let store =
                                sqlite_store::shared(&state_dir).map_err(|error| error.0)?;
                            store
                                .read(|sql| {
                                    attachment_cleanup::thread_attachment_ids(
                                        sql, &thread, candidates,
                                    )
                                })
                                .map_err(|error| error.0)
                        })
                    })
                    .await
                }
                "delegated-tasks.stop" => {
                    let store = sqlite_store::shared(&self.state_dir)
                        .map_err(|error| ExecutionFailure::Retryable(error.0))?;
                    let reason = row
                        .request
                        .arguments
                        .get("reason")
                        .and_then(serde_json::Value::as_str);
                    delegated_stop::stop_delegated_tasks(
                        store.as_ref(),
                        &thread,
                        row.command_id.as_str(),
                        reason,
                    )
                    .await
                    .map_err(ExecutionFailure::Retryable)
                }
                other => Err(ExecutionFailure::Terminal(format!(
                    "no handler for {other}"
                ))),
            }
        })
    }
}

async fn blocking(
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), ExecutionFailure> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ExecutionFailure::Retryable(error.to_string()))?
        .map_err(ExecutionFailure::Retryable)
}
