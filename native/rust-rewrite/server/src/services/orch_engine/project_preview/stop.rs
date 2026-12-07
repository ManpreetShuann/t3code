//! Deliver Stop to the exact generated turn, then settle its separate result.

use rusqlite::params;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::TryRecvError;

use super::super::{
    active_interrupt_ack_sqlite::{
        acknowledge_claimed_active_interrupt, acknowledge_claimed_generated_second_interrupt,
    },
    active_interrupt_claim_sqlite::{
        InterruptDeliveryClaim, require_claimed_active_interrupt,
        require_claimed_generated_second_interrupt,
    },
    command::ServerCommand,
    continuation_start_snapshot_sqlite::ContinuationStartScope,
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
    run_completion_sqlite::{
        settle_generated_second_root_interruption, settle_ordinary_root_interruption,
    },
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
    let (state, _) = load_running_state(&store.db, send, false)?;
    stop_with_state(store, send, active, state, 2, None).await
}

pub(super) async fn stop_with_state(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut ActivePreviewTurn,
    state: ThreadState,
    next_turn_item_ordinal: u64,
    continuation: Option<&ContinuationStartScope<'_>>,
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
    let [provider_thread] = state.provider_threads.as_slice() else {
        return Err(PreviewError::State);
    };
    let ordinal = if continuation.is_some() { 2 } else { 1 };
    let provider_turn = if continuation.is_some() {
        state
            .provider_turns
            .iter()
            .find(|row| row["id"].as_str() == Some(turn.as_str()) && row["ordinal"] == ordinal)
            .ok_or(PreviewError::State)?
    } else {
        let [provider_turn] = state.provider_turns.as_slice() else {
            return Err(PreviewError::State);
        };
        provider_turn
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
            next_turn_item_ordinal,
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
        |tx, events| {
            if continuation.is_some() {
                let next = projected_next_item(tx, send.thread_id().as_str())?;
                let (started, occupied): (bool, bool) = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM orchestration_v2_effect_outbox e
                        JOIN orchestration_v2_projection_runs r ON r.run_id=?4 AND r.thread_id=e.thread_id
                        JOIN orchestration_v2_projection_provider_turns t
                          ON t.provider_turn_id=?5 AND t.thread_id=e.thread_id AND t.run_attempt_id=?6
                        WHERE e.effect_id=?1 AND e.command_id=?2 AND e.thread_id=?3
                          AND e.effect_type='provider-turn.start' AND e.status='succeeded'
                          AND e.attempt_count=1 AND e.completed_at IS NOT NULL
                          AND e.lease_owner IS NULL AND e.lease_expires_at IS NULL AND e.last_error IS NULL
                          AND r.ordinal=2 AND r.status='running' AND t.ordinal=2 AND t.status='running'
                          AND e.payload_json=?7
                    ), EXISTS(
                        SELECT 1 FROM orchestration_v2_effect_outbox
                        WHERE effect_id=?8 OR command_id=?9
                    )",
                    params![
                        send.effect_id().as_str(),
                        send.command_id().as_str(),
                        send.thread_id().as_str(),
                        target.run.as_str(),
                        turn.as_str(),
                        target.attempt.as_str(),
                        json!({"type":"provider-turn.start","runId":target.run.as_str()}).to_string(),
                        pending.id.as_str(),
                        command.command_id().as_str(),
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if !started || occupied || next != next_turn_item_ordinal
                    || events
                        .first()
                        .and_then(|row| row.event.payload["ordinal"].as_u64())
                        != Some(next)
                {
                    return Err(crate::services::orchestration::db::StoreError(
                        "generated Stop item order changed".into(),
                    ));
                }
            }
            project_active_interrupt_request(tx, &binding(), target.attempt, events)
        },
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
        let require = if continuation.is_some() {
            require_claimed_generated_second_interrupt
        } else {
            require_claimed_active_interrupt
        };
        require(&tx, &claim, &binding(), target.attempt, session)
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
    let acknowledge = if continuation.is_some() {
        acknowledge_claimed_generated_second_interrupt
    } else {
        acknowledge_claimed_active_interrupt
    };
    acknowledge(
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
    let observe = if continuation.is_some() {
        frames::continuation_interrupted
    } else {
        frames::interrupted
    };
    let (provider_update, terminal) = observe(send, &active.started_at, &observed_at)?;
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
            ordinal,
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
    if !normalize_interrupted_root_terminal(
        binding(),
        target.instance,
        &terminal,
        ordinal,
        counts(),
    )
    .map_err(|_| PreviewError::State)?
    .is_empty()
    {
        return Err(PreviewError::State);
    }
    persist_interrupted_provider_turn(&store.db, &binding(), target.attempt, &observation)
        .map_err(|_| PreviewError::State)?;
    let scope = RootCompletionScope {
        thread: send.thread_id(),
        run: target.run,
        attempt: target.attempt,
        root_node: target.root,
        provider_thread: target.provider_thread,
        provider_turn: &turn,
        checkpoint_scope: target.checkpoint_scope,
        instance: target.instance,
        driver: "acp",
    };
    match continuation {
        Some(continuation) => settle_generated_second_root_interruption(
            &store.db,
            continuation,
            &scope,
            target.instance,
            &terminal,
            &observed_at,
            &mut ids,
        ),
        None => settle_ordinary_root_interruption(
            &store.db,
            &scope,
            target.instance,
            &terminal,
            &observed_at,
            &mut ids,
        ),
    }
    .map_err(|_| PreviewError::State)?;
    Ok(())
}

pub(super) fn load_running_state(
    db: &Store,
    send: &PreviewSend,
    second: bool,
) -> Result<(ThreadState, u64), PreviewError> {
    const MAX_GENERATED_HISTORY: usize = 64;
    let cap = if second {
        MAX_GENERATED_HISTORY
    } else {
        STARTED_EVENTS
    };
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
            params![thread, MAX_SETUP_RECORD_BYTES, cap + 1],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| PreviewError::State)?;
    if count != safe
        || if second {
            count <= STARTED_EVENTS || count > cap
        } else {
            count != cap
        }
    {
        return Err(PreviewError::State);
    }
    let events = EventStore::new(db)
        .read_agent_events(&ReadQuery {
            thread_id: Some(thread.to_owned()),
            limit: Some((cap + 1) as i64),
            ..ReadQuery::default()
        })
        .map_err(|_| PreviewError::State)?
        .into_iter()
        .map(decode_stored_event)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| PreviewError::State)?;
    if events.len() != count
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
    let next = if second {
        projected_next_item(&tx, thread).map_err(|_| PreviewError::State)?
    } else {
        2
    };
    tx.commit().map_err(|_| PreviewError::State)?;
    Ok((state, next))
}

fn projected_next_item(
    tx: &rusqlite::Transaction<'_>,
    thread: &str,
) -> crate::services::orchestration::db::Stored<u64> {
    let max: u64 = tx.query_row(
        "SELECT MAX(ordinal) FROM (
             SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
             UNION ALL
             SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
         )",
        [thread],
        |row| row.get(0),
    )?;
    max.checked_add(1)
        .filter(|next| (1..=9_007_199_254_740_991).contains(next))
        .ok_or_else(|| {
            crate::services::orchestration::db::StoreError(
                "generated Stop item ordinal out of bounds".into(),
            )
        })
}
