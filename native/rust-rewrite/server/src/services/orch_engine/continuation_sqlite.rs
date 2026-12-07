//! Dormant, transactional intake after a durably settled generated run.
//! This module does not execute work, register a caller, or change first Send.

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::{Map, Value};

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    command::ServerCommand,
    command_replay_sqlite::read_early_thread_replay,
    continuation_checkpoint_sqlite::cancel_fixture_checkpoint_in,
    continuation_plan::{ContinuationPredecessor, plan_continuation},
    continuation_proof_sqlite::{ContinuationProof, PreviewIdentity, prove_preview_continuation},
    event::StoredEvent,
    first_send::FirstSendIds,
    ids::{IdAllocator, MessageId, ProjectId, RunId, ThreadId, Timestamp},
    ordinary_text_dispatch::{OrdinaryTextDispatch, bind_ordinary_text_dispatch},
    project_first_send_prompt_sqlite::project_first_send_prompt,
    project_preview::PREVIEW_MODEL,
    store::{CommitInput, Committed},
    store_sqlite::{SqliteCommitted, commit_single_thread},
};

pub struct ContinuationRequest<'a> {
    pub project: &'a ProjectId,
    pub thread: &'a ThreadId,
    pub message: &'a MessageId,
    pub target: FirstSendIds<'a>,
    pub prior_run: &'a RunId,
    pub prior_ordinal: u64,
    pub model: &'a Map<String, Value>,
    pub accepted_at: &'a Timestamp,
}

pub fn persist_continuation(
    store: &Store,
    command: &ServerCommand,
    request: ContinuationRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    persist_continuation_with_policy(
        store,
        command,
        request,
        event_ids,
        false,
        PreviewIdentity::Generated,
    )
}

/// Opt-in no-file continuation admission. This is used only by the private
/// generated preview backend, never by the generic outbox or HTTP routes.
pub fn persist_generated_continuation(
    store: &Store,
    command: &ServerCommand,
    request: ContinuationRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    if request.prior_ordinal != 1 {
        return Err(refused());
    }
    persist_continuation_with_policy(
        store,
        command,
        request,
        event_ids,
        true,
        PreviewIdentity::Generated,
    )
}

/// Only the explicit bounded wire composer admits this lane. Durable
/// admission never opens or resumes a provider.
pub(super) fn persist_wire_preview_continuation(
    store: &Store,
    command: &ServerCommand,
    request: ContinuationRequest<'_>,
    event_ids: &mut IdAllocator,
) -> Stored<SqliteCommitted> {
    if request.prior_ordinal != 1 {
        return Err(refused());
    }
    persist_continuation_with_policy(
        store,
        command,
        request,
        event_ids,
        true,
        PreviewIdentity::Wire,
    )
}

fn persist_continuation_with_policy(
    store: &Store,
    command: &ServerCommand,
    request: ContinuationRequest<'_>,
    event_ids: &mut IdAllocator,
    cancel_checkpoint: bool,
    identity: PreviewIdentity,
) -> Stored<SqliteCommitted> {
    identity.require(
        request.project.as_str(),
        request.thread,
        request.target.instance,
        request.target.provider_thread,
    )?;
    if request.model.get("model").and_then(Value::as_str) != Some(PREVIEW_MODEL) {
        return Err(refused());
    }
    let dispatch = bind_ordinary_text_dispatch(command, request.thread, request.message)
        .map_err(|_| refused())?;
    // A competitor's receipt cannot become visible between the retry check
    // and the initial proof. A later race is handled by the write seam.
    let read = Transaction::new_unchecked(store.connection(), TransactionBehavior::Deferred)?;
    if let Some(sequence) = checked_replay_for(store, command, &dispatch, &request, identity)? {
        read.commit()?;
        return Ok(SqliteCommitted {
            result: Committed {
                committed: false,
                sequence,
                stored_events: Vec::new(),
            },
            cancelled_effect_ids: Vec::new(),
        });
    }

    let proof = read_proof(&read, &request, identity)?;
    read.commit()?;
    let plan = plan_continuation(
        &dispatch,
        request.target,
        predecessor(&proof),
        request.model,
        request.accepted_at,
        event_ids,
    )
    .map_err(|_| refused())?;

    let effects = [plan.effect];
    let mut cancelled = None;
    let mut result = commit_single_thread(
        store,
        CommitInput {
            command,
            accepted_at: request.accepted_at.clone(),
            events: &plan.events,
            effects: &effects,
            cancel_unsettled: None,
        },
        |tx, rows| {
            // The claim gate uses this write transaction's snapshot, not the
            // preplanned read. At this point no outbox row has been inserted.
            let fresh = read_proof(tx, &request, identity)?;
            if fresh.provider_thread_raw != proof.provider_thread_raw
                || fresh.item_ordinal != proof.item_ordinal
                || rows.len() != 7
            {
                return Err(refused());
            }
            // Outbox enqueue treats duplicate effect IDs as a no-op.
            // Admit only a new exact effect and an unused outbox command ID.
            let occupied: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM orchestration_v2_effect_outbox
                    WHERE effect_id=?1 OR command_id=?2
                )",
                params![effects[0].id.as_str(), command.command_id().as_str()],
                |row| row.get(0),
            )?;
            if occupied {
                return Err(refused());
            }
            if cancel_checkpoint {
                cancelled = Some(cancel_fixture_checkpoint_in(
                    tx, &request, &fresh, command, identity,
                )?);
            }
            let (root, prompt) = rows.split_at(4);
            project_continuation_root(tx, &request, &fresh, root)?;
            project_first_send_prompt(tx, request.thread, prompt)
        },
    )?;
    if !result.result.committed {
        let read = Transaction::new_unchecked(store.connection(), TransactionBehavior::Deferred)?;
        if checked_replay_for(store, command, &dispatch, &request, identity)?
            != Some(result.result.sequence)
        {
            return Err(refused());
        }
        read.commit()?;
    }
    result.cancelled_effect_ids.extend(cancelled);
    Ok(result)
}

fn read_proof(
    conn: &rusqlite::Connection,
    request: &ContinuationRequest<'_>,
    identity: PreviewIdentity,
) -> Stored<ContinuationProof> {
    let proof = prove_preview_continuation(
        conn,
        request.project.as_str(),
        request.thread,
        request.target.instance,
        request.target.provider_thread,
        identity,
    )?;
    if &proof.prior_run_id != request.prior_run || proof.prior_ordinal != request.prior_ordinal {
        return Err(refused());
    }
    Ok(proof)
}

fn predecessor(proof: &ContinuationProof) -> ContinuationPredecessor<'_> {
    ContinuationPredecessor {
        run: &proof.prior_run_id,
        ordinal: proof.prior_ordinal,
        provider: &proof.provider_thread,
        item_ordinal: proof.item_ordinal,
    }
}

// Replays after a later run starts or after reopening cannot depend on
// today's provider projection. Bind the original admitted events instead.
pub(super) fn checked_replay(
    store: &Store,
    command: &ServerCommand,
    dispatch: &OrdinaryTextDispatch<'_>,
    request: &ContinuationRequest<'_>,
) -> Stored<Option<u64>> {
    checked_replay_for(
        store,
        command,
        dispatch,
        request,
        PreviewIdentity::Generated,
    )
}

pub(super) fn checked_replay_for(
    store: &Store,
    command: &ServerCommand,
    dispatch: &OrdinaryTextDispatch<'_>,
    request: &ContinuationRequest<'_>,
    identity: PreviewIdentity,
) -> Stored<Option<u64>> {
    let Some(replay) = read_early_thread_replay(store, command).map_err(|_| refused())? else {
        return Ok(None);
    };
    let [provider, _, _, _, _, _, item] = replay.stored_events.as_slice() else {
        return Err(refused());
    };
    let next = request
        .prior_ordinal
        .checked_add(1)
        .filter(|n| *n > 1)
        .ok_or_else(refused)?;
    if provider.event.payload["lastRunOrdinal"].as_u64() != Some(next)
        || !identity.matches_recorded_binding(request.thread, &provider.event.payload)
    {
        return Err(refused());
    }
    let bound: bool = store.connection().query_row(
        "SELECT EXISTS(
             SELECT 1 FROM orchestration_v2_projection_threads AS t
             JOIN orchestration_v2_projection_runs AS r ON r.thread_id=t.thread_id
             WHERE t.thread_id=?1 AND t.project_id=?2 AND r.run_id=?3 AND r.ordinal=?4
               AND r.status IN ('completed','interrupted')
               AND r.provider_instance_id=?5 AND r.provider_thread_id=?6
         )",
        params![
            request.thread.as_str(),
            request.project.as_str(),
            request.prior_run.as_str(),
            request.prior_ordinal,
            request.target.instance.as_str(),
            request.target.provider_thread.as_str(),
        ],
        |row| row.get(0),
    )?;
    if !bound {
        return Err(refused());
    }
    // The planner preserves every provider field except last ordinal and
    // update time. Recover its immutable shape using the recorded payload.
    let mut prior_provider = provider.event.payload.clone();
    let original_time = prior_provider["createdAt"].clone();
    prior_provider["lastRunOrdinal"] = request.prior_ordinal.into();
    prior_provider["updatedAt"] = original_time;
    let mut recorded_ids = IdAllocator::seeded(
        replay
            .stored_events
            .iter()
            .map(|row| row.event.base.id.as_str()),
    );
    let expected = plan_continuation(
        dispatch,
        request.target,
        ContinuationPredecessor {
            run: request.prior_run,
            ordinal: request.prior_ordinal,
            provider: &prior_provider,
            item_ordinal: item.event.payload["ordinal"].as_u64().ok_or_else(refused)?,
        },
        request.model,
        &provider.event.base.occurred_at,
        &mut recorded_ids,
    )
    .map_err(|_| refused())?;
    if !replay
        .stored_events
        .iter()
        .map(|row| &row.event)
        .eq(expected.events.iter())
    {
        return Err(refused());
    }
    Ok(Some(replay.sequence))
}

fn project_continuation_root(
    tx: &Transaction<'_>,
    request: &ContinuationRequest<'_>,
    proof: &ContinuationProof,
    events: &[StoredEvent],
) -> Stored<()> {
    project_proved_continuation_root(
        tx,
        request,
        proof.prior_ordinal,
        &proof.provider_thread_raw,
        events,
    )
}

/// Shared projection only after a caller has re-proved the exact scoped
/// predecessor in this write transaction and generated the canonical plan.
pub(super) fn project_proved_continuation_root(
    tx: &Transaction<'_>,
    request: &ContinuationRequest<'_>,
    prior_ordinal: u64,
    provider_thread_raw: &str,
    events: &[StoredEvent],
) -> Stored<()> {
    let [provider, run, attempt, node] = events else {
        return Err(refused());
    };
    // These private helpers accept only the canonical planner's events.
    let target = request.target;
    let thread_id = request.thread.as_str();
    let instance = target.instance.as_str();
    let provider_id = target.provider_thread.as_str();
    let run_id = target.run.as_str();
    let attempt_id = target.attempt.as_str();
    let root = target.root.as_str();
    let now = request.accepted_at.as_str();
    let ordinal = prior_ordinal.checked_add(1).ok_or_else(refused)?;
    let changed = tx.execute(
        "UPDATE orchestration_v2_projection_provider_threads
         SET last_run_ordinal=?1, updated_at=?2, payload_json=?3
         WHERE provider_thread_id=?4 AND thread_id=?5 AND provider_instance_id=?6
           AND status='idle' AND last_run_ordinal=?7 AND payload_json=?8",
        params![
            ordinal,
            now,
            provider.event.payload.to_string(),
            provider_id,
            thread_id,
            instance,
            prior_ordinal,
            provider_thread_raw,
        ],
    )?;
    if changed != 1 {
        return Err(refused());
    }
    tx.execute(
        "INSERT INTO orchestration_v2_projection_runs
         (run_id,thread_id,ordinal,provider,provider_instance_id,provider_thread_id,status,requested_at,payload_json)
         VALUES (?1,?2,?3,?4,?4,?5,'starting',?6,?7)",
        params![run_id, thread_id, ordinal, instance, provider_id, now, run.event.payload.to_string()],
    )?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_run_attempts
         (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_instance_id,
          provider_thread_id,status,payload_json)
         VALUES (?1,?2,?3,1,?4,?5,?5,?6,'pending',?7)",
        params![
            attempt_id,
            thread_id,
            run_id,
            root,
            instance,
            provider_id,
            attempt.event.payload.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_nodes
         (node_id,thread_id,run_id,root_node_id,kind,status,provider_thread_id,checkpoint_scope_id,payload_json)
         VALUES (?1,?2,?3,?1,'root_turn','pending',?4,?5,?6)",
        params![root, thread_id, run_id, provider_id, target.checkpoint_scope.as_str(), node.event.payload.to_string()],
    )?;
    Ok(())
}

fn refused() -> StoreError {
    StoreError("ordinary continuation send conflict".into())
}
