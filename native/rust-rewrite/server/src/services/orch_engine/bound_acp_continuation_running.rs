//! Record the exact second Running observation in the owned native lane.
//! The caller must observe this frame on the same serialized, held peer.
//! This never dispatches, acknowledges a remote result, or exposes a route.

use rusqlite::{Transaction, TransactionBehavior};

use super::{
    bound_acp_continuation_prepare::{
        BoundAcpContinuationPreparation, prepare_bound_acp_continuation_in,
    },
    event::StoredEvent,
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_running_bound_acp_continuation,
    },
    project_running_provider_turn_sqlite::project_running_bound_acp_continuation,
    provider::AdapterEvent,
    provider_turn_sqlite::append_running_provider_turn,
    run_start_sqlite::RunStartTarget,
};
use crate::{
    acp_provider_adapter::AcpProviderAdapter,
    services::orchestration::db::{Store, StoreError, Stored},
};

pub fn persist_bound_acp_continuation_running(
    store: &Store,
    adapter: &AcpProviderAdapter,
    input: &BoundAcpContinuationPreparation<'_>,
    running: &AdapterEvent,
    stamp: ProviderTurnEventStamp,
) -> Stored<StoredEvent> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let prepared = prepare_bound_acp_continuation_in(store, &tx, adapter, input)?;
    let (live, _turn_input, turn) = prepared.into_parts();
    let bound = input.predecessor.binding();
    let request = input.request;
    let ids = request.target;
    if !std::ptr::eq(live, input.predecessor.live()) {
        return Err(refused());
    }
    let event = normalize_running_bound_acp_continuation(
        bound,
        TextBinding {
            thread: bound.thread(),
            run: ids.run,
            node: ids.root,
            driver: "acp",
            instance: bound.instance(),
            provider_thread: Some(bound.provider_thread()),
            provider_turn: Some(&turn),
        },
        bound.instance(),
        running,
        ProviderTurnUpdateScope {
            attempt: ids.attempt,
            ordinal: 2,
            native_turn_id: None,
            native_thread_id: Some(bound.native_session()),
            pending: PendingNativeInputCounts {
                requests: 0,
                nodes: 0,
                turn_items: 0,
            },
        },
        stamp,
    )
    .map_err(|_| refused())?;
    let stored = append_running_provider_turn(&tx, &event)?;
    project_running_bound_acp_continuation(
        &tx,
        bound,
        &RunStartTarget {
            thread: bound.thread(),
            run: ids.run,
            attempt: ids.attempt,
            root_node: ids.root,
            provider_thread: bound.provider_thread(),
            provider_session: bound.session(),
            instance: bound.instance(),
            driver: "acp",
        },
        &turn,
        std::slice::from_ref(&stored),
    )?;
    tx.commit()?;
    Ok(stored)
}

fn refused() -> StoreError {
    StoreError("bound ACP second Running observation conflicts with its owner".into())
}
