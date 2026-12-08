//! Settle exactly one claimed Start after durable local Running evidence.

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::Value;

use super::{
    effect::EffectStatus,
    ids::{ProviderTurnId, Timestamp},
    outbox::EffectRow,
    run_fence_sqlite::require_current_running_attempt,
    run_start_sqlite::RunStartTarget,
    start_claim_delivery_sqlite::{StartDeliveryClaim, require_current_start_claim},
};
use crate::services::orchestration::db::{Store, StoreError, Stored};

/// Checks the current claim and bound running turn again under one immediate
/// transaction. The caller must already have durably projected Running.
/// The wire ACP adapter emits Running before it sends a prompt, so a
/// Succeeded Start is not a remote acceptance receipt or restart proof.
/// This does not publish or notify.
pub fn acknowledge_claimed_start(
    store: &Store,
    scope: &RunStartTarget<'_>,
    lease: &EffectRow,
    provider_turn: &ProviderTurnId,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    acknowledge_claimed_start_in(&tx, scope, lease, provider_turn, acknowledged_at)?;
    tx.commit()?;
    Ok(())
}

/// Exact disposition usable within a transaction that appends the observed
/// Running fact and its matching projection before acknowledging the lease.
pub(super) fn acknowledge_claimed_start_in(
    tx: &Transaction<'_>,
    scope: &RunStartTarget<'_>,
    lease: &EffectRow,
    provider_turn: &ProviderTurnId,
    acknowledged_at: &Timestamp,
) -> Stored<()> {
    let owner = lease.lease_owner.as_deref().ok_or_else(conflict)?;
    if &lease.thread_id != scope.thread
        || lease.status != EffectStatus::Running
        || lease.request.kind.as_str() != "provider-turn.start"
        || lease.request.arguments.len() != 1
        || lease.request.arguments.get("runId").and_then(Value::as_str) != Some(scope.run.as_str())
        || lease.completed_at.is_some()
        || lease.last_error.is_some()
        || ![
            lease.command_id.as_str(),
            provider_turn.as_str(),
            scope.root_node.as_str(),
            scope.provider_thread.as_str(),
            scope.provider_session.as_str(),
            scope.instance.as_str(),
            scope.driver,
        ]
        .into_iter()
        .all(entity)
    {
        return Err(conflict());
    }
    let submitted = canonical_time(acknowledged_at).ok_or_else(conflict)?;
    let claimed = canonical_time(&lease.updated_at).ok_or_else(conflict)?;
    if submitted < claimed {
        return Err(conflict());
    }

    let claim = StartDeliveryClaim {
        effect: &lease.id,
        worker_id: owner,
        claim_attempt_count: lease.attempt_count,
    };
    require_current_start_claim(tx, &claim, scope)?;
    require_current_running_attempt(tx, scope.thread, scope.run, scope.attempt)?;
    let applied = tx.execute(
        "UPDATE orchestration_v2_effect_outbox
         SET status='succeeded',lease_owner=NULL,lease_expires_at=NULL,
             updated_at=?1,completed_at=?1,last_error=NULL
         WHERE effect_id=?2 AND thread_id=?3 AND command_id=?4
           AND effect_type='provider-turn.start' AND status='running'
           AND lease_owner=?5 AND attempt_count=?6 AND updated_at=?7
           AND lease_expires_at IS NULL AND completed_at IS NULL AND last_error IS NULL
           AND EXISTS (
             SELECT 1 FROM orchestration_v2_projection_provider_turns AS turn
             JOIN orchestration_v2_projection_provider_threads AS target
               ON target.thread_id=turn.thread_id AND target.provider_thread_id=turn.provider_thread_id
             JOIN orchestration_v2_projection_provider_sessions AS session
               ON session.thread_id=target.thread_id AND session.provider_session_id=target.provider_session_id
             WHERE turn.provider_turn_id=?8 AND turn.thread_id=?3 AND turn.provider_thread_id=?9
               AND turn.node_id=?10 AND turn.run_attempt_id=?11 AND turn.status='running'
               AND turn.started_at IS NOT NULL AND turn.completed_at IS NULL
               AND target.status='active' AND target.provider_session_id=?12
               AND target.provider_instance_id=?13 AND target.driver=?14
               AND session.provider_instance_id=?13 AND session.driver=?14
               AND session.status='ready'
           )",
        params![
            acknowledged_at.as_str(),
            lease.id.as_str(),
            scope.thread.as_str(),
            lease.command_id.as_str(),
            owner,
            lease.attempt_count,
            lease.updated_at.as_str(),
            provider_turn.as_str(),
            scope.provider_thread.as_str(),
            scope.root_node.as_str(),
            scope.attempt.as_str(),
            scope.provider_session.as_str(),
            scope.instance.as_str(),
            scope.driver,
        ],
    )?;
    if applied != 1 {
        return Err(conflict());
    }
    Ok(())
}

fn canonical_time(value: &Timestamp) -> Option<jiff::Timestamp> {
    let at = value.as_str();
    if at.len() != 24 || !at.ends_with('Z') {
        return None;
    }
    let instant = at.parse::<jiff::Timestamp>().ok()?;
    (instant.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() == at).then_some(instant)
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4_096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn conflict() -> StoreError {
    StoreError("active start acknowledgement fence conflict".into())
}
