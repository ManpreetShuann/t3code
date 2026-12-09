//! The thread aggregate: everything a decider may read.
//!
//! Field for field `OrchestrationV2ThreadProjection`
//! (`packages/contracts/src/orchestrationV2.ts` line 2461), which is also the
//! shape `services/orchestration/projection.rs` already answers
//! `getThreadProjection` with. Each collection holds the original's own record
//! objects, for the reason `command.rs` sets out: the records are pass-through
//! data whose schema lives in TypeScript, and the engine reads a named field
//! when it needs one.
//!
//! `visibleTurnItems` is not here. It is derived from `turnItems` by
//! `localVisibleTurnItems`, the client derives it too, and
//! `services/orchestration/projection.rs` already records it as a gap. Keeping
//! one gap in one place beats two half-ports.

use serde_json::Value;

use super::ids::{MessageId, RunId, ThreadId, Timestamp};

/// Reads a string field off one of the original's record objects.
pub fn field<'a>(record: &'a Value, name: &str) -> Option<&'a str> {
    record.get(name).and_then(Value::as_str)
}

/// A record's own `id`, which is how 15 of the 20 fold targets key.
pub fn record_id(record: &Value) -> Option<&str> {
    field(record, "id")
}

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct ThreadState {
    /// `None` until `thread.created` lands, which is what tells a decider the
    /// aggregate is empty.
    pub thread: Option<Value>,
    pub runs: Vec<Value>,
    pub attempts: Vec<Value>,
    pub nodes: Vec<Value>,
    pub subagents: Vec<Value>,
    pub provider_sessions: Vec<Value>,
    pub provider_threads: Vec<Value>,
    pub provider_turns: Vec<Value>,
    pub runtime_requests: Vec<Value>,
    pub messages: Vec<Value>,
    pub plans: Vec<Value>,
    pub turn_items: Vec<Value>,
    pub checkpoint_scopes: Vec<Value>,
    pub checkpoints: Vec<Value>,
    pub context_handoffs: Vec<Value>,
    pub context_transfers: Vec<Value>,
    pub updated_at: Timestamp,
    /// Other live threads a delete, archive or unarchive of this one reaches.
    pub cascade: Cascade,
    /// The shell's `latestRunCompletedAt`: when the run the sidebar presents
    /// as latest ended.
    pub latest_run_completed_at: Option<String>,
    /// Runs whose `effect:restart-continuation:<run>` outbox row is still
    /// pending or running (`awaitsRestartContinuation`).
    pub pending_restart_continuations: Vec<String>,
}

/// `liveSideChatIds` and the first level of `liveDeletionCascadeIds`: the
/// cross-thread work this server cannot commit yet, so a decider can refuse
/// it rather than leave those threads behind.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Cascade {
    pub side_chat_ids: Vec<String>,
    pub nested_thread_ids: Vec<String>,
}

impl ThreadState {
    pub fn is_empty(&self) -> bool {
        self.thread.is_none()
    }

    pub fn thread_id(&self) -> Option<ThreadId> {
        self.thread.as_ref().and_then(record_id).map(ThreadId::new)
    }

    /// Whether the thread row carries a `deletedAt`, which is how the read
    /// path decides a thread is gone (`projection.rs`).
    pub fn deleted(&self) -> bool {
        self.thread
            .as_ref()
            .and_then(|thread| thread.get("deletedAt"))
            .is_some_and(|value| !value.is_null())
    }

    pub fn run(&self, id: &RunId) -> Option<&Value> {
        self.runs
            .iter()
            .find(|run| record_id(run) == Some(id.as_str()))
    }

    pub fn message(&self, id: &MessageId) -> Option<&Value> {
        self.messages
            .iter()
            .find(|message| record_id(message) == Some(id.as_str()))
    }

    /// The highest-`ordinal` run, which the original reaches for as the
    /// thread's latest turn.
    pub fn latest_run(&self) -> Option<&Value> {
        self.runs
            .iter()
            .max_by_key(|run| run.get("ordinal").and_then(Value::as_i64).unwrap_or(-1))
    }

    /// `hasActiveWork` (`Orchestrator.ts` line 668): a run that has not
    /// reached one of the five terminal statuses, or a pending request.
    pub fn has_active_work(&self) -> bool {
        const SETTLED: &[&str] = &[
            "completed",
            "failed",
            "cancelled",
            "interrupted",
            "rolled_back",
        ];
        self.runs
            .iter()
            .any(|run| field(run, "status").is_none_or(|status| !SETTLED.contains(&status)))
            || self
                .runtime_requests
                .iter()
                .any(|request| field(request, "status") == Some("pending"))
    }
}

/// A narrowed load, so a decider that needs the thread row alone does not read
/// a thousand turn items. Mirrors `ProjectionRecordFilter`
/// (`ProjectionStore.ts` line 395).
///
/// Only the filters a caller uses belong here. A Stage-B slice that needs
/// another one adds it with the call that wants it, and `store.rs` is the one
/// file that has to learn it.
#[derive(Clone, Default, Debug)]
pub struct StateFilter {
    pub run_ids: Option<Vec<RunId>>,
    pub run_statuses: Option<Vec<String>>,
    pub include_latest_run: bool,
    pub turn_item_run_ids: Option<Vec<Option<RunId>>>,
    pub message_ids: Option<Vec<MessageId>>,
    pub recent_message_limit: Option<usize>,
    pub runtime_request_statuses: Option<Vec<String>>,
    pub row_limit: Option<usize>,
}

impl StateFilter {
    /// Whether this filter asks for anything, which a store uses to skip
    /// building a narrowed query.
    pub fn is_unfiltered(&self) -> bool {
        self.run_ids.is_none()
            && self.run_statuses.is_none()
            && !self.include_latest_run
            && self.turn_item_run_ids.is_none()
            && self.message_ids.is_none()
            && self.recent_message_limit.is_none()
            && self.runtime_request_statuses.is_none()
            && self.row_limit.is_none()
    }
}
