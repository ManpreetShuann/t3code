//! Settle a generated turn only after its exact in-process frame sequence.

use tokio::sync::broadcast::error::TryRecvError;

use super::super::{
    assistant_text_sqlite::persist_plain_assistant_text,
    continuation_start_snapshot_sqlite::ContinuationStartScope,
    ids::{IdAllocator, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_provider_turn,
        normalize_completed_root_terminal,
    },
    provider_turn_sqlite::persist_completed_provider_turn,
    run_completion::RootCompletionScope,
    run_completion_sqlite::{
        settle_generated_second_root_completion, settle_ordinary_root_completion,
    },
};
use super::{
    ActivePreviewTurn, PreviewError, PreviewFinish, PreviewSend, PreviewStore, frames, now,
    provider_turn_id,
};

pub(super) fn complete(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut ActivePreviewTurn,
) -> Result<(), PreviewError> {
    let expected = frames::script(send, PreviewFinish::Complete, &active.started_at)?;
    let [_, reply, completed, settled] = expected.as_slice() else {
        return Err(PreviewError::State);
    };
    complete_inner(
        store,
        send,
        active,
        [reply.clone(), completed.clone(), settled.clone()],
        None,
    )
}

pub(super) fn complete_continuation(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut ActivePreviewTurn,
    continuation: &ContinuationStartScope<'_>,
) -> Result<(), PreviewError> {
    let expected = frames::continuation_completion(send, &active.started_at, &now())?;
    complete_inner(store, send, active, expected, Some(continuation))
}

fn complete_inner(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut ActivePreviewTurn,
    [reply, completed, settled]: [super::super::provider::AdapterEvent; 3],
    continuation: Option<&ContinuationStartScope<'_>>,
) -> Result<(), PreviewError> {
    let ordinal = if continuation.is_some() { 2 } else { 1 };
    // Starting the turn published only Running, which delivery consumed.
    // Emit the exact terminal suffix on that same fake session now that
    // completion was selected. Reject extra, missing, or out-of-order frames
    // before mutating any rows.
    if !matches!(active.frames.try_recv(), Err(TryRecvError::Empty)) {
        return Err(PreviewError::State);
    }
    active
        .feed
        .emit_terminal(vec![reply.clone(), completed.clone(), settled.clone()])
        .map_err(|_| PreviewError::State)?;
    let text = active.frames.try_recv().map_err(|_| PreviewError::State)?;
    let provider = active.frames.try_recv().map_err(|_| PreviewError::State)?;
    let terminal = active.frames.try_recv().map_err(|_| PreviewError::State)?;
    if text != reply
        || provider != completed
        || terminal != settled
        || !matches!(active.frames.try_recv(), Err(TryRecvError::Empty))
    {
        return Err(PreviewError::State);
    }

    let completed_at = Timestamp::new(
        provider
            .field("providerTurn")
            .and_then(|record| record.get("completedAt"))
            .and_then(|field| field.as_str())
            .ok_or(PreviewError::State)?,
    );
    let root = send.target();
    let turn = provider_turn_id(send);
    let binding = || TextBinding {
        thread: send.thread_id(),
        run: root.run,
        node: root.root,
        driver: "acp",
        instance: root.instance,
        provider_thread: Some(root.provider_thread),
        provider_turn: Some(&turn),
    };
    let empty_pending = || PendingNativeInputCounts {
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
        completed_at.clone(),
    )
    .map_err(|_| PreviewError::State)?;
    let completion = normalize_completed_provider_turn(
        binding(),
        root.instance,
        &provider,
        ProviderTurnUpdateScope {
            attempt: root.attempt,
            ordinal,
            native_turn_id: Some(turn.as_str()),
            native_thread_id: Some(send.thread_id().as_str()),
            pending: empty_pending(),
        },
        ProviderTurnEventStamp {
            event_id: ids.next_event_id(),
            raw_event_id: None,
            occurred_at: completed_at.clone(),
        },
    )
    .map_err(|_| PreviewError::State)?;
    if !normalize_completed_root_terminal(
        binding(),
        root.instance,
        &terminal,
        ordinal,
        empty_pending(),
    )
    .map_err(|_| PreviewError::State)?
    .is_empty()
    {
        return Err(PreviewError::State);
    }

    // Each existing writer rechecks the authoritative attempt/projection.
    // Terminal completion is separate from provider ingestion: partial work
    // can never be reported as Completed if a later writer refuses.
    persist_plain_assistant_text(&store.db, &binding(), root.attempt, &[reply])
        .map_err(|_| PreviewError::State)?;
    persist_completed_provider_turn(&store.db, &binding(), root.attempt, &completion)
        .map_err(|_| PreviewError::State)?;
    let scope = RootCompletionScope {
        thread: send.thread_id(),
        run: root.run,
        attempt: root.attempt,
        root_node: root.root,
        provider_thread: root.provider_thread,
        provider_turn: &turn,
        checkpoint_scope: root.checkpoint_scope,
        instance: root.instance,
        driver: "acp",
    };
    match continuation {
        Some(continuation) => settle_generated_second_root_completion(
            &store.db,
            continuation,
            &scope,
            root.instance,
            &terminal,
            &completed_at,
            &mut ids,
        ),
        None => settle_ordinary_root_completion(
            &store.db,
            &scope,
            root.instance,
            &terminal,
            &completed_at,
            &mut ids,
        ),
    }
    .map_err(|_| PreviewError::State)?;
    Ok(())
}
