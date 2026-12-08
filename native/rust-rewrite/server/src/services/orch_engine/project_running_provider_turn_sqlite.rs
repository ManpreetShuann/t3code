//! INSERT-only projection of one normalized initial running provider turn.
//!
//! Use in the same caller transaction as the event append and roll back on
//! refusal. ProjectionStore's provider-turn.updated case writes that row,
//! not attempt/node links or runtime locks; separate adapter facts own those.

use rusqlite::{Transaction, params};
use serde_json::{Map, Value};

use crate::services::{
    orch_engine::{
        event::StoredEvent, ids::ProviderTurnId, project_preview::PREVIEW_INSTANCE,
        run_start_sqlite::RunStartTarget, start_delivery_sqlite::require_ordinary_start_delivery,
    },
    orchestration::db::{StoreError, Stored},
};

pub fn project_running_provider_turn(
    tx: &Transaction<'_>,
    target: &RunStartTarget<'_>,
    turn: &ProviderTurnId,
    native_thread_id: &str,
    events: &[StoredEvent],
) -> Stored<()> {
    project_running_turn(
        tx,
        target,
        turn,
        native_thread_id,
        events,
        RunningTurnKind::First,
    )
}

/// Private first launch only, after a peer-observed terminal and exact
/// generation-one launch+release fence in this same transaction.
pub(super) fn project_running_private_launch(
    tx: &Transaction<'_>,
    bound: &super::bound_acp_start::BoundAcpStart,
    target: &RunStartTarget<'_>,
    turn: &ProviderTurnId,
    events: &[StoredEvent],
) -> Stored<()> {
    if target.thread != bound.thread()
        || target.provider_thread != bound.provider_thread()
        || target.provider_session != bound.session()
        || target.instance != bound.instance()
        || target.driver != "acp"
        || turn.as_str() != format!("acp-text-turn:{}:1", target.attempt)
    {
        return Err(unsupported());
    }
    project_running_turn(
        tx,
        target,
        turn,
        bound.native_session(),
        events,
        RunningTurnKind::PrivateLaunch,
    )
}

/// Internal projection after the exact prepared continuation snapshot/claim
/// was rechecked by the owning writer in this same immediate transaction.
pub(super) fn project_running_generated_continuation(
    tx: &Transaction<'_>,
    target: &RunStartTarget<'_>,
    turn: &ProviderTurnId,
    events: &[StoredEvent],
) -> Stored<()> {
    let thread = target.thread.as_str();
    if target.instance.as_str() != PREVIEW_INSTANCE
        || target.driver != "acp"
        || target.provider_thread.as_str() != format!("fixture-project:provider-thread:{thread}")
        || target.provider_session.as_str() != format!("fixture-project:provider-session:{thread}")
    {
        return Err(unsupported());
    }
    project_running_turn(
        tx,
        target,
        turn,
        thread,
        events,
        RunningTurnKind::GeneratedContinuation,
    )
}

/// The second wire Running fact is only accepted on its prepared fixture
/// projection and never aliases the generated adapter's native turn ID.
pub(super) fn project_running_wire_continuation(
    tx: &Transaction<'_>,
    target: &RunStartTarget<'_>,
    turn: &ProviderTurnId,
    events: &[StoredEvent],
) -> Stored<()> {
    let thread = target.thread.as_str();
    if target.instance.as_str() != PREVIEW_INSTANCE
        || target.driver != "acp"
        || target.provider_thread.as_str()
            != format!("wire-acp:fixture-project:provider-session:{thread}")
        || target.provider_session.as_str() != format!("fixture-project:provider-session:{thread}")
        || turn.as_str() != format!("acp-text-turn:{}:2", target.attempt)
    {
        return Err(unsupported());
    }
    project_running_turn(
        tx,
        target,
        turn,
        &format!("wire-preview-native:{thread}"),
        events,
        RunningTurnKind::WireContinuation,
    )
}

/// The owner has re-proved the prepared second Start in this same writer
/// transaction. Use its actual bound native session, not the fixture alias.
pub(super) fn project_running_bound_acp_continuation(
    tx: &Transaction<'_>,
    bound: &super::bound_acp_start::BoundAcpStart,
    target: &RunStartTarget<'_>,
    turn: &ProviderTurnId,
    events: &[StoredEvent],
) -> Stored<()> {
    if target.thread != bound.thread()
        || target.provider_thread != bound.provider_thread()
        || target.provider_session != bound.session()
        || target.instance != bound.instance()
        || target.driver != "acp"
        || turn.as_str() != format!("acp-text-turn:{}:2", target.attempt)
    {
        return Err(unsupported());
    }
    project_running_turn(
        tx,
        target,
        turn,
        bound.native_session(),
        events,
        RunningTurnKind::WireContinuation,
    )
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum RunningTurnKind {
    First,
    PrivateLaunch,
    GeneratedContinuation,
    WireContinuation,
}

fn project_running_turn(
    tx: &Transaction<'_>,
    target: &RunStartTarget<'_>,
    turn: &ProviderTurnId,
    native_thread_id: &str,
    events: &[StoredEvent],
    kind: RunningTurnKind,
) -> Stored<()> {
    let ordinal = match kind {
        RunningTurnKind::First | RunningTurnKind::PrivateLaunch => 1,
        RunningTurnKind::GeneratedContinuation => 2,
        RunningTurnKind::WireContinuation => 2,
    };
    let [stored] = events else {
        return Err(unsupported());
    };
    let event = &stored.event;
    let base = &event.base;
    let thread = target.thread.as_str();
    let run = target.run.as_str();
    let attempt = target.attempt.as_str();
    let node = target.root_node.as_str();
    let provider_thread = target.provider_thread.as_str();
    let driver = target.driver;
    let turn = turn.as_str();
    if ![
        thread,
        run,
        attempt,
        node,
        provider_thread,
        target.provider_session.as_str(),
        target.instance.as_str(),
        driver,
        turn,
        native_thread_id,
        base.id.as_str(),
    ]
    .into_iter()
    .all(entity)
        || base
            .raw_event_id
            .as_ref()
            .is_some_and(|id| !entity(id.as_str()))
        || stored.command_id.is_some()
        || !(1..=9_007_199_254_740_991).contains(&stored.sequence)
        || event.kind.as_str() != "provider-turn.updated"
        || &base.thread_id != target.thread
        || base.run_id.as_ref() != Some(target.run)
        || base.node_id.as_ref() != Some(target.root_node)
        || base.driver.as_deref() != Some(driver)
        || base.provider_instance_id.as_ref() != Some(target.instance)
    {
        return Err(unsupported());
    }

    let payload = event.payload.as_object().ok_or_else(unsupported)?;
    const REQUIRED: usize = 9;
    if payload.len() != REQUIRED + usize::from(payload.contains_key("nativeThreadRef"))
        || field(payload, "id") != Some(turn)
        || field(payload, "providerThreadId") != Some(provider_thread)
        || field(payload, "nodeId") != Some(node)
        || field(payload, "runAttemptId") != Some(attempt)
        || field(payload, "status") != Some("running")
        || payload.get("ordinal").and_then(Value::as_u64) != Some(ordinal)
        || (kind == RunningTurnKind::GeneratedContinuation
            && (payload
                .get("nativeTurnRef")
                .and_then(|r| strong_ref(r, driver))
                != Some(turn)
                || payload
                    .get("nativeThreadRef")
                    .and_then(|r| strong_ref(r, driver))
                    != Some(native_thread_id)
                || base.raw_event_id.is_some()))
        || payload.get("completedAt") != Some(&Value::Null)
        || payload
            .get("nativeTurnRef")
            .is_none_or(|reference| !reference.is_null() && strong_ref(reference, driver).is_none())
        || payload
            .get("nativeThreadRef")
            .is_some_and(|reference| strong_ref(reference, driver) != Some(native_thread_id))
    {
        return Err(unsupported());
    }
    if matches!(
        kind,
        RunningTurnKind::WireContinuation | RunningTurnKind::PrivateLaunch
    ) && (payload.get("nativeTurnRef") != Some(&Value::Null)
        || payload
            .get("nativeThreadRef")
            .and_then(|reference| strong_ref(reference, driver))
            != Some(native_thread_id)
        || base.raw_event_id.is_some())
    {
        return Err(unsupported());
    }
    let start = date(field(payload, "startedAt").ok_or_else(unsupported)?)?;
    let occurred = date(base.occurred_at.as_str())?;
    if start > occurred {
        return Err(unsupported());
    }

    // Also verifies running attempt, active bound session, no adapter linkage
    // already projected, and no turn matching this thread/node/attempt.
    if kind == RunningTurnKind::First {
        require_ordinary_start_delivery(tx, target)?;
    }
    let (projected_native, root_started): (String, String) = tx
        .query_row(
            "SELECT json_extract(native.payload_json,'$.nativeThreadRef.nativeId'),nodes.started_at
             FROM orchestration_v2_projection_provider_threads AS native
             JOIN orchestration_v2_projection_nodes AS nodes ON nodes.thread_id=native.thread_id
             WHERE native.provider_thread_id=?1 AND native.thread_id=?2 AND nodes.node_id=?3
               AND typeof(nodes.started_at)='text' AND octet_length(nodes.started_at)<=64",
            params![provider_thread, thread, node],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| conflict())?;
    if projected_native != native_thread_id || date(&root_started).map_err(|_| conflict())? > start
    {
        return Err(conflict());
    }

    let started_at = canonical(start);
    let mut projected = payload.clone();
    projected.insert("startedAt".into(), Value::String(started_at.clone()));
    let projected = serde_json::to_string(&projected).map_err(|_| unsupported())?;
    if tx.execute(
        "INSERT INTO orchestration_v2_projection_provider_turns
            (provider_turn_id,thread_id,provider_thread_id,node_id,run_attempt_id,
             ordinal,status,started_at,completed_at,payload_json)
         SELECT ?1,?2,?3,?4,?5,?8,'running',?6,NULL,?7
         WHERE NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_turns
                          WHERE provider_turn_id=?1)",
        params![
            turn,
            thread,
            provider_thread,
            node,
            attempt,
            started_at,
            projected,
            ordinal,
        ],
    )? != 1
    {
        return Err(conflict());
    }
    Ok(())
}

fn field<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Value::as_str)
}

fn strong_ref<'a>(value: &'a Value, driver: &str) -> Option<&'a str> {
    let obj = value.as_object()?;
    if obj.len() != 3
        || field(obj, "driver") != Some(driver)
        || field(obj, "strength") != Some("strong")
    {
        return None;
    }
    field(obj, "nativeId").filter(|id| entity(id))
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn date(value: &str) -> Stored<jiff::Timestamp> {
    if value.len() > 64 || !value.ends_with('Z') {
        return Err(unsupported());
    }
    let parsed: jiff::Timestamp = value.parse().map_err(|_| unsupported())?;
    if canonical(parsed).parse::<jiff::Timestamp>().ok() != Some(parsed) {
        return Err(unsupported());
    }
    Ok(parsed)
}

fn canonical(value: jiff::Timestamp) -> String {
    value.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn unsupported() -> StoreError {
    StoreError("unsupported initial running provider turn projection".into())
}

fn conflict() -> StoreError {
    StoreError("initial running provider turn projection conflict".into())
}
