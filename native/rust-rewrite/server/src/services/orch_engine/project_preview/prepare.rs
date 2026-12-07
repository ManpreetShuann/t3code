//! Project preview start preparation only; no provider work is delivered.

use rusqlite::params;
use serde_json::Value;

use super::super::{
    effect::EffectStatus,
    ids::IdAllocator,
    outbox::EffectRow,
    run_start::{ResolvedRootStart, RootStartScope},
    run_start_sqlite::prepare_and_persist_claimed_ordinary_root_start,
    start_claim_delivery_sqlite::StartDeliveryClaim,
};
use super::{PREVIEW_INSTANCE, PreviewError, PreviewSend, now, provider_template};
use crate::services::orchestration::db::Store;

const MAX_SESSION_BYTES: usize = 32 * 1024;

/// The parent checks project registration and exact intake. The existing
/// writer checks this lease again inside its immediate start transaction.
pub(super) fn prepare_claimed_start(
    db: &Store,
    send: &PreviewSend,
    lease: &EffectRow,
) -> Result<(), PreviewError> {
    let target = send.target();
    if lease.id != send.effect_id()
        || &lease.command_id != send.command_id()
        || &lease.thread_id != send.thread_id()
        || lease.request.kind.as_str() != "provider-turn.start"
        || lease.request.arguments.len() != 1
        || lease.request.arguments.get("runId").and_then(Value::as_str) != Some(target.run.as_str())
        || lease.status != EffectStatus::Running
        || lease.attempt_count == 0
        || lease.completed_at.is_some()
        || lease.last_error.is_some()
    {
        return Err(PreviewError::State);
    }
    let worker_id = lease.lease_owner.as_deref().ok_or(PreviewError::State)?;
    // Startup compares the complete ready record inside the same write
    // transaction, so a newly synthesized timestamp would not match it.
    let session: String = db
        .connection()
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_provider_sessions
             WHERE provider_session_id=?1 AND thread_id=?2
               AND provider=?3 AND provider_instance_id=?3
               AND driver='acp' AND status='ready'
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?4",
            params![
                send.provider_session.as_str(),
                send.thread_id().as_str(),
                PREVIEW_INSTANCE,
                MAX_SESSION_BYTES,
            ],
            |row| row.get(0),
        )
        .map_err(|_| PreviewError::State)?;
    let session = serde_json::from_str(&session).map_err(|_| PreviewError::State)?;
    let started_at = now();
    let loaded = provider_template(send, &started_at);
    prepare_and_persist_claimed_ordinary_root_start(
        db,
        &StartDeliveryClaim {
            effect: &lease.id,
            worker_id,
            claim_attempt_count: lease.attempt_count,
        },
        RootStartScope {
            thread: send.thread_id(),
            run: target.run,
            attempt: target.attempt,
            root_node: target.root,
            provider_thread: target.provider_thread,
            provider_session: &send.provider_session,
            checkpoint_scope: target.checkpoint_scope,
            instance: target.instance,
            driver: "acp",
            native_thread_id: send.thread_id().as_str(),
        },
        ResolvedRootStart {
            provider_session: &session,
            loaded_provider_thread: &loaded,
        },
        &started_at,
        &mut IdAllocator::random(),
    )
    .map_err(|_| PreviewError::State)?;
    Ok(())
}
