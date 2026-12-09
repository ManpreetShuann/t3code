//! The effect outbox's contract: one row per queued effect, and the lease
//! protocol a worker claims it under.
//!
//! Ported from `EffectOutboxV2Shape` (`orchestration-v2/EffectOutbox.ts` line
//! 225). ORCH-OUTBOX implements this over sqlite in its own
//! `outbox_sqlite.rs`, and its worker loop lives in its own `worker.rs`;
//! neither file is shared. This file is the trait both it and every caller
//! build against, so the slice and its callers compile before either lands.
//!
//! The lease is what makes the loop safe to run twice. `claim_next` takes a
//! row by compare-and-swap on its status and lease owner, so two workers can
//! race and exactly one wins; `succeed`, `retry` and `fail` each check the
//! lease owner, so a worker that lost its lease to a restart cannot settle a
//! row another worker now holds. That is also why
//! `reconcile_after_process_loss` is driven by the row's own state rather than
//! by anything a lost process meant to do.

use super::effect::{EffectKind, EffectRequest, EffectStatus, PendingEffect};
use super::ids::{CommandId, EffectId, MessageId, ThreadId, Timestamp};
use super::store::{BoxFut, Stored};

/// `OrchestrationEffectV2`: one outbox row.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EffectRow {
    pub id: EffectId,
    pub command_id: CommandId,
    pub thread_id: ThreadId,
    pub request: EffectRequest,
    pub status: EffectStatus,
    pub attempt_count: u32,
    pub available_at: Timestamp,
    pub lease_owner: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub last_error: Option<String>,
}

/// What a restart found and did (`reconcileAfterProcessLoss`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Reconciled {
    /// The replay-safe rows put back in the queue.
    pub requeued: usize,
    /// The process-bound rows cancelled, because the process they belonged to
    /// is gone.
    pub cancelled: usize,
}

/// What a worker asks for when it claims a row.
#[derive(Clone, Default, Debug)]
pub struct ClaimRequest {
    pub worker_id: String,
    /// A restart continuation is claimed by the worker that owns the restart,
    /// so a general worker skips one.
    pub exclude_restart_continuations: bool,
    /// Title generation calls a model, so the original caps how many run at
    /// once.
    pub max_running_title_generations: Option<u32>,
    /// Only these effect types, for a worker that has handlers for no others.
    /// A skipped row still holds back later effects of its thread.
    pub only_kinds: Option<Vec<EffectKind>>,
}

pub trait Outbox: Send + Sync {
    /// Persists rows only. Workers are notified after the surrounding
    /// transaction commits, never inside it.
    fn enqueue<'a>(&'a self, effects: &'a [PendingEffect]) -> BoxFut<'a, Stored<()>>;

    fn get<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, Stored<Option<EffectRow>>>;

    fn list_by_command_id<'a>(&'a self, id: &'a CommandId) -> BoxFut<'a, Stored<Vec<EffectRow>>>;

    /// Whether a capture is still owed, which a rollback has to wait for.
    fn has_unsettled_checkpoint_capture<'a>(
        &'a self,
        thread: &'a ThreadId,
    ) -> BoxFut<'a, Stored<bool>>;

    /// A message's first steer effect, which records the runs queued before
    /// that message.
    fn first_steer<'a>(
        &'a self,
        thread: &'a ThreadId,
        message: &'a MessageId,
    ) -> BoxFut<'a, Stored<Option<EffectRow>>>;

    /// Cancels the thread's unsettled rows of these kinds, and answers the
    /// ids it cancelled.
    fn cancel_unsettled<'a>(
        &'a self,
        thread: &'a ThreadId,
        kinds: &'a [super::effect::EffectKind],
        reason: &'a str,
    ) -> BoxFut<'a, Stored<Vec<EffectId>>>;

    /// Wakes whatever is running those effects, so a cancelled row stops
    /// rather than finishing.
    fn signal_cancellations<'a>(&'a self, ids: &'a [EffectId]) -> BoxFut<'a, ()>;

    fn await_cancellation<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, ()>;

    fn clear_cancellation<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, ()>;

    /// Resolves once the row is neither pending nor running, and at once when
    /// there is no such row.
    fn await_settled<'a>(&'a self, id: &'a EffectId) -> BoxFut<'a, Stored<()>>;

    /// Re-enqueues the replay-safe kinds and cancels the process-bound ones,
    /// by each row's own state.
    fn reconcile_after_process_loss(&self) -> BoxFut<'_, Stored<Reconciled>>;

    /// Takes one claimable row under a lease, or nothing.
    fn claim_next<'a>(&'a self, request: &'a ClaimRequest)
    -> BoxFut<'a, Stored<Option<EffectRow>>>;

    /// When the next row becomes claimable, so a worker sleeps instead of
    /// polling.
    fn next_claimable_at<'a>(
        &'a self,
        max_running_title_generations: Option<u32>,
    ) -> BoxFut<'a, Stored<Option<Timestamp>>>;

    /// Each of these answers false when the caller no longer holds the lease.
    fn succeed<'a>(&'a self, id: &'a EffectId, worker_id: &'a str) -> BoxFut<'a, Stored<bool>>;

    fn retry<'a>(
        &'a self,
        id: &'a EffectId,
        worker_id: &'a str,
        error: &'a str,
        delay_ms: u64,
    ) -> BoxFut<'a, Stored<bool>>;

    fn fail<'a>(
        &'a self,
        id: &'a EffectId,
        worker_id: &'a str,
        error: &'a str,
    ) -> BoxFut<'a, Stored<bool>>;

    /// Drops settled rows past `SETTLED_EFFECT_RETENTION`, keeping failed ones
    /// so a deleted thread's worktree is still traceable.
    fn prune_settled(&self) -> BoxFut<'_, Stored<usize>>;
}

/// `SETTLED_EFFECT_RETENTION`: seven days.
pub const SETTLED_EFFECT_RETENTION_SECS: u64 = 7 * 24 * 60 * 60;

/// `PRUNE_BATCH_SIZE`.
pub const PRUNE_BATCH_SIZE: usize = 500;
