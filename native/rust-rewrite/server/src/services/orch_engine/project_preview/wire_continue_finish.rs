//! Bounded preview natural settlement on the exact retained second ACP session.
//! No handler enables a second prompt, and no live provider is reachable.

use super::super::{
    continuation_outcome_sqlite::read_wire_second_send_outcome,
    continuation_sqlite::ContinuationRequest,
    ids::{IdAllocator, ProjectId, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_root_terminal,
        normalize_completed_wire_continuation,
    },
    provider::ProviderSession,
    run_completion::RootCompletionScope,
    run_completion_sqlite::{WireCompletionFacts, settle_wire_second_root_completion},
};
use super::{
    FirstSendOutcome, PreviewError, PreviewSend, PreviewStore, continuation, model, now,
    wire_finish::read_frames, wire_start::WireActive,
};

pub(super) fn outcome(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
) -> Result<Option<FirstSendOutcome>, PreviewError> {
    if !prior.wire()
        || !next.wire()
        || prior.project != next.project
        || prior.thread_id() != next.thread_id()
        || prior.command_id() == next.command_id()
        || prior.provider_session != next.provider_session
        || prior.target().provider_thread != next.target().provider_thread
    {
        return Err(PreviewError::Invalid);
    }
    let project = ProjectId::new(next.project.to_string());
    read_wire_second_send_outcome(
        &store.db,
        &next.command,
        &ContinuationRequest {
            project: &project,
            thread: next.thread_id(),
            message: &next.message,
            target: next.target(),
            prior_run: prior.target().run,
            prior_ordinal: 1,
            model: &model(),
            accepted_at: &now(),
        },
    )
    .map_err(|_| PreviewError::State)
}

pub(super) async fn complete_next(
    store: &PreviewStore,
    prior: &PreviewSend,
    next: &PreviewSend,
    active: &mut WireActive,
) -> Result<FirstSendOutcome, PreviewError> {
    let root = next.target();
    if store.owner != active.owner
        || next.thread_id() != &active.thread
        || next.command_id() != &active.command
        || active.native_session != next.wire_native_session_id()
        || active.provider_turn.as_str() != format!("acp-text-turn:{}:2", root.attempt)
        || active.session.provider_session()["id"] != next.provider_session.as_str()
        || outcome(store, prior, next)? != Some(FirstSendOutcome::Pending)
    {
        return Err(PreviewError::State);
    }

    let [text, provider, terminal] = read_frames(&mut active.frames).await?;
    let turn = provider.field("providerTurn").ok_or(PreviewError::State)?;
    if turn["startedAt"].as_str() != Some(active.started_at.as_str()) {
        return Err(PreviewError::State);
    }
    let at = Timestamp::new(turn["completedAt"].as_str().ok_or(PreviewError::State)?);
    let binding = || TextBinding {
        thread: next.thread_id(),
        run: root.run,
        node: root.root,
        instance: root.instance,
        driver: "acp",
        provider_thread: Some(root.provider_thread),
        provider_turn: Some(&active.provider_turn),
    };
    let pending = || PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    };
    let mut ids = IdAllocator::random();
    let reply = normalize_assistant_text(
        binding(),
        root.instance,
        &text,
        ids.next_event_id(),
        None,
        at.clone(),
    )
    .map_err(|_| PreviewError::State)?;
    if reply.payload["id"] != format!("acp-text-reply:{}", active.provider_turn)
        || reply.payload["streaming"] != false
        || reply.payload["text"]
            .as_str()
            .is_none_or(|text| text.trim().is_empty())
    {
        return Err(PreviewError::State);
    }
    let completion = normalize_completed_wire_continuation(
        binding(),
        root.instance,
        &provider,
        ProviderTurnUpdateScope {
            attempt: root.attempt,
            ordinal: 2,
            native_turn_id: None,
            native_thread_id: Some(&active.native_session),
            pending: pending(),
        },
        ProviderTurnEventStamp {
            event_id: ids.next_event_id(),
            raw_event_id: None,
            occurred_at: at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    if !normalize_completed_root_terminal(binding(), root.instance, &terminal, 2, pending())
        .map_err(|_| PreviewError::State)?
        .is_empty()
    {
        return Err(PreviewError::State);
    }

    let project = ProjectId::new(next.project.to_string());
    settle_wire_second_root_completion(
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
        WireCompletionFacts {
            reply: &reply,
            provider: &completion,
            terminal: &terminal,
            completed_at: &at,
        },
        &mut ids,
    )
    .map_err(|_| PreviewError::State)?;
    store.outbox.notify_committed();
    match outcome(store, prior, next)? {
        Some(result @ FirstSendOutcome::Completed { .. }) => Ok(result),
        _ => Err(PreviewError::State),
    }
}
