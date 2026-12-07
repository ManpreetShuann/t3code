//! Exact, read-only Start snapshot for the second ACP preview turn. This
//! does not claim work, write events, open a provider, or weaken first Start.

use rusqlite::{Params, Transaction, params};
use serde_json::{Map, Value, json};
use uuid::{Uuid, Variant, Version};

use super::super::orchestration::db::{Store, StoreError, Stored};
use super::{
    command::ServerCommand,
    command_replay_sqlite::read_early_thread_replay,
    continuation_checkpoint_sqlite::CANCELLED_FIXTURE_CHECKPOINT_REASON,
    continuation_plan::{ContinuationPredecessor, plan_continuation},
    continuation_proof_sqlite::PreviewIdentity,
    effect::EffectStatus,
    first_send::FirstSendIds,
    ids::{CheckpointScopeId, IdAllocator, MessageId, ProjectId, RunId, Timestamp},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    outbox::EffectRow,
    project_preview::PREVIEW_MODEL,
    run_start_sqlite::RunStartTarget,
    start_claim_delivery_sqlite::{StartDeliveryClaim, require_current_start_claim},
};

#[cfg(test)]
use super::continuation_proof_sqlite::require_wire_turn_ref;

const MAX: i64 = 16 * 1024;
const MODES: (&str, &str) = ("approval-required", "default");

pub(super) struct ContinuationStartScope<'a> {
    pub(super) project: &'a ProjectId,
    pub(super) target: RunStartTarget<'a>,
    pub(super) prior_run: &'a RunId,
    pub(super) checkpoint_scope: &'a CheckpointScopeId,
    pub(super) message: &'a MessageId,
    pub(super) command: &'a ServerCommand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ContinuationStartPhase {
    Admitted,
    Prepared,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct ContinuationStartSnapshot {
    pub(super) app: Value,
    pub(super) provider: Value,
    pub(super) session: Value,
    pub(super) message: Value,
    pub(super) run: Value,
    pub(super) attempt: Value,
    pub(super) node: Value,
    pub(super) checkpoint: Value,
    pub(super) started_at: Option<Timestamp>,
    pub(super) capabilities: Map<String, Value>,
    pub(super) app_raw: String,
    pub(super) provider_raw: String,
    pub(super) run_raw: String,
    pub(super) attempt_raw: String,
    pub(super) node_raw: String,
    // Any intervening alteration of the prior terminal or exact receipt
    // invalidates the caller's cross-await snapshot equality check.
    predecessor_raw: [String; 5],
    receipt_sequence: u64,
}

pub(super) fn load_continuation_start_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
    phase: ContinuationStartPhase,
) -> Stored<ContinuationStartSnapshot> {
    load_preview_continuation_start_snapshot(
        store,
        tx,
        scope,
        lease,
        phase,
        PreviewIdentity::Generated,
    )
}

#[cfg(test)]
pub(super) fn load_wire_continuation_start_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
    phase: ContinuationStartPhase,
) -> Stored<ContinuationStartSnapshot> {
    load_preview_continuation_start_snapshot(store, tx, scope, lease, phase, PreviewIdentity::Wire)
}

pub(super) fn load_preview_continuation_start_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
    phase: ContinuationStartPhase,
    identity: PreviewIdentity,
) -> Stored<ContinuationStartSnapshot> {
    // Replay and projection reads must share exactly one SQLite snapshot.
    if !std::ptr::eq(store.connection(), &**tx) || tx.is_autocommit() {
        return Err(conflict());
    }
    let target = &scope.target;
    let thread = target.thread.as_str();
    let provider = target.provider_thread.as_str();
    let session = target.provider_session.as_str();
    let instance = target.instance.as_str();
    let run = target.run.as_str();
    let attempt = target.attempt.as_str();
    let node = target.root_node.as_str();
    let message = scope.message.as_str();
    let checkpoint = scope.checkpoint_scope.as_str();
    let project = scope.project.as_str();
    let command = scope.command.command_id().as_str();
    let native_thread = identity.native_thread(thread);
    identity.require(
        project,
        target.thread,
        target.instance,
        target.provider_thread,
    )?;
    let current = generated_suffix(command, "send", thread)?;
    let prior = generated_suffix(scope.prior_run.as_str(), "run", thread)?;
    if current == prior
        || target.driver != "acp"
        || session != format!("fixture-project:provider-session:{thread}")
        || run != generated("run", thread, current)
        || attempt != generated("attempt", thread, current)
        || node != generated("root", thread, current)
        || message != generated("message", thread, current)
        || checkpoint != generated("checkpoint", thread, current)
    {
        return Err(conflict());
    }

    let dispatch = bind_ordinary_text_dispatch(scope.command, target.thread, scope.message)
        .map_err(|_| conflict())?;
    if dispatch.text().len() > 512 || dispatch.source().as_str() != "web" {
        return Err(conflict());
    }
    #[cfg(test)]
    if identity == PreviewIdentity::Wire && lease.attempt_count != 1 {
        return Err(conflict());
    }
    require_lease(tx, scope, lease)?;
    let predecessor_raw = load_preview_terminal_predecessor(tx, scope, prior, identity)?;

    // Don't ask the shared replay reader to deserialize arbitrary event
    // counts or unbounded payloads. It separately checks exact receipt status,
    // thread/event scope, and the final sequence marker.
    let (event_count, safe_count): (u64, u64) = tx.query_row(
        "SELECT count(*), COALESCE(SUM(typeof(payload_json)='text'
              AND octet_length(payload_json)<=?2 AND typeof(metadata_json)='text'
              AND octet_length(metadata_json)<=?2),0)
         FROM (SELECT payload_json,metadata_json FROM orchestration_events
               WHERE command_id=?1 LIMIT 8)",
        params![command, MAX],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if (event_count, safe_count) != (7, 7) {
        return Err(conflict());
    }
    let receipt = read_early_thread_replay(store, scope.command)
        .map_err(|_| conflict())?
        .ok_or_else(conflict)?;
    let [
        provider_event,
        run_event,
        attempt_event,
        node_event,
        checkpoint_event,
        message_event,
        item_event,
    ] = receipt.stored_events.as_slice()
    else {
        return Err(conflict());
    };
    let accepted = provider_event.event.base.occurred_at.as_str();
    let accepted_time = utc(accepted)?;
    let prior_provider = &provider_event.event.payload;
    let mut predecessor_provider = prior_provider.clone();
    if !predecessor_provider.is_object() {
        return Err(conflict());
    }
    predecessor_provider["lastRunOrdinal"] = json!(1);
    predecessor_provider["updatedAt"] = object(&predecessor_raw[0])?
        .get("completedAt")
        .cloned()
        .ok_or_else(conflict)?;
    #[cfg(test)]
    if identity == PreviewIdentity::Wire
        && (accepted_time != utc(&predecessor_raw[4])?
            || accepted_time
                < utc(predecessor_provider["updatedAt"]
                    .as_str()
                    .ok_or_else(conflict)?)?)
    {
        return Err(conflict());
    }
    let item_ordinal = item_event.event.payload["ordinal"]
        .as_u64()
        .ok_or_else(conflict)?;
    let model = Map::from_iter([
        ("instanceId".into(), json!(instance)),
        ("model".into(), json!(PREVIEW_MODEL)),
    ]);
    let mut ids = IdAllocator::seeded(
        receipt
            .stored_events
            .iter()
            .map(|r| r.event.base.id.as_str()),
    );
    let expected = plan_continuation(
        &dispatch,
        FirstSendIds {
            run: target.run,
            attempt: target.attempt,
            root: target.root_node,
            provider_thread: target.provider_thread,
            checkpoint_scope: scope.checkpoint_scope,
            instance: target.instance,
        },
        ContinuationPredecessor {
            run: scope.prior_run,
            ordinal: 1,
            provider: &predecessor_provider,
            item_ordinal,
        },
        &model,
        &provider_event.event.base.occurred_at,
        &mut ids,
    )
    .map_err(|_| conflict())?;
    if !receipt
        .stored_events
        .iter()
        .map(|row| &row.event)
        .eq(expected.events.iter())
        || expected.effect.id != lease.id
        || expected.effect.request != lease.request
        || prior_provider["providerSessionId"] != session
        || prior_provider["nativeThreadRef"] != native_ref(&native_thread)
        || accepted_time != utc(lease.created_at.as_str())?
        || accepted_time != utc(lease.available_at.as_str())?
    {
        return Err(conflict());
    }

    let (provider_status, run_status, attempt_status) = match phase {
        ContinuationStartPhase::Admitted => ("idle", "starting", "pending"),
        ContinuationStartPhase::Prepared => ("active", "running", "running"),
    };
    let (app_raw, app_updated, app_created): (String, String, String) = tx.query_row(
        "SELECT payload_json, updated_at, created_at FROM orchestration_v2_projection_threads
         WHERE thread_id=?1 AND project_id=?2 AND title='Generated preview thread'
           AND default_provider=?3 AND provider_instance_id=?3 AND active_provider_thread_id=?4
           AND runtime_mode='approval-required' AND interaction_mode='default'
           AND deleted_at IS NULL AND archived_at IS NULL AND fork_run_ids_json IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
        params![thread, project, instance, provider, MAX],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let app = object(&app_raw)?;
    if app
        != json!({
            "id": thread, "projectId":project, "title":"Generated preview thread",
            "activeProviderThreadId":provider,"providerInstanceId":instance,"archivedAt":null,
            "deletedAt":null,"worktreePath":null,"forkedFrom":null,
            "runtimeMode":MODES.0,"interactionMode":MODES.1,
            "createdAt":app_created,"updatedAt":app_updated
        })
        || utc(&app_created)? > utc(&app_updated)?
    {
        return Err(conflict());
    }
    let (provider_raw, provider_updated): (String, String) = tx.query_row(
        "SELECT payload_json, updated_at FROM orchestration_v2_projection_provider_threads
         WHERE provider_thread_id=?1 AND thread_id=?2 AND provider_session_id=?3
           AND provider=?4 AND provider_instance_id=?4 AND driver='acp' AND owner_node_id IS NULL
           AND status=?5 AND first_run_ordinal=1 AND last_run_ordinal=2
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![provider, thread, session, instance, provider_status, MAX],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (session_raw, session_updated): (String, String) = tx.query_row(
        "SELECT payload_json, updated_at FROM orchestration_v2_projection_provider_sessions
         WHERE provider_session_id=?1 AND thread_id=?2 AND provider=?3 AND provider_instance_id=?3
           AND driver='acp' AND status='ready' AND model IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?4",
        params![session, thread, instance, MAX],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let session_record = object(&session_raw)?;
    let capabilities = session_record["capabilities"]
        .as_object()
        .cloned()
        .ok_or_else(conflict)?;
    let session_created = session_record["createdAt"].as_str().ok_or_else(conflict)?;
    if session_record
        != json!({
            "id":session,"driver":"acp","providerInstanceId":instance,
            "status":"ready","cwd":"/fixture-not-executed","model":null,"capabilities":capabilities,
            "extensionStatuses":[],"createdAt":session_created,"updatedAt":session_updated,"lastError":null
        })
        || utc(session_created)? > utc(&session_updated)?
    {
        return Err(conflict());
    }

    let run_raw = raw(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_runs
         WHERE run_id=?1 AND thread_id=?2 AND ordinal=2 AND provider=?3 AND provider_instance_id=?3
           AND provider_thread_id=?4 AND status=?5 AND requested_at=?6 AND completed_at IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![run, thread, instance, provider, run_status, accepted, MAX],
    )?;
    let attempt_raw = raw(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_run_attempts
         WHERE attempt_id=?1 AND thread_id=?2 AND run_id=?3 AND attempt_ordinal=1
           AND root_node_id=?4 AND provider=?5 AND provider_instance_id=?5
           AND provider_thread_id=?6 AND provider_turn_id IS NULL AND status=?7
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?8",
        params![
            attempt,
            thread,
            run,
            node,
            instance,
            provider,
            attempt_status,
            MAX
        ],
    )?;
    let (node_raw, node_started): (String, Option<String>) = tx.query_row(
        "SELECT payload_json, started_at FROM orchestration_v2_projection_nodes
         WHERE node_id=?1 AND thread_id=?2 AND run_id=?3 AND root_node_id=?1
           AND kind='root_turn' AND provider_thread_id=?4 AND status=?5 AND checkpoint_scope_id=?6
           AND parent_node_id IS NULL AND provider_turn_id IS NULL
           AND runtime_request_id IS NULL AND completed_at IS NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![node, thread, run, provider, attempt_status, checkpoint, MAX],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let checkpoint_record = object(&raw(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_checkpoint_scopes
         WHERE scope_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4 AND provider_thread_id=?5
           AND kind='root_run' AND parent_scope_id IS NULL AND ordinal_within_parent=0
           AND advances_app_run_count=1 AND created_at=?6
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![checkpoint, thread, run, node, provider, accepted, MAX],
    )?)?;
    let message_record = object(&raw(
        tx,
        "SELECT payload_json FROM orchestration_v2_projection_messages
         WHERE message_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4
           AND role='user' AND streaming=0 AND created_at=?5 AND updated_at=?5
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
        params![message, thread, run, node, accepted, MAX],
    )?)?;
    let item_record = object(&raw(tx,
        "SELECT payload_json FROM orchestration_v2_projection_turn_items
         WHERE turn_item_id=?1 AND thread_id=?2 AND run_id=?3 AND node_id=?4 AND provider_thread_id=?5
           AND provider_turn_id IS NULL AND parent_item_id IS NULL AND type='user_message'
           AND status='completed' AND ordinal=?6 AND updated_at=?7 AND inline_work_output=0
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?8",
        params![item_event.event.payload["id"].as_str().ok_or_else(conflict)?,
                thread, run, node, provider, item_ordinal, accepted, MAX])?)?;
    if checkpoint_record != checkpoint_event.event.payload
        || message_record != message_event.event.payload
        || item_record != item_event.event.payload
    {
        return Err(conflict());
    }

    let provider_record = object(&provider_raw)?;
    let run_record = object(&run_raw)?;
    let attempt_record = object(&attempt_raw)?;
    let node_record = object(&node_raw)?;
    let mut want_provider = provider_event.event.payload.clone();
    let mut want_run = run_event.event.payload.clone();
    let mut want_attempt = attempt_event.event.payload.clone();
    let mut want_node = node_event.event.payload.clone();
    let started_at = match (phase, node_started) {
        (ContinuationStartPhase::Admitted, None) if provider_updated == accepted => None,
        (ContinuationStartPhase::Prepared, Some(start)) => {
            if utc(&start)? < utc(lease.updated_at.as_str())?
                || utc(&start)? < utc(&session_updated)?
                || app_updated != start
                || provider_updated != start
            {
                return Err(conflict());
            }
            want_provider["status"] = json!("active");
            want_provider["updatedAt"] = json!(start);
            want_run["status"] = json!("running");
            want_run["startedAt"] = json!(start);
            want_attempt["status"] = json!("running");
            want_attempt["startedAt"] = json!(start);
            want_attempt["nativeThreadId"] = json!(native_thread);
            want_attempt["startedModes"] = json!({"runtimeMode":MODES.0,"interactionMode":MODES.1});
            want_node["status"] = json!("running");
            want_node["startedAt"] = json!(start);
            Some(Timestamp::new(start))
        }
        _ => return Err(conflict()),
    };
    if provider_record != want_provider
        || run_record != want_run
        || attempt_record != want_attempt
        || node_record != want_node
    {
        return Err(conflict());
    }
    require_narrow_scope(tx, scope, lease)?;
    Ok(ContinuationStartSnapshot {
        app,
        provider: provider_record,
        session: session_record,
        message: message_record,
        run: run_record,
        attempt: attempt_record,
        node: node_record,
        checkpoint: checkpoint_record,
        started_at,
        capabilities,
        app_raw,
        provider_raw,
        run_raw,
        attempt_raw,
        node_raw,
        predecessor_raw,
        receipt_sequence: receipt.sequence,
    })
}

fn require_lease(
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
) -> Stored<()> {
    let command = scope.command.command_id();
    let target = &scope.target;
    if lease.id.as_str() != format!("effect:{command}:provider-turn.start:{}", target.run)
        || lease.command_id != *command
        || lease.thread_id != *target.thread
        || lease.status != EffectStatus::Running
        || lease.attempt_count == 0
        || lease.completed_at.is_some()
        || lease.last_error.is_some()
        || lease.request.to_wire() != json!({"type":"provider-turn.start","runId":target.run})
    {
        return Err(conflict());
    }
    require_current_start_claim(
        tx,
        &StartDeliveryClaim {
            effect: &lease.id,
            worker_id: lease.lease_owner.as_deref().ok_or_else(conflict)?,
            claim_attempt_count: lease.attempt_count,
        },
        target,
    )?;
    tx.query_row(
        "SELECT 1 FROM orchestration_v2_effect_outbox
         WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3
           AND updated_at=?4 AND created_at=?5 AND available_at=?6",
        params![
            lease.id.as_str(),
            command.as_str(),
            target.thread.as_str(),
            lease.updated_at.as_str(),
            lease.created_at.as_str(),
            lease.available_at.as_str()
        ],
        |_| Ok(()),
    )
    .map_err(|_| conflict())?;
    if utc(lease.updated_at.as_str())? < utc(lease.available_at.as_str())? {
        return Err(conflict());
    }
    Ok(())
}

fn require_narrow_scope(
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    lease: &EffectRow,
) -> Stored<()> {
    let thread = scope.target.thread.as_str();
    let provider = scope.target.provider_thread.as_str();
    let run = scope.target.run.as_str();
    let foreign: bool = tx.query_row(
        "SELECT
            (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs
              WHERE thread_id=?1 LIMIT 3))!=2
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_turns
              WHERE thread_id=?1 OR provider_thread_id=?2 LIMIT 2))!=1
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_threads
              WHERE thread_id=?1 LIMIT 2))!=1
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_sessions
              WHERE thread_id=?1 LIMIT 2))!=1
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_run_attempts
              WHERE run_id=?3 LIMIT 2))!=1
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_nodes
              WHERE thread_id=?1 AND run_id=?3 LIMIT 2))!=1
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_messages
              WHERE run_id=?3 LIMIT 2))!=1
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_turn_items
              WHERE run_id=?3 LIMIT 2))!=1
         OR (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes
              WHERE thread_id=?1 AND run_id=?3 LIMIT 2))!=1
         OR EXISTS (SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1)
         OR EXISTS (SELECT 1 FROM orchestration_v2_projection_plans WHERE thread_id=?1)
         OR EXISTS (SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
                      AND effect_id!=?4 AND status IN ('pending','running','failed'))",
        params![thread, provider, run, lease.id.as_str()],
        |r| r.get(0),
    )?;
    if foreign {
        return Err(conflict());
    }
    Ok(())
}

pub(super) fn load_terminal_predecessor(
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    prior: &str,
) -> Stored<[String; 5]> {
    load_preview_terminal_predecessor(tx, scope, prior, PreviewIdentity::Generated)
}

pub(super) fn load_preview_terminal_predecessor(
    tx: &Transaction<'_>,
    scope: &ContinuationStartScope<'_>,
    prior: &str,
    identity: PreviewIdentity,
) -> Stored<[String; 5]> {
    let thread = scope.target.thread.as_str();
    let native_thread = identity.native_thread(thread);
    let provider = scope.target.provider_thread.as_str();
    let instance = scope.target.instance.as_str();
    let run = scope.prior_run.as_str();
    let attempt = generated("attempt", thread, prior);
    let node = generated("root", thread, prior);
    let turn = match identity {
        PreviewIdentity::Generated => format!(
            "fixture-project:provider-turn:{}",
            generated("send", thread, prior)
        ),
        #[cfg(test)]
        PreviewIdentity::Wire => format!("acp-text-turn:{attempt}:1"),
    };
    let (run_raw, status, settled): (String, String, String) = tx.query_row(
        "SELECT payload_json,status,completed_at FROM orchestration_v2_projection_runs
         WHERE run_id=?1 AND thread_id=?2 AND provider_thread_id=?3
           AND ordinal=1 AND provider=?4 AND provider_instance_id=?4
           AND status IN ('completed','interrupted') AND completed_at IS NOT NULL
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
        params![run, thread, provider, instance, MAX],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let checkpoint = generated("checkpoint", thread, prior);
    let attempt_raw = raw(tx,
        "SELECT payload_json FROM orchestration_v2_projection_run_attempts
         WHERE attempt_id=?1 AND thread_id=?2 AND run_id=?3 AND root_node_id=?4 AND provider_thread_id=?5
           AND provider=?6 AND provider_instance_id=?6 AND attempt_ordinal=1 AND status=?7
           AND (provider_turn_id IS NULL OR provider_turn_id=?8)
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?9",
        params![attempt, thread, run, node, provider, instance, status, turn, MAX])?;
    let node_raw = raw(tx,
        "SELECT payload_json FROM orchestration_v2_projection_nodes
         WHERE node_id=?1 AND thread_id=?2 AND run_id=?3 AND root_node_id=?1 AND provider_thread_id=?4
           AND kind='root_turn' AND status=?5 AND completed_at=?6 AND parent_node_id IS NULL
           AND runtime_request_id IS NULL AND (provider_turn_id IS NULL OR provider_turn_id=?7)
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?8",
        params![node, thread, run, provider, status, settled, turn, MAX])?;
    let (turn_raw, turn_started, turn_completed): (String, String, String) = tx.query_row(
        "SELECT payload_json,started_at,completed_at FROM orchestration_v2_projection_provider_turns
         WHERE provider_turn_id=?1 AND thread_id=?2 AND provider_thread_id=?3
           AND node_id=?4 AND run_attempt_id=?5 AND ordinal=1 AND status=?6
           AND typeof(payload_json)='text' AND octet_length(payload_json)<=?7",
        params![turn, thread, provider, node, attempt, status, MAX],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let prior_run = object(&run_raw)?;
    let prior_attempt = object(&attempt_raw)?;
    let prior_node = object(&node_raw)?;
    let prior_turn = object(&turn_raw)?;
    let native_turn_matches = match identity {
        PreviewIdentity::Generated => prior_turn["nativeTurnRef"] == native_ref(&turn),
        #[cfg(test)]
        PreviewIdentity::Wire => {
            require_wire_turn_ref(&prior_turn, &turn, &attempt, 1)
                && prior_attempt["nativeThreadId"] == native_thread
                && [&prior_attempt, &prior_node].iter().all(|record| {
                    record.get("providerTurnId").is_some_and(|value| {
                        value.is_null() || value.as_str() == Some(turn.as_str())
                    })
                })
        }
    };
    if !fields(
        &prior_run,
        &[
            ("id", run),
            ("threadId", thread),
            ("rootNodeId", &node),
            ("activeAttemptId", &attempt),
            ("providerThreadId", provider),
            ("providerInstanceId", instance),
            ("status", &status),
            ("completedAt", &settled),
        ],
    ) || prior_run["ordinal"] != 1
        || prior_run["modelSelection"] != json!({"instanceId":instance,"model":PREVIEW_MODEL})
        || !fields(
            &prior_attempt,
            &[
                ("id", &attempt),
                ("runId", run),
                ("rootNodeId", &node),
                ("providerThreadId", provider),
                ("providerInstanceId", instance),
                ("reason", "initial"),
                ("status", &status),
                ("completedAt", &settled),
            ],
        )
        || prior_attempt["attemptOrdinal"] != 1
        || !fields(
            &prior_node,
            &[
                ("id", &node),
                ("threadId", thread),
                ("runId", run),
                ("rootNodeId", &node),
                ("providerThreadId", provider),
                ("kind", "root_turn"),
                ("status", &status),
                ("completedAt", &settled),
                ("checkpointScopeId", &checkpoint),
            ],
        )
        || prior_node["countsForRun"] != true
        || !prior_node["parentNodeId"].is_null()
        || !fields(
            &prior_turn,
            &[
                ("id", &turn),
                ("providerThreadId", provider),
                ("nodeId", &node),
                ("runAttemptId", &attempt),
                ("status", &status),
                ("startedAt", &turn_started),
                ("completedAt", &turn_completed),
            ],
        )
        || prior_turn["ordinal"] != 1
        || !native_turn_matches
        || prior_turn["nativeThreadRef"] != native_ref(&native_thread)
        || prior_turn.get("promptDropped").is_some()
        || utc(&turn_started)? > utc(&turn_completed)?
        || utc(&turn_completed)? > utc(&settled)?
    {
        return Err(conflict());
    }
    let skipped = format!("effect:checkpoint.capture:{run}");
    let (skipped_payload, skipped_at, created, available): (String, String, String, String) = tx
        .query_row(
            "SELECT payload_json,completed_at,created_at,available_at
             FROM orchestration_v2_effect_outbox
             WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3
               AND effect_type='checkpoint.capture' AND status='cancelled'
               AND attempt_count=0 AND lease_owner IS NULL AND lease_expires_at IS NULL
               AND completed_at IS NOT NULL AND updated_at=completed_at AND last_error=?4
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
            params![
                skipped,
                format!("command:{skipped}"),
                thread,
                CANCELLED_FIXTURE_CHECKPOINT_REASON,
                MAX
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let settled = utc(&settled)?;
    // Outbox timestamps have millisecond precision even when the wire
    // provider observation and terminal projection retain nanoseconds.
    let checkpoint_created_at = match identity {
        PreviewIdentity::Generated => settled,
        #[cfg(test)]
        PreviewIdentity::Wire => utc(&settled.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())?,
    };
    if object(&skipped_payload)?
        != json!({"type":"checkpoint.capture","runId":run,"scopeId":checkpoint})
        || utc(&created)? != checkpoint_created_at
        || utc(&available)? != utc(&created)?
        || utc(&skipped_at)? < utc(&created)?
    {
        return Err(conflict());
    }
    Ok([run_raw, attempt_raw, node_raw, turn_raw, skipped_at])
}

fn raw(tx: &Transaction<'_>, sql: &str, args: impl Params) -> Stored<String> {
    tx.query_row(sql, args, |r| r.get(0))
        .map_err(|_| conflict())
}

fn object(s: &str) -> Stored<Value> {
    let v: Value = serde_json::from_str(s).map_err(|_| conflict())?;
    if v.is_object() {
        Ok(v)
    } else {
        Err(conflict())
    }
}

fn utc(s: &str) -> Stored<jiff::Timestamp> {
    if s.len() > 35 || !s.ends_with('Z') {
        return Err(conflict());
    }
    s.parse().map_err(|_| conflict())
}

fn fields(value: &Value, pairs: &[(&str, &str)]) -> bool {
    pairs
        .iter()
        .all(|(key, expected)| value[*key].as_str() == Some(*expected))
}

fn native_ref(id: &str) -> Value {
    json!({"driver":"acp","nativeId":id,"strength":"strong"})
}

fn generated(given: &str, thread: &str, suffix: &str) -> String {
    format!("fixture-project:{given}:{thread}:{suffix}")
}

fn generated_suffix<'a>(id: &'a str, kind: &str, thread: &str) -> Stored<&'a str> {
    let suffix = id
        .strip_prefix(&generated(kind, thread, ""))
        .ok_or_else(conflict)?;
    let uuid = Uuid::try_parse(suffix).map_err(|_| conflict())?;
    if uuid.get_variant() != Variant::RFC4122
        || uuid.get_version() != Some(Version::Random)
        || uuid.to_string() != suffix
    {
        return Err(conflict());
    }
    Ok(suffix)
}

fn conflict() -> StoreError {
    StoreError("generated continuation start snapshot conflict".into())
}
