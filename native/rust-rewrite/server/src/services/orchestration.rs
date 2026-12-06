//! The `orchestration.*` read methods, on the persisted projection the
//! original server writes.
//!
//! [`db`] opens `<stateDir>/statev2.sqlite`, the original's own file, so a
//! database the original wrote is read as it stands and a fresh one is
//! created with the same schema. [`events`] and [`receipts`] carry the event
//! log and the command receipts; [`shell`], [`reads`] and [`projection`]
//! answer the read RPCs from the projection tables.
//!
//! Only the tags in [`METHODS`] are owned here. The engine's writes
//! (`dispatchCommand`, `launchThread`, the stops), its subscriptions, and the
//! four reads that need it (`searchThread`, `searchThreads`, `getTurnDiff`,
//! `getFullThreadDiff`, `getNativeChildWork`) come in a later wave and stay
//! with the older lane in `auth/rpc.rs` until then.

pub mod db;
pub mod decode;
pub mod events;
pub mod projection;
pub mod reads;
pub mod receipts;
pub mod shell;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use db::{Store, StoreError};
use decode::Invalid;
use events::EventStore;
use projection::Projected;
use reads::OlderSettledCursor;

const READ: &str = "orchestration:read";

/// Each owned method and the scope the original requires for it.
/// Whether this family answers `tag`; the RPC lane sends every other
/// `orchestration.*` tag to the older handler.
pub fn owns(tag: &str) -> bool {
    METHODS.iter().any(|(method, _)| *method == tag)
}

const METHODS: &[(&str, &str)] = &[
    ("orchestration.getArchivedShellSnapshot", READ),
    ("orchestration.getOlderSettledThreads", READ),
    ("orchestration.getThreadFamily", READ),
    ("orchestration.getThreadLinkMetadata", READ),
    ("orchestration.getThreadProjection", READ),
    ("orchestration.getThreadTitles", READ),
    ("orchestration.getTurnItem", READ),
    ("orchestration.getWorkflowScript", READ),
    ("orchestration.getWorktreeThreadIds", READ),
];

/// What the service depends on outside its state directory, for a test.
pub struct OrchestrationOptions {
    /// The home directory the workflow-script root sits under.
    pub home: PathBuf,
    /// `CLAUDE_CONFIG_DIR`, which moves that root.
    pub config_dir: Option<String>,
}

impl Default for OrchestrationOptions {
    fn default() -> Self {
        Self {
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default(),
            config_dir: std::env::var("CLAUDE_CONFIG_DIR").ok(),
        }
    }
}

/// One state directory's reads. A connection is opened per request: a
/// `rusqlite::Connection` belongs to one thread, and these reads are short.
pub struct OrchestrationServices {
    state_dir: PathBuf,
    options: OrchestrationOptions,
}

impl OrchestrationServices {
    pub fn new(state_dir: &Path, options: OrchestrationOptions) -> Self {
        Self {
            state_dir: state_dir.to_path_buf(),
            options,
        }
    }

    fn store(&self) -> Result<Store, StoreError> {
        Store::open(&self.state_dir)
    }

    /// `None` for a tag this family does not own. A payload is decoded
    /// before the scope is checked, as the original's RPC server does.
    pub fn dispatch(&self, ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
        let (_, scope) = METHODS.iter().find(|(method, _)| *method == tag)?;
        let method = tag.strip_prefix("orchestration.")?;
        let input = match decode(method, payload) {
            Ok(input) => input,
            Err(Invalid(message)) => return Some(decode_failure(method, payload, &message)),
        };
        if !ctx.has_scope(scope) {
            return Some(missing_scope(scope));
        }
        Some(self.answer(input))
    }

    fn answer(&self, input: Input) -> Dispatch {
        // A script read needs no database.
        if let Input::WorkflowScript(script) = &input {
            return match reads::workflow_script(
                &script.script_path,
                &self.options.home,
                self.options.config_dir.as_deref(),
            ) {
                Ok(value) => Dispatch::Success(value),
                // The tag derives its own message from `reason`, so the
                // wire carries no message field.
                Err(error) => Dispatch::Failure(json!({
                    "_tag": "OrchestrationGetWorkflowScriptError",
                    "reason": error.reason,
                    "scriptPath": error.path,
                })),
            };
        }
        let store = match self.store() {
            Ok(store) => store,
            Err(error) => return input.failure(&error.0),
        };
        let sql = store.connection();
        let sequence = || EventStore::new(&store).latest_application_sequence();
        let read = match &input {
            Input::WorkflowScript(_) => unreachable!("answered above"),
            Input::ThreadTitles(ids) => reads::thread_titles(sql, ids),
            Input::ThreadLinkMetadata(ids) => reads::thread_link_metadata(sql, ids),
            Input::ThreadFamily(thread_id) => {
                sequence().and_then(|at| reads::thread_family(sql, thread_id, at))
            }
            Input::WorktreeThreadIds(path) => reads::worktree_thread_ids(sql, path),
            Input::ArchivedShellSnapshot => {
                sequence().and_then(|at| reads::archived_shell_snapshot(sql, at))
            }
            Input::OlderSettledThreads(page) => {
                let cursor = OlderSettledCursor {
                    settled_at: &page.settled_at,
                    thread_id: page.thread_id.as_deref(),
                    project_ids: page.project_ids.as_deref(),
                    limit: page.limit,
                };
                sequence().and_then(|at| reads::older_settled_threads(sql, &cursor, at))
            }
            Input::TurnItem(item) => reads::turn_item(sql, &item.thread_id, &item.item_id),
            Input::ThreadProjection(thread_id) => {
                match projection::thread_projection(sql, thread_id) {
                    Ok(Projected::Found(value)) => Ok(value),
                    Ok(Projected::NotFound) => Err(db::StoreError(format!(
                        "Failed to load orchestration V2 thread {thread_id}"
                    ))),
                    Err(error) => Err(error),
                }
            }
        };
        match read {
            Ok(value) => Dispatch::Success(value),
            Err(error) => input.failure(&error.0),
        }
    }
}

/// One decoded read request.
enum Input {
    ArchivedShellSnapshot,
    OlderSettledThreads(decode::OlderSettled),
    ThreadFamily(String),
    ThreadLinkMetadata(Vec<String>),
    ThreadProjection(String),
    ThreadTitles(Vec<String>),
    TurnItem(decode::TurnItemRef),
    WorkflowScript(decode::WorkflowScript),
    WorktreeThreadIds(String),
}

fn decode(method: &str, payload: &Value) -> decode::Decoded<Input> {
    Ok(match method {
        "getArchivedShellSnapshot" => {
            decode::empty(payload)?;
            Input::ArchivedShellSnapshot
        }
        "getOlderSettledThreads" => Input::OlderSettledThreads(decode::older_settled(payload)?),
        "getThreadFamily" => Input::ThreadFamily(decode::thread_id(payload)?),
        "getThreadLinkMetadata" => Input::ThreadLinkMetadata(decode::thread_ids(payload)?),
        "getThreadTitles" => Input::ThreadTitles(decode::thread_ids(payload)?),
        "getTurnItem" => Input::TurnItem(decode::turn_item(payload)?),
        "getWorkflowScript" => Input::WorkflowScript(decode::workflow_script(payload)?),
        "getWorktreeThreadIds" => Input::WorktreeThreadIds(decode::worktree_path(payload)?),
        _ => Input::ThreadProjection(decode::thread_id(payload)?),
    })
}

impl Input {
    /// The error each method wraps a read failure in, as `ws.ts` does.
    fn failure(&self, detail: &str) -> Dispatch {
        match self {
            Self::ArchivedShellSnapshot => {
                shell_snapshot_failure("Failed to load archived thread snapshot")
            }
            Self::OlderSettledThreads(_) => {
                shell_snapshot_failure("Failed to load older settled threads")
            }
            Self::ThreadFamily(_) => shell_snapshot_failure("Failed to load the thread family"),
            Self::ThreadLinkMetadata(_) => {
                shell_snapshot_failure("Failed to load thread link metadata")
            }
            Self::ThreadTitles(_) => shell_snapshot_failure("Failed to load thread titles"),
            Self::WorktreeThreadIds(_) => {
                shell_snapshot_failure("Failed to load the worktree's threads")
            }
            Self::TurnItem(item) => {
                thread_projection_failure(&item.thread_id, "Failed to load turn item")
            }
            Self::ThreadProjection(thread_id) => thread_projection_failure(thread_id, detail),
            Self::WorkflowScript(script) => Dispatch::Failure(json!({
                "_tag": "OrchestrationGetWorkflowScriptError",
                "reason": "read-failed",
                "scriptPath": script.script_path,
            })),
        }
    }
}

/// A payload the method's own schema refuses. The original answers the
/// method's own error, so a decode failure carries the same tag.
fn decode_failure(method: &str, payload: &Value, message: &str) -> Dispatch {
    let thread_id = || {
        payload
            .get("threadId")
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    match method {
        "getWorkflowScript" => Dispatch::Failure(json!({
            "_tag": "OrchestrationGetWorkflowScriptError",
            "reason": "invalid-path",
            "scriptPath": payload.get("scriptPath").and_then(Value::as_str).unwrap_or_default(),
        })),
        "getTurnItem" | "getThreadProjection" => thread_projection_failure(thread_id(), message),
        _ => shell_snapshot_failure(message),
    }
}

/// `OrchestrationV2GetShellSnapshotError`, which the shell reads wrap their
/// failures in. The original's `cause` is a defect and is left out.
fn shell_snapshot_failure(message: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "OrchestrationV2GetShellSnapshotError",
        "message": message,
    }))
}

fn thread_projection_failure(thread_id: &str, message: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "OrchestrationV2GetThreadProjectionError",
        "threadId": thread_id,
        "message": message,
    }))
}

pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if !METHODS.iter().any(|(method, _)| *method == tag) {
        return None;
    }
    OrchestrationServices::new(&ctx.state_dir, OrchestrationOptions::default())
        .dispatch(ctx, tag, payload)
}
