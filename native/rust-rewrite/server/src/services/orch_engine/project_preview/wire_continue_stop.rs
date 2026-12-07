//! Confirm and settle a bounded preview Stop on the exact retained second ACP turn.
//! Stop never launches or resumes a provider and never targets the prior run.

use rusqlite::{Transaction, params};
use serde_json::{Value, json};

use super::super::{
    active_interrupt_claim_sqlite::{
        InterruptDeliveryClaim, require_claimed_wire_second_interrupt,
        require_succeeded_wire_second_start,
    },
    command::ServerCommand,
    decide_run::stop::{ActiveInterrupt, plan_active_interrupt},
    decider::{DecideInput, RuntimePolicy},
    effect::EffectStatus,
    ids::{IdAllocator, ProjectId, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_interrupted_provider_turn, normalize_interrupted_root_terminal,
    },
    outbox::ClaimRequest,
    project_active_interrupt_sqlite::project_active_interrupt_request,
    provider::{ProviderAdapter, ProviderSession},
    run_completion::RootCompletionScope,
    run_completion_sqlite::{WireInterruptionFacts, settle_wire_second_root_interruption},
    state::record_id,
    store::CommitInput,
    store_sqlite::commit_single_thread,
    turn_control::{BoundInterrupt, InterruptRecords, prepare_bound_acp_wire_interrupt},
};
use super::{
    FirstSendOutcome, GENERATED_TURN_TIMEOUT, PreviewError, PreviewSend, PreviewStore,
    continuation,
    stop::load_running_state,
    wire_continue_finish::{complete_next, outcome},
    wire_finish::read_frames,
    wire_start::{WireActive, canonical_at_or_after},
};
use crate::services::orchestration::db::{StoreError, Stored};

const WORKER: &str = "generated-project-wire-continuation-stop";

fn next_item(tx: &Transaction<'_>, thread: &str) -> Stored<u64> {
    let largest: u64 = tx.query_row(
        "SELECT MAX(ordinal) FROM (
            SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items
            WHERE thread_id=?1
            UNION ALL
            SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
         )",
        [thread],
        |row| row.get(0),
    )?;
    largest
        .checked_add(1)
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or_else(|| StoreError("wire continuation interrupt item order changed".into()))
}

fn no_pending() -> PendingNativeInputCounts {
    PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    }
}

pub(super) async fn stop_next(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
    active: &mut WireActive,
) -> Result<FirstSendOutcome, PreviewError> {
    let root = next.target();
    let session = &next.provider_session;
    if store.owner != active.owner
        || next.thread_id() != &active.thread
        || next.command_id() != &active.command
        || active.native_session != next.wire_native_session_id()
        || active.provider_turn.as_str() != format!("acp-text-turn:{}:2", root.attempt)
        || active.session.provider_session()["id"] != session.as_str()
        || !matches!(
            store.outcome(prior)?,
            Some(FirstSendOutcome::Completed { .. } | FirstSendOutcome::Interrupted)
        )
        || outcome(store, prior, next)? != Some(FirstSendOutcome::Pending)
    {
        return Err(PreviewError::State);
    }

    // Only hand off a natural result before accepting any Stop intent.
    // complete_next validates the entire exact suffix, including its history.
    if !active.frames.is_empty() {
        return complete_next(store, prior, next, active).await;
    }

    let (state, ordinal) = load_running_state(&store.db, next, true)?;
    let previous = prior.target();
    if state.runs.len() != 2
        || state.provider_turns.len() != 2
        || state.run(previous.run).is_none_or(|run| {
            run["ordinal"] != 1
                || !matches!(run["status"].as_str(), Some("completed" | "interrupted"))
        })
        || state.latest_run().is_none_or(|run| {
            record_id(run) != Some(root.run.as_str())
                || run["ordinal"] != 2
                || run["status"] != "running"
        })
    {
        return Err(PreviewError::State);
    }
    let [provider_thread] = state.provider_threads.as_slice() else {
        return Err(PreviewError::State);
    };
    let first_turn_id = format!("acp-text-turn:{}:1", previous.attempt);
    let native_thread = json!({
        "driver": "acp", "nativeId": active.native_session, "strength": "strong",
    });
    let mut prior_turn = None;
    let mut current_turn = None;
    for turn in &state.provider_turns {
        if turn["nativeThreadRef"] != native_thread
            || turn.get("nativeTurnRef") != Some(&Value::Null)
            || turn["providerThreadId"] != root.provider_thread.as_str()
        {
            return Err(PreviewError::State);
        }
        if turn["id"] == first_turn_id
            && turn["ordinal"] == 1
            && turn["runAttemptId"] == previous.attempt.as_str()
            && turn["nodeId"] == previous.root.as_str()
            && matches!(turn["status"].as_str(), Some("completed" | "interrupted"))
        {
            prior_turn = Some(turn);
        } else if turn["id"] == active.provider_turn.as_str()
            && turn["ordinal"] == 2
            && turn["startedAt"] == active.started_at.as_str()
        {
            current_turn = Some(turn);
        } else {
            return Err(PreviewError::State);
        }
    }
    let (Some(_), Some(provider_turn)) = (prior_turn, current_turn) else {
        return Err(PreviewError::State);
    };
    if provider_thread["nativeThreadRef"] != native_thread {
        return Err(PreviewError::State);
    }

    let input = prepare_bound_acp_wire_interrupt(
        BoundInterrupt {
            thread: next.thread_id(),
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
        "commandId": format!("fixture-project:wire-stop:{}", next.command_id()),
        "threadId": next.thread_id(),
        "runId": root.run,
    }))
    .map_err(|_| PreviewError::State)?;
    let capabilities = active
        .adapter
        .capabilities()
        .await
        .map_err(|_| PreviewError::State)?;
    let at = canonical_at_or_after(active.started_at.as_str()).await?;
    if !active.frames.is_empty() {
        return complete_next(store, prior, next, active).await;
    }
    let binding = || TextBinding {
        thread: next.thread_id(),
        run: root.run,
        node: root.root,
        instance: root.instance,
        driver: "acp",
        provider_thread: Some(root.provider_thread),
        provider_turn: Some(&active.provider_turn),
    };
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
            require_succeeded_wire_second_start(tx, &binding())?;
            let occupied: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM orchestration_v2_effect_outbox
                    WHERE effect_id=?1 OR command_id=?2
                )",
                params![pending.id.as_str(), command.command_id().as_str()],
                |row| row.get(0),
            )?;
            if occupied
                || next_item(tx, next.thread_id().as_str())? != ordinal
                || events
                    .first()
                    .and_then(|event| event.event.payload["ordinal"].as_u64())
                    != Some(ordinal)
            {
                return Err(StoreError(
                    "wire continuation interrupt item order changed".into(),
                ));
            }
            project_active_interrupt_request(tx, &binding(), root.attempt, events)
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
            next.thread_id(),
        )
        .await
        .map_err(|_| PreviewError::State)?
        .ok_or(PreviewError::State)?;
    if lease.id != pending.id
        || &lease.command_id != command.command_id()
        || &lease.thread_id != next.thread_id()
        || lease.status != EffectStatus::Running
        || lease.lease_owner.as_deref() != Some(WORKER)
        || lease.attempt_count != 1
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
        require_claimed_wire_second_interrupt(&tx, &claim, &binding(), root.attempt, session)
            .map_err(|_| PreviewError::State)?;
        tx.commit().map_err(|_| PreviewError::State)?;
    }
    // A transport ACK or late natural EndTurn cannot yield this success.
    tokio::time::timeout(GENERATED_TURN_TIMEOUT, active.session.interrupt_turn(input))
        .await
        .map_err(|_| PreviewError::State)?
        .map_err(|_| PreviewError::State)?;
    let [provider, terminal] = read_frames(&mut active.frames).await?;
    let turn = provider.field("providerTurn").ok_or(PreviewError::State)?;
    if turn["startedAt"].as_str() != Some(active.started_at.as_str()) {
        return Err(PreviewError::State);
    }
    let completed_at = Timestamp::new(turn["completedAt"].as_str().ok_or(PreviewError::State)?);
    let observed = normalize_interrupted_provider_turn(
        binding(),
        root.instance,
        &provider,
        ProviderTurnUpdateScope {
            attempt: root.attempt,
            ordinal: 2,
            native_turn_id: None,
            native_thread_id: Some(active.native_session.as_str()),
            pending: no_pending(),
        },
        ProviderTurnEventStamp {
            event_id: ids.next_event_id(),
            raw_event_id: None,
            occurred_at: completed_at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    if !normalize_interrupted_root_terminal(binding(), root.instance, &terminal, 2, no_pending())
        .map_err(|_| PreviewError::State)?
        .is_empty()
    {
        return Err(PreviewError::State);
    }
    let acknowledged_at = canonical_at_or_after(completed_at.as_str()).await?;
    let project = ProjectId::new(next.project.to_string());
    settle_wire_second_root_interruption(
        &store.db,
        &continuation::scope(prior, next, &project),
        &RootCompletionScope {
            thread: next.thread_id(),
            run: root.run,
            attempt: root.attempt,
            root_node: root.root,
            provider_thread: root.provider_thread,
            provider_turn: &active.provider_turn,
            checkpoint_scope: root.checkpoint_scope,
            instance: root.instance,
            driver: "acp",
        },
        root.instance,
        WireInterruptionFacts {
            provider: &observed,
            terminal: &terminal,
            completed_at: &completed_at,
            claim: &claim,
            acknowledged_at: &acknowledged_at,
        },
        &mut ids,
    )
    .map_err(|_| PreviewError::State)?;
    store.outbox.notify_committed();
    match outcome(store, prior, next)? {
        Some(result @ FirstSendOutcome::Interrupted) => Ok(result),
        _ => Err(PreviewError::State),
    }
}
