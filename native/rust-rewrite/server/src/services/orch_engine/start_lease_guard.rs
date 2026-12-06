//! Pure validation of an already decoded provider-turn.start outbox row.
//!
//! The pinned EffectOutbox request contains only a run ID. EffectWorker
//! passes that ID with the row's thread ID to ProviderTurnStartService,
//! which resolves the current starting attempt and root from the projection.

use crate::services::orch_engine::{
    effect::EffectStatus,
    errors::{Decoded, Invalid},
    ids::{EffectId, RunId, ThreadId},
    outbox::EffectRow,
};

pub struct ExpectedStartClaim<'a> {
    pub effect: &'a EffectId,
    pub thread: &'a ThreadId,
    pub run: &'a RunId,
    pub worker_id: &'a str,
    /// The exact outbox claim generation, not a run attempt ID or ordinal.
    pub claim_attempt_count: u32,
}

/// Compare a row snapshot with independently trusted claim and routing
/// metadata. This is not an atomic lease check; the original outbox has no
/// expiry field and a copied row cannot prove that a lease is still held.
/// A caller must get current ownership from the outbox, separately fence
/// the exact projected starting run attempt and ordinary root context, and
/// keep its writes under those fences. This function does no IO.
pub fn require_claimed_start(row: &EffectRow, expected: ExpectedStartClaim<'_>) -> Decoded<()> {
    if ![
        expected.effect.as_str(),
        expected.thread.as_str(),
        expected.run.as_str(),
        expected.worker_id,
    ]
    .into_iter()
    .all(entity)
        || expected.claim_attempt_count == 0
    {
        return Err(Invalid("invalid expected provider turn start claim".into()));
    }

    // Fixed-size lookups only; never clone, serialize, or walk payloads.
    if &row.id != expected.effect
        || &row.thread_id != expected.thread
        || row.request.kind.as_str() != "provider-turn.start"
        || row.request.arguments.len() != 1
        || row
            .request
            .arguments
            .get("runId")
            .and_then(serde_json::Value::as_str)
            != Some(expected.run.as_str())
    {
        return Err(Invalid("provider turn start effect does not match".into()));
    }

    if row.status != EffectStatus::Running
        || row.lease_owner.as_deref() != Some(expected.worker_id)
        || row.attempt_count != expected.claim_attempt_count
        || row.completed_at.is_some()
        || row.last_error.is_some()
    {
        return Err(Invalid("provider turn start claim does not match".into()));
    }
    Ok(())
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4_096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
