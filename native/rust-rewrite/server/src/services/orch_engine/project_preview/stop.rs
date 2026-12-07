//! Deliver Stop to the exact generated turn, then settle its separate result.

use rusqlite::params;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::TryRecvError;

use super::super::{
    active_interrupt_ack_sqlite::acknowledge_claimed_active_interrupt,
    active_interrupt_claim_sqlite::{InterruptDeliveryClaim, require_claimed_active_interrupt},
    command::ServerCommand,
    decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
    decider::{DecideInput, RuntimePolicy},
    effect::EffectStatus,
    ids::{IdAllocator, RawEventId},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_interrupted_provider_turn, normalize_interrupted_root_terminal,
    },
    outbox::ClaimRequest,
    project_active_interrupt_sqlite::project_active_interrupt_request,
    projector,
    provider::ProviderAdapter,
    provider_turn_sqlite::persist_interrupted_provider_turn,
    run_completion::RootCompletionScope,
    run_completion_sqlite::settle_ordinary_root_interruption,
    state::ThreadState,
    store::CommitInput,
    store_read_sqlite::decode_stored_event,
    store_sqlite::commit_single_thread,
    turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_interrupt},
};
use super::{
    ActivePreviewTurn, PreviewError, PreviewSend, PreviewStore, frames, now, provider_turn_id,
};
use crate::services::orchestration::{
    db::Store,
    events::{EventStore, ReadQuery},
};

const WORKER: &str = "generated-preview-interrupt";
const STARTED_EVENTS: usize = 13;
const MAX_SETUP_RECORD_BYTES: usize = 32 * 1024;

pub(super) async fn stop(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut ActivePreviewTurn,
) -> Result<(), PreviewError> {
    // In Stop mode the fake published only the already consumed running
    // fact. Never demote a queued completion frame into an interrupt.
    if !matches!(active.frames.try_recv(), Err(TryRecvError::Empty)) {
        return Err(PreviewError::State);
    }
    let target = send.target();
    let turn = provider_turn_id(send);
    let session = &send.provider_session;
    let binding = || TextBinding {
        thread: send.thread_id(),
        run: target.run,
        node: target.root,
        driver: "acp",
        instance: target.instance,
        provider_thread: Some(target.provider_thread),
        provider_turn: Some(&turn),
    };
    let state = load_running_state(&store.db, send)?;
    let [provider_thread] = state.provider_threads.as_slice() else {
        return Err(PreviewError::State);
    };
    let [provider_turn] = state.provider_turns.as_slice() else {
        return Err(PreviewError::State);
    };
    let mut live_session = active.session.provider_session().clone();
    live_session["providerInstanceId"] = json!(active.adapter.instance_id().as_str());
    let interrupt = prepare_bound_interrupt(
        BoundInterrupt {
            thread: send.thread_id(),
            provider_thread: target.provider_thread,
            provider_turn: &turn,
            session_id: session,
            instance: target.instance,
            driver: "acp",
            attempt: target.attempt,
            root_node: target.root,
        },
        &active.adapter,
        InterruptRecords {
            app_thread: state.thread.as_ref().ok_or(PreviewError::State)?,
            provider_thread,
            provider_turn,
            live_session: &live_session,
        },
    )
    .map_err(|_| PreviewError::State)?;
    let capabilities = active
        .adapter
        .capabilities()
        .await
        .map_err(|_| PreviewError::State)?;
    let command = ServerCommand::decode_client(&json!({
        "type": "run.interrupt",
        "commandId": format!("fixture-project:stop:{}", send.command_id().as_str()),
        "threadId": send.thread_id(),
        "runId": target.run,
    }))
    .map_err(|_| PreviewError::State)?;
    let stopped_at = now();
    if stopped_at.as_str() < active.started_at.as_str() {
        return Err(PreviewError::State);
    }
    let mut ids = IdAllocator::random();
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: &command,
            now: stopped_at.clone(),
            ids: &mut ids,
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: session.as_str(),
            supports_interrupt: capabilities
                .get("turns")
                .is_some_and(|turns| turns["supportsInterrupt"] == true),
            next_turn_item_ordinal: 2,
        },
    )
    .map_err(|_| PreviewError::State)?;
    let [pending] = plan.effects.as_slice() else {
        return Err(PreviewError::State);
    };
    let committed = commit_single_thread(
        &store.db,
        CommitInput {
            command: &command,
            accepted_at: stopped_at,
            events: &plan.events,
            effects: &plan.effects,
            cancel_unsettled: plan.cancel_unsettled.as_ref(),
        },
        |tx, events| project_active_interrupt_request(tx, &binding(), target.attempt, events),
    )
    .map_err(|_| PreviewError::State)?;
    if !committed.result.committed {
        return Err(PreviewError::State);
    }
    store.outbox.notify_committed();
    let lease = store
        .outbox
        .claim_scoped_interrupt(
            &ClaimRequest {
                worker_id: WORKER.to_owned(),
                exclude_restart_continuations: true,
                ..Default::default()
            },
            &pending.id,
            command.command_id(),
            send.thread_id(),
        )
        .await
        .map_err(|_| PreviewError::State)?
        .ok_or(PreviewError::State)?;
    if lease.id != pending.id
        || &lease.command_id != command.command_id()
        || &lease.thread_id != send.thread_id()
        || lease.status != EffectStatus::Running
        || lease.lease_owner.as_deref() != Some(WORKER)
        || lease.request != pending.request
    {
        return Err(PreviewError::State);
    }
    let claim = InterruptDeliveryClaim {
        effect: &lease.id,
        worker_id: WORKER,
        claim_attempt_count: lease.attempt_count,
    };
    {
        let tx = store
            .db
            .connection()
            .unchecked_transaction()
            .map_err(|_| PreviewError::State)?;
        require_claimed_active_interrupt(&tx, &claim, &binding(), target.attempt, session)
            .map_err(|_| PreviewError::State)?;
        tx.commit().map_err(|_| PreviewError::State)?;
    }
    active
        .session
        .interrupt_turn(interrupt)
        .await
        .map_err(|_| PreviewError::State)?;
    if !matches!(active.frames.try_recv(), Err(TryRecvError::Empty)) {
        return Err(PreviewError::State);
    }
    // Acknowledge only delivery. This writer checks the same exact generation
    // and running turn inside its own transaction, after the fake call.
    let acknowledged_at = now();
    acknowledge_claimed_active_interrupt(
        &store.db,
        &claim,
        &binding(),
        target.attempt,
        session,
        &acknowledged_at,
    )
    .map_err(|_| PreviewError::State)?;
    store.outbox.notify_committed();

    // FakeSession does not emit a terminal notification from interrupt_turn.
    // Independently supply the known test observation only after acknowledgement.
    let observed_at = now();
    let (provider_update, terminal) = frames::interrupted(send, &active.started_at, &observed_at)?;
    let counts = || PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    };
    let observation = normalize_interrupted_provider_turn(
        binding(),
        target.instance,
        &provider_update,
        ProviderTurnUpdateScope {
            attempt: target.attempt,
            ordinal: 1,
            native_turn_id: Some(turn.as_str()),
            native_thread_id: Some(send.thread_id().as_str()),
            pending: counts(),
        },
        ProviderTurnEventStamp {
            event_id: ids.next_event_id(),
            raw_event_id: Some(RawEventId::new(ids.next_id())),
            occurred_at: observed_at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    if !normalize_interrupted_root_terminal(binding(), target.instance, &terminal, 1, counts())
        .map_err(|_| PreviewError::State)?
        .is_empty()
    {
        return Err(PreviewError::State);
    }
    persist_interrupted_provider_turn(&store.db, &binding(), target.attempt, &observation)
        .map_err(|_| PreviewError::State)?;
    settle_ordinary_root_interruption(
        &store.db,
        &RootCompletionScope {
            thread: send.thread_id(),
            run: target.run,
            attempt: target.attempt,
            root_node: target.root,
            provider_thread: target.provider_thread,
            provider_turn: &turn,
            checkpoint_scope: target.checkpoint_scope,
            instance: target.instance,
            driver: "acp",
        },
        target.instance,
        &terminal,
        &observed_at,
        &mut ids,
    )
    .map_err(|_| PreviewError::State)?;
    Ok(())
}

fn load_running_state(db: &Store, send: &PreviewSend) -> Result<ThreadState, PreviewError> {
    let thread = send.thread_id().as_str();
    let tx = db
        .connection()
        .unchecked_transaction()
        .map_err(|_| PreviewError::State)?;
    // Exactly 7 first-Send, 5 preparation and 1 provider-running facts.
    // Bound raw rows before using EventStore (which can restore prompt anchors).
    let (count, safe): (usize, usize) = tx
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE
            WHEN application_event_version=2
                AND typeof(payload_json)='text' AND octet_length(payload_json)<=?2
                AND typeof(metadata_json)='text' AND octet_length(metadata_json)<=?2
            THEN CASE WHEN json_valid(payload_json) AND json_valid(metadata_json)
                THEN CASE WHEN json_type(payload_json,'$.promptSequence') IS NULL THEN 1 ELSE 0 END
                ELSE 0 END
            ELSE 0 END),0)
         FROM (SELECT application_event_version,payload_json,metadata_json
            FROM orchestration_events WHERE aggregate_kind='thread' AND stream_id=?1
            ORDER BY stream_version LIMIT ?3)",
            params![thread, MAX_SETUP_RECORD_BYTES, STARTED_EVENTS + 1],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| PreviewError::State)?;
    if count != STARTED_EVENTS || safe != STARTED_EVENTS {
        return Err(PreviewError::State);
    }
    let events = EventStore::new(db)
        .read_agent_events(&ReadQuery {
            thread_id: Some(thread.to_owned()),
            limit: Some((STARTED_EVENTS + 1) as i64),
            ..ReadQuery::default()
        })
        .map_err(|_| PreviewError::State)?
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| PreviewError::State)?;
    if events.len() != STARTED_EVENTS
        || events
            .iter()
            .any(|row| row.event.thread_id() != send.thread_id())
    {
        return Err(PreviewError::State);
    }
    let app: String = tx
        .query_row(
            "SELECT payload_json FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND project_id=?2 AND archived_at IS NULL AND deleted_at IS NULL
          AND typeof(payload_json)='text' AND octet_length(payload_json)<=?3",
            params![thread, send.project.to_string(), MAX_SETUP_RECORD_BYTES],
            |row| row.get(0),
        )
        .map_err(|_| PreviewError::State)?;
    let app: Value = serde_json::from_str(&app).map_err(|_| PreviewError::State)?;
    let mut state = projector::fold(events);
    state.thread = Some(app);
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok(state)
}
