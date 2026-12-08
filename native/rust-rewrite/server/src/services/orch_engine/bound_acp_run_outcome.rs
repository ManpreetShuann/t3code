//! Atomic final text for a caller-owned, already-running first ACP turn.
//! This neither subscribes nor dispatches. Its caller must own the original
//! subscription and serialize frames, Stop, and release of the live route.

use rusqlite::{Transaction, TransactionBehavior, params};
use serde_json::Value;

use crate::services::orchestration::db::{Store, StoreError, Stored};

use super::{
    assistant_text_sqlite::persist_bound_acp_assistant_text_in,
    bound_acp_assistant_item::persist_bound_acp_assistant_item_in,
    bound_acp_start::BoundAcpStart,
    completion_snapshot_sqlite::load_ordinary_completion_snapshot,
    event::StoredEvent,
    ids::{IdAllocator, Timestamp},
    ingest::{
        PendingNativeInputCounts, ProviderTurnEventStamp, ProviderTurnUpdateScope, TextBinding,
        normalize_assistant_text, normalize_completed_provider_turn,
        normalize_completed_root_terminal, normalize_running_provider_turn,
    },
    provider::{AdapterEvent, ProviderSession},
    provider_turn_sqlite::persist_completed_provider_turn_in,
    run_completion::RootCompletionScope,
    run_completion_sqlite::settle_root_completion_in,
    run_fence_sqlite::require_current_running_attempt,
    state::ThreadState,
};

/// Observations from the original route, not decoded client or peer input.
/// Progress, lag, failed/unsupported terminals and Stop are not accepted here.
pub struct BoundAcpCompletionFrames<'a> {
    pub running: &'a AdapterEvent,
    pub reply: &'a AdapterEvent,
    pub provider: &'a AdapterEvent,
    pub terminal: &'a AdapterEvent,
}

/// Settle a nonempty EndTurn reply and all root completion facts in one
/// immediate transaction. Failure leaves the previously committed Running
/// prefix intact. Returned events are in append order, only after commit.
pub fn settle_bound_acp_completion(
    store: &Store,
    start: &BoundAcpStart,
    live: &dyn ProviderSession,
    scope: &RootCompletionScope<'_>,
    frames: BoundAcpCompletionFrames<'_>,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    settle_completion_in_lane(store, start, live, scope, frames, ids, None)
}

/// Explicit new proof path; the ordinary completion/Stop surface remains final-only.
#[allow(
    dead_code,
    reason = "awaits trusted streaming producer and Stop integration"
)]
pub(super) fn settle_bound_acp_completion_with_live_assistant(
    store: &Store,
    held: &super::bound_acp_dispatch::BoundAcpRunning<'_>,
    frames: BoundAcpCompletionFrames<'_>,
    ids: &mut IdAllocator,
    witness: &super::bound_acp_live_assistant_sqlite::LiveAssistantWitness,
) -> Stored<Vec<StoredEvent>> {
    if !std::ptr::eq(held.running(), frames.running) || !witness.matches(held) {
        return Err(conflict());
    }
    settle_completion_in_lane(
        store,
        held.binding(),
        held.live(),
        &held.scope(),
        frames,
        ids,
        Some(witness),
    )
}

fn settle_completion_in_lane(
    store: &Store,
    start: &BoundAcpStart,
    live: &dyn ProviderSession,
    scope: &RootCompletionScope<'_>,
    frames: BoundAcpCompletionFrames<'_>,
    ids: &mut IdAllocator,
    witness: Option<&super::bound_acp_live_assistant_sqlite::LiveAssistantWitness>,
) -> Stored<Vec<StoredEvent>> {
    if scope.thread != start.thread()
        || scope.instance != start.instance()
        || scope.provider_thread != start.provider_thread()
        || scope.driver != "acp"
        || scope.provider_turn.as_str() != format!("acp-text-turn:{}:1", scope.attempt)
        || live.provider_session() != start.ready()
    {
        return Err(conflict());
    }

    let binding = || TextBinding {
        thread: scope.thread,
        run: scope.run,
        node: scope.root_node,
        driver: scope.driver,
        instance: scope.instance,
        provider_thread: Some(scope.provider_thread),
        provider_turn: Some(scope.provider_turn),
    };
    let pending = || PendingNativeInputCounts {
        requests: 0,
        nodes: 0,
        turn_items: 0,
    };
    let update = || ProviderTurnUpdateScope {
        attempt: scope.attempt,
        ordinal: 1,
        native_turn_id: None,
        native_thread_id: Some(start.native_session()),
        pending: pending(),
    };
    let running_row = frames.running.field("providerTurn").ok_or_else(conflict)?;
    let completed_row = frames.provider.field("providerTurn").ok_or_else(conflict)?;
    let started = running_row["startedAt"].as_str().ok_or_else(conflict)?;
    let completed = completed_row["completedAt"].as_str().ok_or_else(conflict)?;
    let at = Timestamp::new(completed);
    let mut stamp = |time: &str| ProviderTurnEventStamp {
        event_id: ids.next_event_id(),
        raw_event_id: None,
        occurred_at: Timestamp::new(time),
    };
    for event in [frames.running, frames.provider] {
        if event.str_field("threadId") != Some(scope.thread.as_str()) {
            return Err(conflict());
        }
    }
    let running = normalize_running_provider_turn(
        binding(),
        scope.instance,
        frames.running,
        update(),
        stamp(started),
    )
    .map_err(|_| conflict())?;
    let provider = normalize_completed_provider_turn(
        binding(),
        scope.instance,
        frames.provider,
        update(),
        stamp(completed),
    )
    .map_err(|_| conflict())?;
    let mut expected_terminal = running.payload.clone();
    expected_terminal["status"] = Value::String("completed".into());
    expected_terminal["completedAt"] = Value::String(completed.into());
    if provider.payload != expected_terminal
        || !normalize_completed_root_terminal(
            binding(),
            scope.instance,
            frames.terminal,
            1,
            pending(),
        )
        .map_err(|_| conflict())?
        .is_empty()
    {
        return Err(conflict());
    }
    let mut reply = normalize_assistant_text(
        binding(),
        scope.instance,
        frames.reply,
        ids.next_event_id(),
        None,
        at.clone(),
    )
    .map_err(|_| conflict())?;
    if reply.kind.as_str() != "message.updated"
        || reply.payload["id"] != format!("acp-text-reply:{}", scope.provider_turn)
        || reply.payload["streaming"] != false
        || reply.payload["createdAt"].as_str() != Some(started)
        || reply.payload["updatedAt"].as_str() != Some(completed)
        || reply.payload["text"].as_str().is_none_or(|text| {
            text.trim().is_empty() || text.len() > 64 * 1024 || text.contains('\0')
        })
    {
        return Err(conflict());
    }

    // The pinned ConversationMessage contract requires these creation
    // fields. Stamp them only after the strict plain ACP normalization has
    // rejected provider-supplied provenance and the final fact is bound.
    let fields = reply.payload.as_object_mut().ok_or_else(conflict)?;
    fields.insert("createdBy".into(), Value::from("agent"));
    fields.insert("creationSource".into(), Value::from("provider"));

    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let (mut events, item) = if let Some(witness) = witness {
        require_bound_running_with_existing_pair(&tx, start, scope, &running.payload)?;
        super::bound_acp_live_assistant_sqlite::promote_live_assistant_in(
            &tx,
            &binding(),
            witness,
            &reply,
            ids.next_event_id(),
        )?
    } else {
        require_bound_running(&tx, start, scope, &running.payload)?;
        let events = persist_bound_acp_assistant_text_in(&tx, &binding(), scope.attempt, &reply)?;
        let item = persist_bound_acp_assistant_item_in(
            &tx,
            &binding(),
            scope.attempt,
            &reply,
            ids.next_event_id(),
        )?;
        (events, item)
    };
    events.push(item.clone());
    events.push(persist_completed_provider_turn_in(
        &tx,
        &binding(),
        scope.attempt,
        &provider,
    )?);
    // This bounded loader rejects unsupported sibling rows and pending native
    // inputs; the empty counts used for normalization are not the SQL proof.
    let snapshot = load_ordinary_completion_snapshot(&tx, scope)?;
    require_bound_snapshot(&snapshot, start, &running.payload)?;
    if snapshot.messages.len() != 2
        || snapshot
            .messages
            .iter()
            .filter(|message| message["role"] == "user")
            .count()
            != 1
        || !snapshot
            .messages
            .iter()
            .any(|message| message == &reply.payload)
        || snapshot.turn_items.len() != 2
        || snapshot.turn_items[0]["type"] != "user_message"
        || snapshot.turn_items[1] != item.event.payload
    {
        return Err(conflict());
    }
    events.extend(settle_root_completion_in(
        &tx,
        &snapshot,
        scope,
        scope.instance,
        frames.terminal,
        &at,
        ids,
    )?);
    tx.commit()?;
    Ok(events)
}

pub(super) fn require_bound_running(
    tx: &Transaction<'_>,
    start: &BoundAcpStart,
    scope: &RootCompletionScope<'_>,
    running: &Value,
) -> Stored<()> {
    require_running_projection(tx, start, scope, running, false)
}

pub(super) fn require_bound_running_with_existing_pair(
    tx: &Transaction<'_>,
    start: &BoundAcpStart,
    scope: &RootCompletionScope<'_>,
    running: &Value,
) -> Stored<()> {
    // Only the dedicated pair projector may call this and it must prove
    // the sole permitted existing assistant message/item itself.
    require_running_projection(tx, start, scope, running, true)
}

fn require_running_projection(
    tx: &Transaction<'_>,
    start: &BoundAcpStart,
    scope: &RootCompletionScope<'_>,
    running: &Value,
    pair_will_be_proved: bool,
) -> Stored<()> {
    require_current_running_attempt(tx, scope.thread, scope.run, scope.attempt)?;
    let started = running["startedAt"].as_str().ok_or_else(conflict)?;
    let prior: String = tx.query_row(
        "SELECT t.payload_json
         FROM orchestration_v2_projection_provider_turns AS t
         JOIN orchestration_v2_projection_provider_session_bindings AS b
           ON b.thread_id=t.thread_id AND b.provider_session_id=?7
         JOIN orchestration_v2_projection_threads AS app
           ON app.thread_id=t.thread_id AND app.project_id=?8
          AND app.active_provider_thread_id=t.provider_thread_id
         JOIN projection_projects AS p ON p.project_id=app.project_id
          AND p.archived_at IS NULL AND p.deleted_at IS NULL
         WHERE t.provider_turn_id=?1 AND t.thread_id=?2 AND t.provider_thread_id=?3
           AND t.node_id=?4 AND t.run_attempt_id=?5 AND t.started_at=?6
           AND t.ordinal=1 AND t.status='running' AND t.completed_at IS NULL
           AND typeof(t.payload_json)='text' AND octet_length(t.payload_json)<=131072
           AND CASE WHEN json_valid(t.payload_json) THEN NOT EXISTS (
                 SELECT 1 FROM json_each(t.payload_json) GROUP BY key HAVING COUNT(*)>1
               ) ELSE 0 END
           AND (?10 OR NOT EXISTS (
               SELECT 1 FROM orchestration_v2_projection_messages AS reply
               WHERE reply.role='assistant' AND (reply.thread_id=t.thread_id OR reply.run_id=?9)
           ))
           AND NOT EXISTS (
               SELECT 1 FROM orchestration_v2_projection_provider_session_bindings AS other
               WHERE (other.thread_id=b.thread_id AND other.provider_session_id<>b.provider_session_id)
                  OR (other.provider_session_id=b.provider_session_id AND other.thread_id<>b.thread_id)
           )",
        params![
            scope.provider_turn.as_str(), scope.thread.as_str(), scope.provider_thread.as_str(),
            scope.root_node.as_str(), scope.attempt.as_str(), started, start.session().as_str(),
            start.project().as_str(),
            scope.run.as_str(), pair_will_be_proved,
        ],
        |row| row.get(0),
    ).map_err(|_| conflict())?;
    if serde_json::from_str::<Value>(&prior).map_err(|_| conflict())? != *running {
        return Err(conflict());
    }
    Ok(())
}

pub(super) fn require_bound_snapshot(
    snapshot: &ThreadState,
    start: &BoundAcpStart,
    running: &Value,
) -> Stored<()> {
    let [native] = snapshot.provider_threads.as_slice() else {
        return Err(conflict());
    };
    let [ready] = snapshot.provider_sessions.as_slice() else {
        return Err(conflict());
    };
    let [attempt] = snapshot.attempts.as_slice() else {
        return Err(conflict());
    };
    let [run] = snapshot.runs.as_slice() else {
        return Err(conflict());
    };
    let [checkpoint] = snapshot.checkpoint_scopes.as_slice() else {
        return Err(conflict());
    };
    if native["providerSessionId"].as_str() != Some(start.session().as_str())
        || native.get("nativeThreadRef") != running.get("nativeThreadRef")
        || native["firstRunOrdinal"] != 1
        || native["lastRunOrdinal"] != 1
        || attempt["nativeThreadId"].as_str() != Some(start.native_session())
        || ready != start.ready()
        || run["ordinal"] != 1
        || checkpoint["cwd"].as_str() != Some(start.cwd())
        || snapshot
            .thread
            .as_ref()
            .and_then(|app| app["projectId"].as_str())
            != Some(start.project().as_str())
    {
        return Err(conflict());
    }
    Ok(())
}

fn conflict() -> StoreError {
    StoreError("bound ACP completion does not match the running route".into())
}
