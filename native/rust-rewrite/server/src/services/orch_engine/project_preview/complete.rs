//! Settle a generated first turn only after its exact in-process frame sequence.

use tokio::sync::broadcast::error::TryRecvError;

use super::super::{
    assistant_text_sqlite::persist_plain_assistant_text,
    ids::{IdAllocator, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_provider_turn,
        normalize_completed_root_terminal,
    },
    provider_turn_sqlite::persist_completed_provider_turn,
    run_completion::RootCompletionScope,
    run_completion_sqlite::settle_ordinary_root_completion,
};
use super::{
    ActivePreviewTurn, PreviewError, PreviewFinish, PreviewSend, PreviewStore, frames,
    provider_turn_id,
};

pub(super) fn complete(
    store: &PreviewStore,
    send: &PreviewSend,
    active: &mut ActivePreviewTurn,
) -> Result<(), PreviewError> {
    // FakeAdapter has already published its whole bounded script at Start.
    // Consume precisely the remaining three frames before mutating any rows.
    // Comparing them to the generated script also checks their exact times and
    // fixed text; a missing, out-of-order, lagged, or extra frame is not success.
    let text = active.frames.try_recv().map_err(|_| PreviewError::State)?;
    let provider = active.frames.try_recv().map_err(|_| PreviewError::State)?;
    let terminal = active.frames.try_recv().map_err(|_| PreviewError::State)?;
    if !matches!(active.frames.try_recv(), Err(TryRecvError::Empty)) {
        return Err(PreviewError::State);
    }
    let expected = frames::script(send, PreviewFinish::Complete, &active.started_at)?;
    match expected.as_slice() {
        [_, reply, completed, settled]
            if &text == reply && &provider == completed && &terminal == settled => {}
        _ => return Err(PreviewError::State),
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
            ordinal: 1,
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
    if !normalize_completed_root_terminal(binding(), root.instance, &terminal, 1, empty_pending())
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
    settle_ordinary_root_completion(
        &store.db,
        &RootCompletionScope {
            thread: send.thread_id(),
            run: root.run,
            attempt: root.attempt,
            root_node: root.root,
            provider_thread: root.provider_thread,
            provider_turn: &turn,
            checkpoint_scope: root.checkpoint_scope,
            instance: root.instance,
            driver: "acp",
        },
        root.instance,
        &terminal,
        &completed_at,
        &mut ids,
    )
    .map_err(|_| PreviewError::State)?;
    Ok(())
}
