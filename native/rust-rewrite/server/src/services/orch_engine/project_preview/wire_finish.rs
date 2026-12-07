//! Finish the opt-in ACP wire preview using correlated observations from
//! the existing, process-bound session. Nothing launches providers or
//! executes checkpoint capture.

use serde_json::{Value, json};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

use super::super::{
    active_interrupt_ack_sqlite::acknowledge_claimed_active_interrupt,
    active_interrupt_claim_sqlite::{InterruptDeliveryClaim, require_claimed_active_interrupt},
    assistant_text_sqlite::persist_plain_assistant_text,
    command::ServerCommand,
    decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
    decider::{DecideInput, RuntimePolicy},
    effect::EffectStatus,
    ids::{IdAllocator, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_provider_turn,
        normalize_completed_root_terminal, normalize_interrupted_provider_turn,
        normalize_interrupted_root_terminal,
    },
    outbox::ClaimRequest,
    project_active_interrupt_sqlite::project_active_interrupt_request,
    provider::{AdapterEvent, ProviderAdapter, ProviderSession},
    provider_turn_sqlite::{persist_completed_provider_turn, persist_interrupted_provider_turn},
    run_completion::RootCompletionScope,
    run_completion_sqlite::{settle_ordinary_root_completion, settle_ordinary_root_interruption},
    store::CommitInput,
    store_sqlite::commit_single_thread,
    turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_acp_wire_interrupt},
};
use super::{
    FirstSendOutcome, GENERATED_TURN_TIMEOUT, PreviewError, PreviewSend, PreviewStore, now,
    stop::load_running_state, wire_start::WireActive,
};
use crate::services::orchestration::db::{StoreError, Stored};

const WORKER: &str = "generated-wire-preview-stop";

fn require_bound(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &WireActive,
) -> Result<(), PreviewError> {
    if active.owner != store.owner
        || &active.thread != send.thread_id()
        || &active.command != send.command_id()
        || store.outcome(send)? != Some(FirstSendOutcome::Pending)
    {
        return Err(PreviewError::State);
    }
    Ok(())
}

fn binding_for<'a>(send: &'a PreviewSend, active: &'a WireActive) -> TextBinding<'a> {
    let root = send.target();
    TextBinding {
        thread: send.thread_id(),
        run: root.run,
        node: root.root,
        instance: root.instance,
        driver: "acp",
        provider_thread: Some(root.provider_thread),
        provider_turn: Some(&active.provider_turn),
    }
}

fn scope<'a>(send: &'a PreviewSend, active: &'a WireActive) -> RootCompletionScope<'a> {
    let root = send.target();
    RootCompletionScope {
        thread: send.thread_id(),
        run: root.run,
        attempt: root.attempt,
        root_node: root.root,
        provider_thread: root.provider_thread,
        provider_turn: &active.provider_turn,
        checkpoint_scope: root.checkpoint_scope,
        instance: root.instance,
        driver: "acp",
    }
}

fn empty_pending() -> PendingNativeInputCounts {
    PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    }
}

fn update_scope<'a>(send: &'a PreviewSend, active: &'a WireActive) -> ProviderTurnUpdateScope<'a> {
    ProviderTurnUpdateScope {
        attempt: send.target().attempt,
        ordinal: 1,
        native_turn_id: None,
        native_thread_id: Some(active.native_session.as_str()),
        pending: empty_pending(),
    }
}

fn stamp(ids: &mut IdAllocator, at: &Timestamp) -> ProviderTurnEventStamp {
    ProviderTurnEventStamp {
        event_id: ids.next_event_id(),
        raw_event_id: None,
        occurred_at: at.clone(),
    }
}

fn completed_at(provider: &AdapterEvent, active: &WireActive) -> Result<Timestamp, PreviewError> {
    let turn = provider.field("providerTurn").ok_or(PreviewError::State)?;
    if turn["startedAt"].as_str() != Some(active.started_at.as_str()) {
        return Err(PreviewError::State);
    }
    Ok(Timestamp::new(
        turn["completedAt"].as_str().ok_or(PreviewError::State)?,
    ))
}

pub(super) async fn read_frames<const N: usize>(
    frames: &mut Receiver<AdapterEvent>,
) -> Result<[AdapterEvent; N], PreviewError> {
    tokio::time::timeout(GENERATED_TURN_TIMEOUT, async {
        let mut result = Vec::with_capacity(N);
        for index in 0..N {
            let frame = frames.recv().await.map_err(|_| PreviewError::State)?;
            let terminal = frame.kind.as_str() == "turn.terminal";
            if terminal != (index + 1 == N) || frame.str_field("status") == Some("failed") {
                return Err(PreviewError::State);
            }
            result.push(frame);
        }
        if !matches!(frames.try_recv(), Err(TryRecvError::Empty)) {
            return Err(PreviewError::State);
        }
        result.try_into().map_err(|_| PreviewError::State)
    })
    .await
    .map_err(|_| PreviewError::State)?
}

pub(super) async fn complete(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut WireActive,
) -> Result<FirstSendOutcome, PreviewError> {
    require_bound(store, send, active)?;
    let [text, provider, terminal] = read_frames(&mut active.frames).await?;
    let at = completed_at(&provider, active)?;
    let binding = binding_for(send, active);
    let root = send.target();
    let mut ids = IdAllocator::random();
    let reply = normalize_assistant_text(
        binding_for(send, active),
        root.instance,
        &text,
        ids.next_event_id(),
        None,
        at.clone(),
    )
    .map_err(|_| PreviewError::State)?;
    if reply.payload["streaming"] != false
        || reply.payload["text"]
            .as_str()
            .is_none_or(|text| text.trim().is_empty())
    {
        return Err(PreviewError::State);
    }
    let observed = normalize_completed_provider_turn(
        binding_for(send, active),
        root.instance,
        &provider,
        update_scope(send, active),
        stamp(&mut ids, &at),
    )
    .map_err(|_| PreviewError::State)?;
    if !normalize_completed_root_terminal(
        binding_for(send, active),
        root.instance,
        &terminal,
        1,
        empty_pending(),
    )
    .map_err(|_| PreviewError::State)?
    .is_empty()
    {
        return Err(PreviewError::State);
    }

    // Validate the entire suffix before committing any observation. A reply
    // is only exposed by the outcome reader after root settlement succeeds.
    persist_plain_assistant_text(&store.db, &binding, root.attempt, &[reply])
        .map_err(|_| PreviewError::State)?;
    persist_completed_provider_turn(&store.db, &binding, root.attempt, &observed)
        .map_err(|_| PreviewError::State)?;
    settle_ordinary_root_completion(
        &store.db,
        &scope(send, active),
        root.instance,
        &terminal,
        &at,
        &mut ids,
    )
    .map_err(|_| PreviewError::State)?;
    match store.outcome(send)? {
        Some(outcome @ FirstSendOutcome::Completed { .. }) => Ok(outcome),
        _ => Err(PreviewError::State),
    }
}

fn next_item(tx: &rusqlite::Transaction<'_>, thread: &str) -> Stored<u64> {
    let max: u64 = tx.query_row(
        "SELECT COALESCE(MAX(ordinal), 0) FROM (
            SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items
                WHERE thread_id=?1
            UNION ALL
            SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
        )",
        [thread],
        |row| row.get(0),
    )?;
    max.checked_add(1)
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or_else(|| StoreError("wire preview interrupt ordinal out of bounds".into()))
}

pub(super) async fn stop(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut WireActive,
) -> Result<FirstSendOutcome, PreviewError> {
    require_bound(store, send, active)?;
    // A complete suffix may already have arrived while the actor handled a
    // caller's Stop. Before writing any interrupt intent, validate that
    // suffix instead of dropping it or claiming cancellation won.
    if !active.frames.is_empty() {
        return complete(store, send, active).await;
    }
    let root = send.target();
    let session = &send.provider_session;
    let (state, ordinal) = load_running_state(&store.db, send, false)?;
    let [provider_thread] = state.provider_threads.as_slice() else {
        return Err(PreviewError::State);
    };
    let [provider_turn] = state.provider_turns.as_slice() else {
        return Err(PreviewError::State);
    };
    let input = prepare_bound_acp_wire_interrupt(
        BoundInterrupt {
            thread: send.thread_id(),
            provider_thread: root.provider_thread,
            provider_turn: &active.provider_turn,
            session_id: session,
            instance: root.instance,
            driver: "acp",
            attempt: root.attempt,
            root_node: root.root,
        },
        &active.adapter,
        InterruptRecords {
            app_thread: state.thread.as_ref().ok_or(PreviewError::State)?,
            provider_thread,
            provider_turn,
            live_session: active.session.provider_session(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    let command = ServerCommand::decode_client(&json!({
        "type": "run.interrupt",
        "commandId": format!("fixture-project:wire-stop:{}", send.command_id()),
        "threadId": send.thread_id(),
        "runId": root.run,
    }))
    .map_err(|_| PreviewError::State)?;
    let capabilities = active
        .adapter
        .capabilities()
        .await
        .map_err(|_| PreviewError::State)?;
    let at = now();
    if at.as_str() < active.started_at.as_str() {
        return Err(PreviewError::State);
    }
    let mut ids = IdAllocator::random();
    let plan = plan_active_interrupt(
        DecideInput {
            state: &state,
            command: &command,
            now: at.clone(),
            ids: &mut ids,
            policy: &RuntimePolicy::default(),
        },
        ActiveInterrupt {
            live_session_id: session.as_str(),
            supports_interrupt: capabilities["turns"]["supportsInterrupt"] == Value::Bool(true),
            next_turn_item_ordinal: ordinal,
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
            accepted_at: at,
            events: &plan.events,
            effects: &plan.effects,
            cancel_unsettled: plan.cancel_unsettled.as_ref(),
        },
        |tx, events| {
            if next_item(tx, send.thread_id().as_str())? != ordinal
                || events
                    .first()
                    .and_then(|e| e.event.payload["ordinal"].as_u64())
                    != Some(ordinal)
            {
                return Err(StoreError(
                    "wire preview interrupt item order changed".into(),
                ));
            }
            project_active_interrupt_request(tx, &binding_for(send, active), root.attempt, events)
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
                worker_id: WORKER.into(),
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
        require_claimed_active_interrupt(
            &tx,
            &claim,
            &binding_for(send, active),
            root.attempt,
            session,
        )
        .map_err(|_| PreviewError::State)?;
        tx.commit().map_err(|_| PreviewError::State)?;
    }
    // Only a confirmed cancellation returns success. Late EndTurn, lost
    // transport, and ordinary request/ACK leave the lease unacknowledged.
    tokio::time::timeout(GENERATED_TURN_TIMEOUT, active.session.interrupt_turn(input))
        .await
        .map_err(|_| PreviewError::State)?
        .map_err(|_| PreviewError::State)?;
    let [provider, terminal] = read_frames(&mut active.frames).await?;
    let at = completed_at(&provider, active)?;
    let observed = normalize_interrupted_provider_turn(
        binding_for(send, active),
        root.instance,
        &provider,
        update_scope(send, active),
        stamp(&mut ids, &at),
    )
    .map_err(|_| PreviewError::State)?;
    if !normalize_interrupted_root_terminal(
        binding_for(send, active),
        root.instance,
        &terminal,
        1,
        empty_pending(),
    )
    .map_err(|_| PreviewError::State)?
    .is_empty()
    {
        return Err(PreviewError::State);
    }

    let binding = binding_for(send, active);
    acknowledge_claimed_active_interrupt(
        &store.db,
        &claim,
        &binding,
        root.attempt,
        session,
        &now(),
    )
    .map_err(|_| PreviewError::State)?;
    persist_interrupted_provider_turn(&store.db, &binding, root.attempt, &observed)
        .map_err(|_| PreviewError::State)?;
    settle_ordinary_root_interruption(
        &store.db,
        &scope(send, active),
        root.instance,
        &terminal,
        &at,
        &mut ids,
    )
    .map_err(|_| PreviewError::State)?;
    match store.outcome(send)? {
        Some(outcome @ FirstSendOutcome::Interrupted) => Ok(outcome),
        _ => Err(PreviewError::State),
    }
}
