//! Prepare one already claimed, same-owner second Start. This commits only
//! local projection facts. It neither calls a provider nor makes Start
//! replayable; a separate delivery fence is necessary after this transaction.

use rusqlite::{Params, Transaction, TransactionBehavior, named_params, params};
use serde_json::{Value, json};

use super::{
    bound_acp_continuation_checkpoint::CANCELLED_BOUND_ACP_CHECKPOINT_REASON,
    bound_acp_continuation_proof::{BoundAcpContinuationInput, require_bound_predecessor_terminal},
    bound_acp_selected_enrollment::{SelectedEnrollmentProof, SelectedLocalStart},
    bound_acp_start::BoundAcpStart,
    command_replay_sqlite::read_early_thread_replay,
    continuation_plan::{ContinuationPredecessor, plan_continuation_in_cwd},
    effect::EffectStatus,
    event::{DomainEvent, EventBase, EventKind, StoredEvent},
    ids::{IdAllocator, Timestamp},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
    outbox::EffectRow,
    run_fence_sqlite::{require_current_running_attempt, require_current_starting_attempt},
    run_start_sqlite::RunStartTarget,
    start_claim_delivery_sqlite::{StartDeliveryClaim, require_current_start_claim},
    store_sqlite::agent_event,
};
use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};

const MAX_ROW_BYTES: i64 = 128 * 1024;
const MAX_SAFE_SEQUENCE: u64 = 9_007_199_254_740_991;

#[derive(PartialEq, Eq)]
struct Replayed {
    events: [StoredEvent; 7],
    first_completed: String,
}

enum StartGenesis<'a> {
    Native,
    #[cfg(unix)]
    EventShell(&'a super::bound_acp_event_shell_reopen::EventShellGenesis),
    Selected(&'a SelectedEnrollmentProof),
}

#[derive(Clone, Copy)]
enum HistorySource {
    Native,
    #[cfg(unix)]
    EventShell,
    Selected,
}

impl StartGenesis<'_> {
    fn source(&self) -> HistorySource {
        match self {
            Self::Native => HistorySource::Native,
            #[cfg(unix)]
            Self::EventShell(_) => HistorySource::EventShell,
            Self::Selected(_) => HistorySource::Selected,
        }
    }

    fn verify(
        &self,
        tx: &Transaction<'_>,
        binding: &BoundAcpStart,
        _app: &Value,
        exact_app_time: &str,
    ) -> Stored<()> {
        match self {
            Self::Native => Ok(()),
            #[cfg(unix)]
            Self::EventShell(witness) => witness.verify_continuation_genesis(tx, binding, _app),
            Self::Selected(witness) => {
                witness.verify_completed_scope_in(tx, binding, exact_app_time)
            }
        }
    }
}

impl HistorySource {
    fn matches(self, app: &Value, model: &Value) -> bool {
        match self {
            Self::Native => app["historyOrigin"] == "native",
            #[cfg(unix)]
            Self::EventShell => {
                app.get("historyOrigin").is_none()
                    && app["createdBy"] == "user"
                    && app["creationSource"] == "web"
                    && app.get("modelSelection") == Some(model)
            }
            Self::Selected => {
                // The trusted witness independently proves the entire app
                // payload against the stored creation plus its two allowed
                // mutable fields (active provider thread and app clock).
                app.get("historyOrigin").is_none()
                    && app["creationSource"] == "server"
                    && app.get("modelSelection") == Some(model)
            }
        }
    }
}

pub fn prepare_bound_acp_continuation_start(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    lease: &EffectRow,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
) -> Stored<Vec<StoredEvent>> {
    prepare_continuation_start(store, input, lease, started_at, ids, StartGenesis::Native)
}

/// Only the privately captured generated Event Shell birth may authorize
/// the original-source application row in this Start transaction.
#[cfg(unix)]
pub(super) fn prepare_generated_event_shell_continuation_start(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    lease: &EffectRow,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
    genesis: &super::bound_acp_event_shell_reopen::EventShellGenesis,
) -> Stored<Vec<StoredEvent>> {
    prepare_continuation_start(
        store,
        input,
        lease,
        started_at,
        ids,
        StartGenesis::EventShell(genesis),
    )
}

/// Private Start preparation only: it grants no peer delivery authority.
/// A selected owner still needs an explicitly scoped terminal settlement.
#[allow(dead_code, reason = "selected second-run ownership is not enabled yet")]
pub(super) fn prepare_selected_continuation_start(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    lease: &EffectRow,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
    enrollment: &SelectedEnrollmentProof,
) -> Stored<Vec<StoredEvent>> {
    prepare_continuation_start(
        store,
        input,
        lease,
        started_at,
        ids,
        StartGenesis::Selected(enrollment),
    )
}

fn prepare_continuation_start(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    lease: &EffectRow,
    started_at: &Timestamp,
    ids: &mut IdAllocator,
    genesis: StartGenesis<'_>,
) -> Stored<Vec<StoredEvent>> {
    let tx = Transaction::new_unchecked(store.connection(), TransactionBehavior::Immediate)?;
    let b = input.binding;
    let s = &input.second;
    let t = s.target;
    let accepted_time = checked_time(s.accepted_at.as_str())?;
    let at = started_at.as_str();
    let started = checked_time(at)?;
    if started < checked_time(lease.updated_at.as_str())?
        || started < checked_time(b.ready()["updatedAt"].as_str().ok_or_else(refused)?)?
    {
        return Err(refused());
    }

    require_current_starting_attempt(&tx, s.thread, t.run, t.attempt)?;
    let replay = replay_claimed_intake(store, &tx, input, lease)?;
    let [provider, run, attempt, node, checkpoint, message, item] = &replay.events;
    let thread = s.thread.as_str();
    let (app_raw, app_updated): (String, String) = tx
        .query_row(
            "SELECT payload_json,updated_at FROM orchestration_v2_projection_threads
             WHERE thread_id=?1 AND project_id=?2 AND provider_instance_id=?3
               AND default_provider=?3 AND active_provider_thread_id=?4
               AND runtime_mode='approval-required' AND interaction_mode='default'
               AND archived_at IS NULL AND deleted_at IS NULL AND fork_run_ids_json IS NULL
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?5",
            params![
                thread,
                b.project().as_str(),
                b.instance().as_str(),
                b.provider_thread().as_str(),
                MAX_ROW_BYTES
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|_| refused())?;
    let app: Value = serde_json::from_str(&app_raw).map_err(|_| refused())?;
    let app_at = checked_time(&app_updated)?;
    let model = json!(s.model);
    let history_matches = genesis.source().matches(&app, &model);
    if app["id"] != thread
        || app["projectId"] != b.project().as_str()
        || app["providerInstanceId"] != b.instance().as_str()
        || app["activeProviderThreadId"] != b.provider_thread().as_str()
        || app["updatedAt"] != app_updated
        || app["runtimeMode"] != "approval-required"
        || app["interactionMode"] != "default"
        || !history_matches
        || app
            .get("modelSelection")
            .is_some_and(|candidate| candidate != &model)
        || ["archivedAt", "deletedAt", "forkedFrom", "worktreePath"]
            .into_iter()
            .any(|key| app.get(key) != Some(&Value::Null))
        || app_at > started
        || app_at > accepted_time
        || app_at > checked_time(&replay.first_completed)?
    {
        return Err(refused());
    }

    genesis.verify(&tx, b, &app, &replay.first_completed)?;

    // Each indexed row must be the exact canonical payload proved by the
    // accepted seven-event group, not an independently fetched lookalike.
    let p = provider.event.payload.to_string();
    let r = run.event.payload.to_string();
    let a = attempt.event.payload.to_string();
    let n = node.event.payload.to_string();
    let c = checkpoint.event.payload.to_string();
    let m = message.event.payload.to_string();
    let i = item.event.payload.to_string();
    let item_id = item.event.payload["id"].as_str().ok_or_else(refused)?;
    let item_ordinal = item.event.payload["ordinal"].as_u64().ok_or_else(refused)?;
    let exact: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM orchestration_v2_projection_provider_threads peer
           JOIN orchestration_v2_projection_runs run ON run.thread_id=peer.thread_id
           JOIN orchestration_v2_projection_run_attempts attempt ON attempt.thread_id=run.thread_id
           JOIN orchestration_v2_projection_nodes node ON node.thread_id=run.thread_id
           JOIN orchestration_v2_projection_checkpoint_scopes scope ON scope.thread_id=run.thread_id
           JOIN orchestration_v2_projection_messages msg ON msg.thread_id=run.thread_id
           JOIN orchestration_v2_projection_turn_items item ON item.thread_id=run.thread_id
           WHERE peer.thread_id=:thread AND peer.provider_thread_id=:peer
             AND peer.provider_instance_id=:instance AND peer.provider_session_id=:session
             AND peer.provider=:instance AND peer.driver='acp' AND peer.owner_node_id IS NULL
             AND peer.status='idle' AND peer.first_run_ordinal=1 AND peer.last_run_ordinal=2
             AND peer.updated_at=:accepted AND peer.payload_json=:p
             AND run.run_id=:run AND run.provider_thread_id=:peer
             AND run.provider=:instance AND run.provider_instance_id=:instance
             AND run.ordinal=2 AND run.status='starting' AND run.requested_at=:accepted
             AND run.completed_at IS NULL AND run.payload_json=:r
             AND attempt.attempt_id=:attempt AND attempt.run_id=:run AND attempt.root_node_id=:node
             AND attempt.provider=:instance AND attempt.provider_instance_id=:instance
             AND attempt.provider_thread_id=:peer AND attempt.attempt_ordinal=1
             AND attempt.status='pending' AND attempt.provider_turn_id IS NULL AND attempt.payload_json=:a
             AND node.node_id=:node AND node.root_node_id=:node AND node.run_id=:run
             AND node.provider_thread_id=:peer AND node.checkpoint_scope_id=:checkpoint
             AND node.kind='root_turn' AND node.status='pending' AND node.parent_node_id IS NULL
             AND node.provider_turn_id IS NULL AND node.runtime_request_id IS NULL
             AND node.started_at IS NULL AND node.completed_at IS NULL AND node.payload_json=:n
             AND scope.scope_id=:checkpoint AND scope.run_id=:run AND scope.node_id=:node
             AND scope.provider_thread_id=:peer AND scope.parent_scope_id IS NULL AND scope.kind='root_run'
             AND scope.ordinal_within_parent=0 AND scope.advances_app_run_count=1
             AND scope.created_at=:accepted AND scope.payload_json=:c
             AND msg.message_id=:message AND msg.run_id=:run AND msg.node_id=:node
             AND msg.role='user' AND msg.streaming=0 AND msg.created_at=:accepted AND msg.updated_at=:accepted
             AND msg.payload_json=:m
             AND item.turn_item_id=:item AND item.run_id=:run AND item.node_id=:node
             AND item.provider_thread_id=:peer AND item.provider_turn_id IS NULL AND item.parent_item_id IS NULL
             AND item.type='user_message' AND item.status='completed' AND item.ordinal=:ordinal
             AND item.updated_at=:accepted AND item.inline_work_output=0 AND item.payload_json=:i
         )",
        named_params! {
            ":thread":thread,":peer":b.provider_thread().as_str(),":session":b.session().as_str(),
            ":instance":b.instance().as_str(),":run":t.run.as_str(),":attempt":t.attempt.as_str(),
            ":node":t.root.as_str(),":checkpoint":t.checkpoint_scope.as_str(),":message":s.message.as_str(),
            ":item":item_id,":ordinal":item_ordinal,":accepted":s.accepted_at.as_str(),
            ":p":p,":r":r,":a":a,":n":n,":c":c,":m":m,":i":i,
        },
        |row| row.get(0),
    ).map_err(|_| refused())?;
    if !exact {
        return Err(refused());
    }

    let mut peer = provider.event.payload.clone();
    peer["status"] = json!("active");
    peer["updatedAt"] = json!(started_at);
    let mut running = run.event.payload.clone();
    running["status"] = json!("running");
    running["startedAt"] = json!(started_at);
    let mut current_attempt = attempt.event.payload.clone();
    current_attempt["status"] = json!("running");
    current_attempt["startedAt"] = json!(started_at);
    current_attempt["nativeThreadId"] = json!(b.native_session());
    current_attempt["startedModes"] =
        json!({"runtimeMode":"approval-required","interactionMode":"default"});
    let mut root = node.event.payload.clone();
    root["status"] = json!("running");
    root["startedAt"] = json!(started_at);

    let mut fact = |tag, payload, provider| {
        let mut base =
            EventBase::server(ids.next_event_id(), b.thread().clone(), started_at.clone());
        base.provider_instance_id = Some(b.instance().clone());
        let base = if provider {
            base.with_provider("acp", b.instance().clone())
        } else {
            base.with_run(t.run.clone()).with_node(t.root.clone())
        };
        EventKind::parse(tag)
            .map(|kind| DomainEvent::new(base, kind, payload))
            .ok_or_else(refused)
    };
    let facts = [
        fact("provider-session.updated", b.ready().clone(), true)?,
        fact("provider-thread.updated", peer, true)?,
        fact("run.updated", running, false)?,
        fact("run-attempt.updated", current_attempt, false)?,
        fact("node.updated", root, false)?,
    ];
    let records = facts.iter().map(agent_event).collect::<Vec<_>>();
    let appended = EventStore::append_in_transaction(&tx, None, &records)?;
    if appended.len() != facts.len() {
        return Err(refused());
    }
    let mut committed = Vec::with_capacity(facts.len());
    for (row, event) in appended.into_iter().zip(facts) {
        committed.push(StoredEvent {
            sequence: u64::try_from(row.sequence)
                .ok()
                .filter(|n| (1..=MAX_SAFE_SEQUENCE).contains(n))
                .ok_or_else(refused)?,
            command_id: None,
            event,
        });
    }
    let [
        _,
        prepared_peer,
        prepared_run,
        prepared_attempt,
        prepared_node,
    ] = committed.as_slice()
    else {
        return Err(refused());
    };
    let instance = b.instance().as_str();
    let native = b.provider_thread().as_str();
    let run_id = t.run.as_str();
    one(
        &tx,
        "UPDATE orchestration_v2_projection_provider_threads
         SET status='active',updated_at=?1,payload_json=?2
         WHERE provider_thread_id=?3 AND thread_id=?4 AND provider_instance_id=?5
           AND provider_session_id=?6 AND status='idle' AND last_run_ordinal=2 AND payload_json=?7",
        params![
            at,
            prepared_peer.event.payload.to_string(),
            native,
            thread,
            instance,
            b.session().as_str(),
            p
        ],
    )?;
    one(
        &tx,
        "UPDATE orchestration_v2_projection_runs SET status='running',payload_json=?1
         WHERE run_id=?2 AND thread_id=?3 AND status='starting' AND ordinal=2 AND payload_json=?4",
        params![prepared_run.event.payload.to_string(), run_id, thread, r],
    )?;
    one(&tx, "UPDATE orchestration_v2_projection_run_attempts SET status='running',payload_json=?1
         WHERE attempt_id=?2 AND thread_id=?3 AND run_id=?4 AND status='pending' AND payload_json=?5",
        params![prepared_attempt.event.payload.to_string(),t.attempt.as_str(),thread,run_id,a])?;
    one(
        &tx,
        "UPDATE orchestration_v2_projection_nodes
         SET status='running',started_at=?1,payload_json=?2
         WHERE node_id=?3 AND thread_id=?4 AND run_id=?5 AND root_node_id=?3 AND status='pending'
           AND payload_json=?6",
        params![
            at,
            prepared_node.event.payload.to_string(),
            t.root.as_str(),
            thread,
            run_id,
            n
        ],
    )?;
    one(&tx, "UPDATE orchestration_v2_projection_threads
         SET updated_at=?1,payload_json=json_set(payload_json,'$.updatedAt',?1)
         WHERE thread_id=?2 AND project_id=?3 AND provider_instance_id=?4
           AND active_provider_thread_id=?5 AND archived_at IS NULL AND deleted_at IS NULL AND payload_json=?6",
        params![at,thread,b.project().as_str(),instance,native,app_raw])?;
    require_current_running_attempt(&tx, s.thread, t.run, t.attempt)?;
    // A trigger or later projection write must not invalidate the same
    // receipt, predecessor, checkpoint disposition, or still-current lease.
    if replay_claimed_intake(store, &tx, input, lease)? != replay {
        return Err(refused());
    }
    if !matches!(genesis, StartGenesis::Native) {
        let raw: String = tx
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_threads
             WHERE thread_id=?1 AND project_id=?2 AND provider_instance_id=?3
               AND active_provider_thread_id=?4 AND updated_at=?5
               AND archived_at IS NULL AND deleted_at IS NULL
               AND typeof(payload_json)='text' AND octet_length(payload_json)<=?6",
                params![
                    thread,
                    b.project().as_str(),
                    b.instance().as_str(),
                    b.provider_thread().as_str(),
                    at,
                    MAX_ROW_BYTES
                ],
                |row| row.get(0),
            )
            .map_err(|_| refused())?;
        let actual: Value = serde_json::from_str(&raw).map_err(|_| refused())?;
        let mut expected = app;
        expected["updatedAt"] = json!(at);
        if actual != expected {
            return Err(refused());
        }
        // Start advances only the app clock; checking the predecessor's
        // old time here would reject the exact valid post-write birth row.
        if let StartGenesis::Selected(enrollment) = genesis {
            // Bind the exact app snapshot to the local transaction's five
            // newly committed Start facts, not to the later peer clock.
            let local_start = SelectedLocalStart::from_committed_start(&committed)?;
            enrollment.verify_local_start_scope_in(&tx, b, &local_start)?;
        } else {
            genesis.verify(&tx, b, &actual, at)?;
        }
    }
    tx.commit()?;
    Ok(committed)
}

fn replay_claimed_intake(
    store: &Store,
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    lease: &EffectRow,
) -> Stored<Replayed> {
    let b = input.binding;
    let s = &input.second;
    let t = s.target;
    let first = &input.first;
    let cmd = input.second_command;
    if s.project != b.project()
        || s.thread != b.thread()
        || s.prior_run != first.target.run
        || s.prior_ordinal != 1
        || s.model != first.model
        || t.instance != b.instance()
        || t.provider_thread != b.provider_thread()
        || cmd.command_id() == input.first_command.command_id()
        || s.message == first.message
        || t.run == first.target.run
        || t.attempt == first.target.attempt
        || t.root == first.target.root
        || t.checkpoint_scope == first.target.checkpoint_scope
    {
        return Err(refused());
    }
    let dispatch = bind_ordinary_text_dispatch(cmd, s.thread, s.message).map_err(|_| refused())?;
    let first_completed =
        require_bound_predecessor_terminal(store, tx, b, input.first_command, first, input.live)?;
    if checked_time(&first_completed)? > checked_time(s.accepted_at.as_str())? {
        return Err(refused());
    }
    require_lease(tx, input, lease)?;
    let command = cmd.command_id().as_str();
    let thread = b.thread().as_str();
    let (count,safe): (u64,u64) = tx.query_row(
        "SELECT count(*),COALESCE(SUM(typeof(payload_json)='text' AND octet_length(payload_json)<=?2
         AND typeof(metadata_json)='text' AND octet_length(metadata_json)<=?2),0)
         FROM (SELECT payload_json,metadata_json FROM orchestration_events
         WHERE command_id=?1 LIMIT 8)",
        params![command,MAX_ROW_BYTES],
        |row| Ok((row.get(0)?,row.get(1)?)),
    )?;
    if (count, safe) != (7, 7) {
        return Err(refused());
    }
    let receipt = read_early_thread_replay(store, cmd)
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    let events = <[StoredEvent; 7]>::try_from(receipt.stored_events).map_err(|_| refused())?;
    tx.query_row(
        "SELECT 1 FROM orchestration_command_receipts
         WHERE command_id=?1 AND aggregate_kind='thread' AND aggregate_id=?2
            AND command_type='message.dispatch' AND status='accepted' AND error IS NULL
            AND accepted_at=?3 AND result_sequence=?4",
        params![command, thread, s.accepted_at.as_str(), receipt.sequence],
        |_| Ok(()),
    )
    .map_err(|_| refused())?;
    let previous_created = events[0].event.payload["createdAt"]
        .as_str()
        .ok_or_else(refused)?;
    if checked_time(previous_created)? > checked_time(&first_completed)? {
        return Err(refused());
    }
    let mut idle = b.idle().clone();
    idle["firstRunOrdinal"] = json!(1);
    idle["lastRunOrdinal"] = json!(1);
    idle["createdAt"] = json!(previous_created);
    idle["updatedAt"] = json!(first_completed);
    let previous_ordinal = validate_sole_scope(tx, input, lease, &first_completed)?;
    let item_ordinal = previous_ordinal
        .checked_add(1)
        .filter(|n| (3..=MAX_SAFE_SEQUENCE).contains(n))
        .ok_or_else(refused)?;
    let mut event_ids = IdAllocator::seeded(events.iter().map(|row| row.event.base.id.as_str()));
    let plan = plan_continuation_in_cwd(
        &dispatch,
        t,
        ContinuationPredecessor {
            run: s.prior_run,
            ordinal: 1,
            provider: &idle,
            item_ordinal,
        },
        s.model,
        s.accepted_at,
        &mut event_ids,
        b.cwd(),
    )
    .map_err(|_| refused())?;
    if !events.iter().map(|row| &row.event).eq(plan.events.iter())
        || lease.id != plan.effect.id
        || lease.request != plan.effect.request
    {
        return Err(refused());
    }
    Ok(Replayed {
        events,
        first_completed,
    })
}

fn require_lease(
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    lease: &EffectRow,
) -> Stored<()> {
    let b = input.binding;
    let s = &input.second;
    let t = s.target;
    let command = input.second_command.command_id();
    if lease.id.as_str() != format!("effect:{command}:provider-turn.start:{}", t.run)
        || &lease.command_id != command
        || &lease.thread_id != b.thread()
        || lease.status != EffectStatus::Running
        || lease.attempt_count != 1
        || lease.completed_at.is_some()
        || lease.last_error.is_some()
        || lease.request.to_wire() != json!({"type":"provider-turn.start","runId":t.run})
        || s.accepted_at != &lease.created_at
        || lease.available_at != lease.created_at
        || checked_time(lease.updated_at.as_str())? < checked_time(lease.created_at.as_str())?
    {
        return Err(refused());
    }
    require_current_start_claim(
        tx,
        &StartDeliveryClaim {
            effect: &lease.id,
            worker_id: lease.lease_owner.as_deref().ok_or_else(refused)?,
            claim_attempt_count: 1,
        },
        &RunStartTarget {
            thread: b.thread(),
            run: t.run,
            attempt: t.attempt,
            root_node: t.root,
            provider_thread: b.provider_thread(),
            provider_session: b.session(),
            instance: b.instance(),
            driver: "acp",
        },
    )?;
    tx.query_row(
        "SELECT 1 FROM orchestration_v2_effect_outbox
         WHERE effect_id=?1 AND command_id=?2 AND thread_id=?3 AND updated_at=?4 AND created_at=?5 AND available_at=?5",
        params![lease.id.as_str(),command.as_str(),b.thread().as_str(),lease.updated_at.as_str(),lease.created_at.as_str()],
        |_| Ok(()),
    ).map_err(|_| refused())
}

fn validate_sole_scope(
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    lease: &EffectRow,
    first_completed: &str,
) -> Stored<u64> {
    let b = input.binding;
    let first = input.first.target;
    let s = &input.second;
    let first_command = input.first_command.command_id();
    let start = format!("effect:{first_command}:provider-turn.start:{}", first.run);
    let capture = format!("effect:checkpoint.capture:{}", first.run);
    let (exact,previous_count,previous_ordinal):(bool,u64,Option<u64>)=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE effect_id=:start AND command_id=:first_cmd AND thread_id=:thread
               AND effect_type='provider-turn.start' AND status='succeeded' AND attempt_count=1
               AND lease_owner IS NULL AND lease_expires_at IS NULL AND completed_at IS NOT NULL
               AND last_error IS NULL AND payload_json=:start_payload)
          AND EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE effect_id=:capture AND command_id=:capture_cmd AND thread_id=:thread
               AND effect_type='checkpoint.capture' AND status='cancelled' AND attempt_count=0
               AND lease_owner IS NULL AND lease_expires_at IS NULL AND last_error=:reason
               AND completed_at=:accepted AND updated_at=:accepted
               AND available_at=:first_at AND created_at=:first_at AND payload_json=:capture_payload)
          AND NOT EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox
             WHERE thread_id=:thread AND (effect_id NOT IN(:start,:capture,:second)
                 OR (command_id=:second_cmd AND effect_id<>:second)))
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=:thread LIMIT 3))=2
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE thread_id=:thread LIMIT 3))=2
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_nodes WHERE thread_id=:thread LIMIT 3))=2
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=:thread LIMIT 3))=2
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=:thread LIMIT 4))=3
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=:thread LIMIT 4))=3
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE thread_id=:thread LIMIT 2))=1
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_sessions WHERE thread_id=:thread LIMIT 2))=1
          AND (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE thread_id=:thread LIMIT 2))=1
          AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=:thread)
          AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_plans WHERE thread_id=:thread)
          AND NOT EXISTS(SELECT 1 FROM orchestration_v2_turn_item_positions pos WHERE pos.thread_id=:thread
              AND NOT EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items it
                  WHERE it.thread_id=pos.thread_id AND it.turn_item_id=pos.turn_item_id AND it.ordinal=pos.ordinal)),
          (SELECT COUNT(*) FROM (SELECT 1 FROM orchestration_v2_projection_turn_items
                    WHERE thread_id=:thread AND run_id=:first_run LIMIT 3)),
          (SELECT MAX(ordinal) FROM orchestration_v2_projection_turn_items WHERE thread_id=:thread AND run_id=:first_run)",
        named_params! {
            ":thread":b.thread().as_str(),":start":start,":first_cmd":first_command.as_str(),
            ":capture":capture,":capture_cmd":format!("command:{capture}"),":reason":CANCELLED_BOUND_ACP_CHECKPOINT_REASON,
            ":second":lease.id.as_str(),":second_cmd":input.second_command.command_id().as_str(),
            ":accepted":s.accepted_at.as_str(),":first_at":first_completed,":first_run":first.run.as_str(),
            ":start_payload":json!({"type":"provider-turn.start","runId":first.run}).to_string(),
            ":capture_payload":json!({"type":"checkpoint.capture","runId":first.run,"scopeId":first.checkpoint_scope}).to_string(),
        }, |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).map_err(|_| refused())?;
    if !exact || previous_count != 2 {
        return Err(refused());
    }
    previous_ordinal.ok_or_else(refused)
}

fn one(tx: &Transaction<'_>, sql: &str, args: impl Params) -> Stored<()> {
    if tx.execute(sql, args)? == 1 {
        Ok(())
    } else {
        Err(refused())
    }
}

fn checked_time(value: &str) -> Stored<jiff::Timestamp> {
    if value.len() != 24 || !value.ends_with('Z') {
        return Err(refused());
    }
    let parsed = value.parse::<jiff::Timestamp>().map_err(|_| refused())?;
    if parsed.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string() != value {
        return Err(refused());
    }
    Ok(parsed)
}

fn refused() -> StoreError {
    StoreError("bound ACP second Start preparation conflict".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_start_history_sources_do_not_overlap() {
        let model = json!({"instanceId":"acp-local","model":"checked-model"});
        let native = json!({"historyOrigin":"native"});
        let web = json!({"createdBy":"user","creationSource":"web","modelSelection":model});
        let selected = json!({"createdBy":"user","creationSource":"server","modelSelection":model});
        assert!(HistorySource::Native.matches(&native, &model));
        assert!(!HistorySource::Native.matches(&selected, &model));
        assert!(!HistorySource::Selected.matches(&native, &model));
        assert!(!HistorySource::Selected.matches(&web, &model));
        assert!(HistorySource::Selected.matches(&selected, &model));
        let different = json!({"instanceId":"acp-local","model":"another-model"});
        assert!(!HistorySource::Selected.matches(&selected, &different));
        let mut unproven = selected;
        unproven["historyOrigin"] = Value::Null;
        assert!(!HistorySource::Selected.matches(&unproven, &model));
        #[cfg(unix)]
        {
            assert!(!HistorySource::EventShell.matches(&unproven, &model));
            assert!(HistorySource::EventShell.matches(&web, &model));
            assert!(!HistorySource::EventShell.matches(&web, &different));
        }
    }
}
