//! Bounded preview second Start on the exact owned ACP session that settled the
//! first turn. This proves delivery, not second-turn settlement or resume.

use super::super::{
    continuation_sqlite::{ContinuationRequest, persist_wire_preview_continuation},
    continuation_start_project_sqlite::prepare_and_persist_claimed_wire_continuation_start,
    continuation_start_snapshot_sqlite::{
        ContinuationStartPhase, ContinuationStartScope, ContinuationStartSnapshot,
        load_wire_continuation_start_snapshot,
    },
    effect::EffectStatus,
    ids::{EventId, IdAllocator, ProjectId, ProviderTurnId, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_running_wire_continuation,
    },
    outbox::{ClaimRequest, EffectRow, Outbox},
    provider::ProviderSession,
    provider_turn_sqlite::persist_claimed_running_wire_continuation,
    start_ack_sqlite::acknowledge_claimed_start,
    turn_start::{BoundTextTurn, TextTurnRequest, prepare_bound_wire_continuation_turn},
};
use super::{
    FirstSendOutcome, GENERATED_TURN_TIMEOUT, PreviewError, PreviewSend, PreviewStore,
    continuation, model, now,
    wire_start::{WireActive, canonical_at_or_after},
};
use serde_json::json;

const WORKER: &str = "generated-project-wire-continuation-start";

pub(super) fn require_reusable(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
    active: &WireActive,
) -> Result<(), PreviewError> {
    if !prior.wire()
        || !next.wire()
        || prior.project != next.project
        || prior.thread_id() != next.thread_id()
        || prior.command_id() == next.command_id()
        || prior.provider_session != next.provider_session
        || prior.target().provider_thread != next.target().provider_thread
        || store.owner != active.owner
        || &active.thread != prior.thread_id()
        || &active.command != prior.command_id()
        || active.native_session != prior.wire_native_session_id()
        || active.provider_turn.as_str() != format!("acp-text-turn:{}:1", prior.target().attempt)
        || active.session.provider_session()["id"] != prior.provider_session.as_str()
        || !matches!(
            store.outcome(prior)?,
            Some(FirstSendOutcome::Completed { .. } | FirstSendOutcome::Interrupted)
        )
    {
        return Err(PreviewError::State);
    }
    Ok(())
}

#[cfg(test)]
pub(super) async fn start_next(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
    active: WireActive,
) -> Result<WireActive, PreviewError> {
    admit_next(store, prior, next, &active).await?;
    deliver_admitted_next(store, prior, next, active).await
}

/// Admit without consuming the held session on a rejected command.
pub(super) async fn admit_next(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
    active: &WireActive,
) -> Result<(), PreviewError> {
    require_reusable(store, prior, next, active)?;
    let completed: String = store
        .db
        .connection()
        .query_row(
            "SELECT completed_at FROM orchestration_v2_projection_runs
             WHERE run_id=?1 AND thread_id=?2 AND ordinal=1
               AND status IN ('completed','interrupted')",
            [prior.target().run.as_str(), prior.thread_id().as_str()],
            |row| row.get(0),
        )
        .map_err(|_| PreviewError::State)?;
    let accepted_at =
        tokio::time::timeout(GENERATED_TURN_TIMEOUT, canonical_at_or_after(&completed))
            .await
            .map_err(|_| PreviewError::State)??;
    let project = ProjectId::new(next.project.to_string());
    let model = model();
    let accepted = persist_wire_preview_continuation(
        &store.db,
        &next.command,
        ContinuationRequest {
            project: &project,
            thread: next.thread_id(),
            message: &next.message,
            target: next.target(),
            prior_run: prior.target().run,
            prior_ordinal: 1,
            model: &model,
            accepted_at: &accepted_at,
        },
        &mut IdAllocator::random(),
    )
    .map_err(|_| PreviewError::State)?;
    if !accepted.result.committed {
        // A receipt is not permission to redeliver a provider side effect.
        return Err(PreviewError::Conflict);
    }
    store.outbox.notify_committed();
    Ok(())
}

/// Deliver the exact once-claimed Start using the retained first handle.
pub(super) async fn deliver_admitted_next(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
    active: WireActive,
) -> Result<WireActive, PreviewError> {
    tokio::time::timeout(GENERATED_TURN_TIMEOUT, deliver(store, prior, next, active))
        .await
        .map_err(|_| PreviewError::State)?
}

async fn deliver(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
    mut active: WireActive,
) -> Result<WireActive, PreviewError> {
    require_reusable(store, prior, next, &active)?;
    if super::wire_continue_finish::outcome(store, prior, next)? != Some(FirstSendOutcome::Pending)
    {
        return Err(PreviewError::Conflict);
    }
    let project = ProjectId::new(next.project.to_string());
    let model = model();
    // A Pending projection can survive process loss. Lease only the exact
    // never-attempted Start; an earlier attempt is not safe to deliver again.
    let lease = store
        .outbox
        .claim_fresh_scoped_start(
            &ClaimRequest {
                worker_id: WORKER.to_owned(),
                exclude_restart_continuations: true,
                ..Default::default()
            },
            &next.effect_id(),
            next.command_id(),
            next.thread_id(),
            next.target().run,
        )
        .await
        .map_err(|_| PreviewError::State)?
        .ok_or(PreviewError::State)?;
    let scope = continuation::scope(prior, next, &project);
    let target = &scope.target;
    if lease.id != next.effect_id()
        || &lease.command_id != next.command_id()
        || &lease.thread_id != next.thread_id()
        || lease.status != EffectStatus::Running
        || lease.lease_owner.as_deref() != Some(WORKER)
        || lease.attempt_count != 1
        || lease.request.to_wire() != json!({"type":"provider-turn.start","runId":target.run})
    {
        return Err(PreviewError::State);
    }

    prepare_and_persist_claimed_wire_continuation_start(
        &store.db,
        &scope,
        &lease,
        &now(),
        &mut IdAllocator::random(),
    )
    .map_err(|_| PreviewError::State)?;
    let snapshot = prepared(store, &scope, &lease)?;
    if active.session.provider_session() != &snapshot.session {
        return Err(PreviewError::State);
    }
    let input = prepare_bound_wire_continuation_turn(
        BoundTextTurn {
            thread: target.thread,
            session_id: target.provider_session,
            provider_thread: target.provider_thread,
            instance: target.instance,
            driver: target.driver,
        },
        &active.adapter,
        active.session.as_ref(),
        TextTurnRequest {
            run: target.run,
            attempt: target.attempt,
            root_node: target.root_node,
            run_ordinal: 2,
            provider_turn_ordinal: 2,
            app_thread: &snapshot.app,
            provider_thread: &snapshot.provider,
            message: &snapshot.message,
            model_selection: &model,
        },
    )
    .map_err(|_| PreviewError::State)?;
    if input.provider_thread != snapshot.provider {
        return Err(PreviewError::State);
    }

    // No SQLite transaction or previous turn receiver is reused across this
    // call. The live session itself is never replaced, reopened or restored.
    let mut frames = active.session.subscribe();
    active
        .session
        .start_turn(input)
        .await
        .map_err(|_| PreviewError::State)?;
    let running = frames.recv().await.map_err(|_| PreviewError::State)?;
    let turn = ProviderTurnId::new(format!("acp-text-turn:{}:2", target.attempt));
    let started_at = running
        .field("providerTurn")
        .and_then(|v| v["startedAt"].as_str())
        .map(Timestamp::new)
        .ok_or(PreviewError::State)?;
    let fact = normalize_running_wire_continuation(
        TextBinding {
            thread: target.thread,
            run: target.run,
            node: target.root_node,
            driver: target.driver,
            instance: target.instance,
            provider_thread: Some(target.provider_thread),
            provider_turn: Some(&turn),
        },
        target.instance,
        &running,
        ProviderTurnUpdateScope {
            attempt: target.attempt,
            ordinal: 2,
            native_turn_id: None,
            native_thread_id: Some(active.native_session.as_str()),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        ProviderTurnEventStamp {
            event_id: EventId::new(format!("{turn}:started")),
            raw_event_id: None,
            occurred_at: started_at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    persist_claimed_running_wire_continuation(&store.db, &scope, &lease, &turn, &fact)
        .map_err(|_| PreviewError::State)?;
    acknowledge_claimed_start(&store.db, target, &lease, &turn, &now())
        .map_err(|_| PreviewError::State)?;
    store.outbox.clear_cancellation(&lease.id).await;
    store.outbox.notify_committed();
    active.command = next.command_id().clone();
    active.provider_turn = turn;
    active.progress_ordinal = 2;
    active.started_at = started_at;
    active.frames = frames;
    Ok(active)
}

fn prepared(
    store: &PreviewStore,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
) -> Result<ContinuationStartSnapshot, PreviewError> {
    let tx = store
        .db
        .connection()
        .unchecked_transaction()
        .map_err(|_| PreviewError::State)?;
    let snapshot = load_wire_continuation_start_snapshot(
        &store.db,
        &tx,
        scope,
        lease,
        ContinuationStartPhase::Prepared,
    )
    .map_err(|_| PreviewError::State)?;
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok(snapshot)
}
