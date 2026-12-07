//! Passive, second-only startup for ordinary ACP preview continuation.
//! No provider, checkpoint or external effect is executed here.

use rusqlite::{Params, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

use super::{
    continuation_proof_sqlite::PreviewIdentity,
    continuation_start_snapshot_sqlite::{
        ContinuationStartPhase, ContinuationStartScope, ContinuationStartSnapshot,
        load_preview_continuation_start_snapshot,
    },
    event::{DomainEvent, EventBase, EventKind, StoredEvent},
    ids::{IdAllocator, Timestamp},
    outbox::EffectRow,
    run_fence_sqlite::{require_current_running_attempt, require_current_starting_attempt},
    store_sqlite::agent_event,
};
use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};

/// Prepare the already claimed Start exactly once. A separate snapshot fence
/// is still required immediately before each provider operation.
pub fn prepare_and_persist_claimed_continuation_start(
    store: &Store,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    prepare_preview_continuation_start(
        store,
        scope,
        lease,
        started_at,
        ids,
        PreviewIdentity::Generated,
    )
}

#[cfg(test)]
pub(super) fn prepare_and_persist_claimed_wire_continuation_start(
    store: &Store,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    prepare_preview_continuation_start(store, scope, lease, started_at, ids, PreviewIdentity::Wire)
}

fn prepare_preview_continuation_start(
    store: &Store,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
    identity: PreviewIdentity,
) -> Stored<Vec<StoredEvent>> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let target = &scope.target;
    require_current_starting_attempt(&tx, target.thread, target.run, target.attempt)?;
    let old = load_preview_continuation_start_snapshot(
        store,
        &tx,
        scope,
        lease,
        ContinuationStartPhase::Admitted,
        identity,
    )?;
    let facts = startup_facts(scope, &old, started_at, ids, identity)?;
    let records = facts.iter().map(agent_event).collect::<Vec<_>>();
    let appended = EventStore::append_in_transaction(&tx, None, &records)?;
    if appended.len() != facts.len() {
        return Err(refused());
    }
    let stored = appended
        .into_iter()
        .zip(facts)
        .map(|(row, event)| {
            let sequence = u64::try_from(row.sequence)
                .ok()
                .filter(|n| (1..=9_007_199_254_740_991).contains(n))
                .ok_or_else(refused)?;
            Ok(StoredEvent {
                sequence,
                command_id: None,
                event,
            })
        })
        .collect::<Stored<Vec<_>>>()?;
    apply(&tx, scope, &old, &stored, started_at)?;
    require_current_running_attempt(&tx, target.thread, target.run, target.attempt)?;
    load_preview_continuation_start_snapshot(
        store,
        &tx,
        scope,
        lease,
        ContinuationStartPhase::Prepared,
        identity,
    )?;
    tx.commit()?;
    Ok(stored)
}

fn startup_facts(
    scope: &ContinuationStartScope<'_>,
    old: &ContinuationStartSnapshot,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
    identity: PreviewIdentity,
) -> Stored<[DomainEvent; 5]> {
    let t = &scope.target;
    let now = utc(started_at.as_str()).ok_or_else(refused)?;
    let not_after = |record: &Value, key: &str| {
        record[key]
            .as_str()
            .and_then(utc)
            .is_some_and(|at| at <= now)
    };
    let runtime = old.app["runtimeMode"].as_str().ok_or_else(refused)?;
    let interaction = old.app["interactionMode"].as_str().ok_or_else(refused)?;
    if !matches!(
        runtime,
        "approval-required" | "auto-accept-edits" | "auto" | "full-access"
    ) || !matches!(interaction, "default" | "plan")
        || !not_after(&old.app, "updatedAt")
        || !not_after(&old.provider, "updatedAt")
        || !not_after(&old.session, "updatedAt")
        || !not_after(&old.run, "requestedAt")
        || !not_after(&old.message, "updatedAt")
        || !not_after(&old.checkpoint, "createdAt")
        || old.run.get("startedAt") != Some(&Value::Null)
    {
        return Err(refused());
    }

    let mut provider = old.provider.clone();
    provider["status"] = json!("active");
    provider["updatedAt"] = json!(started_at);
    let mut run = old.run.clone();
    run["status"] = json!("running");
    run["startedAt"] = json!(started_at);
    let mut attempt = old.attempt.clone();
    attempt["status"] = json!("running");
    attempt["nativeThreadId"] = json!(identity.native_thread(t.thread.as_str()));
    attempt["startedAt"] = json!(started_at);
    attempt["startedModes"] = json!({"runtimeMode": runtime, "interactionMode": interaction});
    let mut node = old.node.clone();
    node["status"] = json!("running");
    node["startedAt"] = json!(started_at);

    let mut fact = |tag: &str, payload: Value, provider: bool| -> Stored<DomainEvent> {
        let kind = EventKind::parse(tag).ok_or_else(refused)?;
        let mut base = EventBase::server(ids.next_event_id(), t.thread.clone(), started_at.clone());
        base.provider_instance_id = Some(t.instance.clone());
        let base = if provider {
            base.with_provider(t.driver, t.instance.clone())
        } else {
            base.with_run(t.run.clone()).with_node(t.root_node.clone())
        };
        Ok(DomainEvent::new(base, kind, payload))
    };
    Ok([
        fact("provider-session.updated", old.session.clone(), true)?,
        fact("provider-thread.updated", provider, true)?,
        fact("run.updated", run, false)?,
        fact("run-attempt.updated", attempt, false)?,
        fact("node.updated", node, false)?,
    ])
}

fn apply(
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    old: &ContinuationStartSnapshot,
    stored: &[StoredEvent],
    started_at: &Timestamp,
) -> Stored<()> {
    let [_, provider, run, attempt, node] = stored else {
        return Err(refused());
    };
    let t = &scope.target;
    let at = started_at.as_str();
    let thread = t.thread.as_str();
    let native = t.provider_thread.as_str();
    let instance = t.instance.as_str();
    let run_id = t.run.as_str();
    let attempt_id = t.attempt.as_str();
    let root = t.root_node.as_str();
    let session = t.provider_session.as_str();
    one(
        tx,
        "UPDATE orchestration_v2_projection_provider_threads
         SET status='active',updated_at=?1,payload_json=?2
         WHERE provider_thread_id=?3 AND thread_id=?4 AND provider_instance_id=?5
           AND provider_session_id=?6 AND status='idle'
           AND first_run_ordinal=1 AND last_run_ordinal=2 AND payload_json=?7",
        params![
            at,
            provider.event.payload.to_string(),
            native,
            thread,
            instance,
            session,
            old.provider_raw,
        ],
    )?;
    one(
        tx,
        "UPDATE orchestration_v2_projection_runs
         SET status='running',payload_json=?1
         WHERE run_id=?2 AND thread_id=?3 AND provider_instance_id=?4 AND provider_thread_id=?5
           AND ordinal=2 AND status='starting' AND completed_at IS NULL AND payload_json=?6",
        params![
            run.event.payload.to_string(),
            run_id,
            thread,
            instance,
            native,
            old.run_raw
        ],
    )?;
    one(
        tx,
        "UPDATE orchestration_v2_projection_run_attempts
         SET status='running',payload_json=?1
         WHERE attempt_id=?2 AND thread_id=?3 AND run_id=?4 AND root_node_id=?5
           AND provider_instance_id=?6 AND provider_thread_id=?7
           AND attempt_ordinal=1 AND status='pending' AND provider_turn_id IS NULL
           AND payload_json=?8",
        params![
            attempt.event.payload.to_string(),
            attempt_id,
            thread,
            run_id,
            root,
            instance,
            native,
            old.attempt_raw
        ],
    )?;
    one(
        tx,
        "UPDATE orchestration_v2_projection_nodes
         SET status='running',started_at=?1,payload_json=?2
         WHERE node_id=?3 AND root_node_id=?3 AND thread_id=?4 AND run_id=?5
           AND provider_thread_id=?6 AND checkpoint_scope_id=?7
           AND kind='root_turn' AND status='pending' AND parent_node_id IS NULL
           AND provider_turn_id IS NULL AND started_at IS NULL AND completed_at IS NULL
           AND payload_json=?8",
        params![
            at,
            node.event.payload.to_string(),
            root,
            thread,
            run_id,
            native,
            scope.checkpoint_scope.as_str(),
            old.node_raw
        ],
    )?;
    one(
        tx,
        "UPDATE orchestration_v2_projection_threads
         SET updated_at=?1,payload_json=json_set(payload_json,'$.updatedAt',?1)
         WHERE thread_id=?2 AND project_id=?3 AND provider_instance_id=?4
           AND active_provider_thread_id=?5 AND archived_at IS NULL AND deleted_at IS NULL
           AND payload_json=?6",
        params![
            at,
            thread,
            scope.project.as_str(),
            instance,
            native,
            old.app_raw
        ],
    )
}

fn one(tx: &Transaction<'_>, sql: &str, args: impl Params) -> Stored<()> {
    if tx.execute(sql, args)? == 1 {
        Ok(())
    } else {
        Err(refused())
    }
}

fn utc(value: &str) -> Option<jiff::Timestamp> {
    (value.len() <= 35 && value.ends_with('Z'))
        .then(|| value.parse().ok())
        .flatten()
}

fn refused() -> StoreError {
    StoreError("generated continuation startup conflict".into())
}
