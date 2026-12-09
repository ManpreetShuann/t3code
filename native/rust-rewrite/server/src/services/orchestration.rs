//! The `orchestration.*` read methods, on the persisted projection the
//! original server writes.
//!
//! [`db`] opens `<stateDir>/statev2.sqlite`, the original's own file, so a
//! database the original wrote is read as it stands and a fresh one is
//! created with the same schema. [`events`] and [`receipts`] carry the event
//! log and the command receipts; [`shell`], [`reads`] and [`projection`]
//! answer the read RPCs from the projection tables.
//!
//! [`checkpoints`] and [`diffs`] answer the two checkpoint diffs, which read
//! the projection's checkpoint rows and then run Git over the refs the
//! original's capture wrote, through [`git`].
//!
//! Only the tags in [`METHODS`] are owned here. The engine's writes
//! (`dispatchCommand`, `launchThread`, the stops) and its subscriptions come
//! in a later wave and stay with the older lane in `auth/rpc.rs` until then.

pub mod checkpoints;
pub mod copied_project_bundle;
pub mod db;
pub mod decode;
pub mod diffs;
pub mod events;
pub mod find_text;
pub mod fold;
mod fold_table;
pub mod git;
pub mod matcher;
pub mod native_child_work;
pub mod project_threads_catalog;
pub mod projects;
pub mod projection;
pub mod reads;
pub mod receipts;
pub mod shell;
pub mod snippet;
pub mod thread_find;
pub mod thread_search;
pub mod thread_text_transcript;
#[cfg(target_os = "linux")]
pub(crate) mod workspace_thread_reads;
#[cfg(target_os = "linux")]
pub(crate) mod workspace_shell_http;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{Dispatch, ServiceContext, missing_scope};
use db::{Store, StoreError};
use decode::Invalid;
use events::EventStore;
use projection::Projected;
use reads::OlderSettledCursor;

const READ: &str = "orchestration:read";

/// `DateTime.now` in epoch milliseconds, which the search ranking's decay and
/// pick window are measured against.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Each owned method and the scope the original requires for it.
/// Whether this family answers `tag`; the RPC lane sends every other
/// `orchestration.*` tag to the older handler.
pub fn owns(tag: &str) -> bool {
    METHODS.iter().any(|(method, _)| *method == tag)
}

const METHODS: &[(&str, &str)] = &[
    ("orchestration.getArchivedShellSnapshot", READ),
    ("orchestration.getFullThreadDiff", READ),
    ("orchestration.getNativeChildWork", READ),
    ("orchestration.getOlderSettledThreads", READ),
    ("orchestration.getThreadFamily", READ),
    ("orchestration.getThreadLinkMetadata", READ),
    ("orchestration.getThreadProjection", READ),
    ("orchestration.getThreadTitles", READ),
    ("orchestration.getTurnDiff", READ),
    ("orchestration.getTurnItem", READ),
    ("orchestration.getWorkflowScript", READ),
    ("orchestration.getWorktreeThreadIds", READ),
    ("orchestration.searchThread", READ),
    ("orchestration.searchThreads", READ),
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

    /// `CheckpointDiffQuery`: the unchanged range answers before anything is
    /// read, then the checkpoint rows are read and Git runs over them.
    fn answer_diff(&self, request: &DiffRequest) -> Dispatch {
        let range = &request.range;
        if range.from_turn_count == range.to_turn_count {
            return Dispatch::Success(diffs::empty(&range.thread_id, range.to_turn_count));
        }
        let context = match self.store() {
            Err(error) => Err(StoreError(error.0)),
            Ok(store) => checkpoints::context(store.connection(), &range.thread_id),
        };
        let context = match context {
            // An unknown thread is `CheckpointThreadNotFoundError`.
            Ok(Some(context)) => context,
            Ok(None) | Err(_) => return request.failure(),
        };
        let range = diffs::Range {
            thread_id: range.thread_id.clone(),
            from_turn_count: range.from_turn_count,
            to_turn_count: range.to_turn_count,
            ignore_whitespace: range.ignore_whitespace.unwrap_or(true),
        };
        match diffs::turn_diff(&range, &context) {
            Ok(value) => Dispatch::Success(value),
            Err(_) => request.failure(),
        }
    }

    /// `searchThreadsWithOlderSettledRows`: the message hits, and with
    /// `olderSettledBefore` the rows of the best older settled matches, which
    /// shells that omit older settled threads do not hold.
    fn answer_search_threads(
        &self,
        store: &Store,
        request: &decode::SearchThreads,
    ) -> Result<Value, StoreError> {
        let sql = store.connection();
        let matches = if request.titles_only {
            Vec::new()
        } else {
            thread_search::search(
                sql,
                &thread_search::Request {
                    query: request.query.clone(),
                    limit: usize::try_from(request.limit.unwrap_or(50)).unwrap_or(50),
                    project_ids: request.project_ids.clone(),
                    excluded_thread_ids: Vec::new(),
                    picks: true,
                },
                now_ms(),
            )?
        };
        let answered: Vec<Value> = matches.iter().map(thread_search::Match::to_json).collect();
        let Some(before) = &request.older_settled_before else {
            return Ok(json!({ "matches": answered }));
        };
        let message_thread_ids: Vec<String> = matches
            .iter()
            .map(|found| found.thread_id.clone())
            .collect();
        let thread_ids = thread_search::search_older_settled(
            sql,
            before,
            request.project_ids.as_deref(),
            &message_thread_ids,
        )?;
        let snapshot_sequence = EventStore::new(store).latest_application_sequence()?;
        let mut threads = if thread_ids.is_empty() {
            Vec::new()
        } else {
            shell::read_shell_snapshot(
                sql,
                &shell::ShellQuery {
                    location: Some("active"),
                    thread_ids: Some(thread_ids.clone()),
                    ..shell::ShellQuery::default()
                },
            )?
            .threads
        };
        // `loadOlderSettledThreadsPage` answers the rows in the order the
        // ranking listed their ids.
        let order: std::collections::HashMap<&str, usize> = thread_ids
            .iter()
            .enumerate()
            .map(|(index, id)| (id.as_str(), index))
            .collect();
        threads.sort_by_key(|thread| {
            thread
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| order.get(id).copied())
                .unwrap_or(usize::MAX)
        });
        Ok(json!({
            "matches": answered,
            "snapshotSequence": snapshot_sequence,
            "threads": threads,
        }))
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
        // A diff reads its checkpoint rows, drops the connection, and only
        // then runs Git: the rows are all it needs from the database.
        if let Input::TurnDiff(range) = &input {
            return self.answer_diff(range);
        }
        let store = match self.store() {
            Ok(store) => store,
            Err(error) => return input.failure(&error.0),
        };
        let sql = store.connection();
        let sequence = || EventStore::new(&store).latest_application_sequence();
        let read = match &input {
            Input::WorkflowScript(_) | Input::TurnDiff(_) => unreachable!("answered above"),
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
            Input::NativeChildWork(thread_id) => {
                match native_child_work::get_native_child_work(sql, &self.state_dir, thread_id) {
                    // `getThreadRecords` fails for a thread that is not
                    // there, and the method answers its own error.
                    Ok(None) => return input.failure("thread not found"),
                    Ok(Some(native_child_work::ChildWork::None)) => {
                        Ok(native_child_work::no_children())
                    }
                    // The gate passed, so the answer is the provider's own
                    // trajectory, which this port does not read.
                    Ok(Some(native_child_work::ChildWork::Unreadable { .. })) => {
                        return input.failure("the provider's trajectory is unported");
                    }
                    Err(error) => Err(error),
                }
            }
            Input::SearchThread(request) => {
                let request = thread_find::Request {
                    thread_id: request.thread_id.clone(),
                    query: request.query.clone(),
                    index: request.index.and_then(|index| usize::try_from(index).ok()),
                    offset: request.offset,
                    start: request.start.as_ref().and_then(|(entry_id, occurrence)| {
                        Some((entry_id.clone(), usize::try_from(*occurrence).ok()?))
                    }),
                };
                match thread_find::search_thread(sql, &request) {
                    Ok(thread_find::Found::Result(value)) => Ok(value),
                    // `ProjectionStoreThreadNotFoundError` reaches the client
                    // as the method's own error, like any other failure.
                    Ok(thread_find::Found::NotFound) => {
                        return input.failure("thread not found");
                    }
                    Err(error) => Err(error),
                }
            }
            Input::SearchThreads(request) => self.answer_search_threads(&store, request),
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
    TurnDiff(DiffRequest),
    OlderSettledThreads(decode::OlderSettled),
    ThreadFamily(String),
    ThreadLinkMetadata(Vec<String>),
    ThreadProjection(String),
    NativeChildWork(String),
    SearchThread(decode::SearchThread),
    SearchThreads(decode::SearchThreads),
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
        "getTurnDiff" => Input::TurnDiff(DiffRequest {
            whole_thread: false,
            range: decode::turn_diff(payload)?,
        }),
        "getFullThreadDiff" => Input::TurnDiff(DiffRequest {
            whole_thread: true,
            range: decode::full_thread_diff(payload)?,
        }),
        "getNativeChildWork" => Input::NativeChildWork(decode::thread_id(payload)?),
        "getOlderSettledThreads" => Input::OlderSettledThreads(decode::older_settled(payload)?),
        "searchThread" => Input::SearchThread(decode::search_thread(payload)?),
        "searchThreads" => Input::SearchThreads(decode::search_threads(payload)?),
        "getThreadFamily" => Input::ThreadFamily(decode::thread_id(payload)?),
        "getThreadLinkMetadata" => Input::ThreadLinkMetadata(decode::thread_ids(payload)?),
        "getThreadTitles" => Input::ThreadTitles(decode::thread_ids(payload)?),
        "getTurnItem" => Input::TurnItem(decode::turn_item(payload)?),
        "getWorkflowScript" => Input::WorkflowScript(decode::workflow_script(payload)?),
        "getWorktreeThreadIds" => Input::WorktreeThreadIds(decode::worktree_path(payload)?),
        _ => Input::ThreadProjection(decode::thread_id(payload)?),
    })
}

/// One checkpoint diff request and which of the two methods asked for it,
/// which decides only the error tag: `getFullThreadDiff` is
/// `getTurnDiff` from turn 0 (`CheckpointDiffQuery.getFullThreadDiff`).
struct DiffRequest {
    whole_thread: bool,
    range: decode::TurnDiff,
}

impl DiffRequest {
    /// `OrchestrationGetTurnDiffError` or `OrchestrationGetFullThreadDiffError`
    /// with the message `ws.ts` gives it. The original's `cause` is a defect
    /// and is left out.
    fn failure(&self) -> Dispatch {
        let (tag, message) = if self.whole_thread {
            (
                "OrchestrationGetFullThreadDiffError",
                "Failed to load full thread diff",
            )
        } else {
            ("OrchestrationGetTurnDiffError", "Failed to load turn diff")
        };
        Dispatch::Failure(json!({ "_tag": tag, "message": message }))
    }
}

impl Input {
    /// The error each method wraps a read failure in, as `ws.ts` does.
    fn failure(&self, detail: &str) -> Dispatch {
        match self {
            Self::TurnDiff(request) => request.failure(),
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
            Self::NativeChildWork(thread_id) => native_child_work_failure(thread_id, detail),
            Self::SearchThread(_) => search_thread_failure(detail),
            Self::SearchThreads(_) => search_threads_failure(detail),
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
        "getTurnDiff" => Dispatch::Failure(json!({
            "_tag": "OrchestrationGetTurnDiffError",
            "message": "Failed to load turn diff",
        })),
        "getFullThreadDiff" => Dispatch::Failure(json!({
            "_tag": "OrchestrationGetFullThreadDiffError",
            "message": "Failed to load full thread diff",
        })),
        "getNativeChildWork" => native_child_work_failure(thread_id(), message),
        "searchThread" => search_thread_failure(message),
        "searchThreads" => search_threads_failure(message),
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

/// `OrchestrationV2GetNativeChildWorkError`. Its `cause` is an optional
/// defect, as in the other reads, so the wire carries none.
fn native_child_work_failure(thread_id: &str, _message: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "OrchestrationV2GetNativeChildWorkError",
        "threadId": thread_id,
    }))
}

/// `OrchestrationV2SearchThreadError`, whose `cause` the schema requires, so
/// it carries the reason as a string where the original carries a defect.
fn search_thread_failure(message: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "OrchestrationV2SearchThreadError",
        "cause": message,
    }))
}

/// `OrchestrationSearchThreadsError`, with the message `ws.ts` gives it.
fn search_threads_failure(_message: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "OrchestrationSearchThreadsError",
        "message": "Failed to search threads",
    }))
}

fn thread_projection_failure(thread_id: &str, message: &str) -> Dispatch {
    Dispatch::Failure(json!({
        "_tag": "OrchestrationV2GetThreadProjectionError",
        "threadId": thread_id,
        "message": message,
    }))
}

/// Every read here is blocking: SQLite, and for a diff a Git process that may
/// run to its 30-second deadline. So the work goes to a blocking task rather
/// than hold a runtime worker while it waits.
pub async fn dispatch(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if !owns(tag) {
        return None;
    }
    let state_dir = ctx.state_dir.clone();
    let workspace_root = ctx.workspace_root.clone();
    let granted_scopes = ctx.granted_scopes.clone();
    let tag = tag.to_owned();
    let payload = payload.clone();
    tokio::task::spawn_blocking(move || {
        let ctx = ServiceContext {
            state_dir,
            workspace_root,
            granted_scopes,
        };
        OrchestrationServices::new(&ctx.state_dir, OrchestrationOptions::default())
            .dispatch(&ctx, &tag, &payload)
    })
    .await
    .ok()
    .flatten()
}
