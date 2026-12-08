//! Bounded fixture-only snapshot for the ordinary root completion planner.
//!
//! Reads the root records in the caller's one SQLite transaction. A sibling,
//! pending item, handoff, or another run is not dropped to make the fixture fit.
//! This is not a general projection loader, current-attempt claim, or RPC.

use rusqlite::{ToSql, Transaction, params, params_from_iter};
use serde_json::Value;

use super::continuation_terminal_scope_sqlite::prove_wire_second_terminal;
use super::{
    bound_acp_continuation_proof::BoundAcpContinuationInput,
    bound_acp_second_owner::SecondGenesis,
    bound_acp_start::BoundAcpStart,
    continuation_start_snapshot_sqlite::ContinuationStartScope,
    continuation_terminal_scope_sqlite::{
        ProvedHistory, prove_bound_second_interrupted_terminal, prove_bound_second_terminal,
        prove_second_terminal,
    },
};
use crate::services::orch_engine::{
    ids::{CommandId, Timestamp},
    run_completion::RootCompletionScope,
    run_fence_sqlite::require_current_running_attempt,
    state::ThreadState,
};
use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    receipts::{Aggregate, ReceiptStore},
};

const ROW_BYTES: i64 = 128 * 1024;
const SNAPSHOT_BYTES: usize = 1024 * 1024;
const HISTORY_ROWS: usize = 8;

pub fn load_ordinary_completion_snapshot(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
) -> Stored<ThreadState> {
    load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Completed,
        TerminalHistory::Ordinary,
    )
}

/// Reads a narrow ACP interruption settlement snapshot. An acknowledged
/// interrupt effect is not sufficient: the indexed provider-turn row must
/// already contain the independently observed interrupted status.
pub fn load_ordinary_interrupted_snapshot(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
) -> Stored<ThreadState> {
    load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Interrupted,
        TerminalHistory::Ordinary,
    )
}

pub(super) fn load_generated_second_completion_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
) -> Stored<ThreadState> {
    let history = prove_second_terminal(store, tx, current, scope)?;
    load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Completed,
        TerminalHistory::Generated(&history),
    )
}

pub(super) fn load_generated_second_interrupted_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
) -> Stored<ThreadState> {
    let history = prove_second_terminal(store, tx, current, scope)?;
    load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Interrupted,
        TerminalHistory::Generated(&history),
    )
}

/// The wire branch accepts only a completed ordinal-two turn, never a
/// generated native turn ID or an interrupted/cross-session observation.
pub(super) fn load_wire_second_completion_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
) -> Stored<ThreadState> {
    let history = prove_wire_second_terminal(store, tx, current, scope)?;
    load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Completed,
        TerminalHistory::Wire(&history),
    )
}

/// Only admitted ordinal-two ACP wire interruption may read this snapshot.
/// The caller separately proves confirmed Stop delivery before writing the
/// observed terminal provider row in the same settlement transaction.
pub(super) fn load_wire_second_interrupted_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    current: &ContinuationStartScope<'_>,
    scope: &RootCompletionScope<'_>,
) -> Stored<ThreadState> {
    let history = prove_wire_second_terminal(store, tx, current, scope)?;
    load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Interrupted,
        TerminalHistory::Wire(&history),
    )
}

/// Natural completion only for the same privately bound ACP second Send.
/// Prove the exact first rows before omitting them from the ordinary reader.
pub(super) fn load_bound_second_completion_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    scope: &RootCompletionScope<'_>,
    genesis: SecondGenesis<'_>,
) -> Stored<ThreadState> {
    let history = prove_bound_second_terminal(store, tx, input, scope, genesis)?;
    let state = load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Completed,
        TerminalHistory::Bound(&history, input.binding),
    )?;
    let reply = format!("acp-text-reply:{}", scope.provider_turn);
    if state.messages.len() != 2
        || !state.messages.iter().any(|row| {
            row["role"] == "user" && row["id"].as_str() == Some(input.second.message.as_str())
        })
        || !state
            .messages
            .iter()
            .any(|row| row["role"] == "assistant" && row["id"] == reply)
        || !matches!(state.turn_items.as_slice(), [user, assistant]
            if user["type"] == "user_message"
                && user["messageId"].as_str() == Some(input.second.message.as_str())
                && assistant["type"] == "assistant_message"
                && assistant["phase"] == "final_answer"
                && assistant["messageId"] == reply)
    {
        return Err(refused());
    }
    Ok(state)
}

/// Read the independently observed interrupted turn for this exact bound
/// second Send, retaining the genuine request item for later settlement.
/// This neither proves a Stop effect nor writes or exposes a history result.
#[allow(dead_code, reason = "no bound second Stop settlement caller yet")]
pub(super) fn load_bound_second_interrupted_snapshot(
    store: &Store,
    tx: &Transaction<'_>,
    input: &BoundAcpContinuationInput<'_>,
    scope: &RootCompletionScope<'_>,
    genesis: SecondGenesis<'_>,
) -> Stored<ThreadState> {
    let history = prove_bound_second_interrupted_terminal(store, tx, input, scope, genesis)?;
    let state = load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Interrupted,
        TerminalHistory::Bound(&history, input.binding),
    )?;
    require_bound_second_interrupted_authorship(&state, input.second.message.as_str())?;
    Ok(state)
}

// The shared reader already proves the single request's real scope, stored
// key, timing and shape. Keep the post-check strict about authored content.
fn require_bound_second_interrupted_authorship(state: &ThreadState, message: &str) -> Stored<()> {
    if !matches!(state.messages.as_slice(), [prompt]
        if prompt["role"] == "user" && prompt["id"].as_str() == Some(message))
        || !matches!(state.turn_items.as_slice(), [user, request]
            if user["type"] == "user_message" && user["messageId"].as_str() == Some(message)
                && request["type"] == "run_interrupt_request")
    {
        return Err(refused());
    }
    Ok(())
}

/// Only the sealed launch owner can supply its immutable admissions and live
/// native binding. Its caller must separately prove the current delivery
/// claim/ACK before terminal ingestion in the same immediate transaction.
pub(super) struct LaunchTerminalEvidence<'a> {
    pub launch: &'a CommandId,
    pub launch_sequence: i64,
    pub release: &'a CommandId,
    pub release_sequence: i64,
    pub user: &'a Value,
    pub preparation: &'a Value,
    pub binding: &'a BoundAcpStart,
}

pub(super) struct LaunchTerminalItems {
    state: ThreadState,
}

impl LaunchTerminalItems {
    pub(super) fn matches(&self, state: &ThreadState) -> bool {
        self.state == *state
    }

    pub(super) fn preparation(&self) -> &Value {
        &self.state.turn_items[1]
    }
}

/// Load the actual completed native turn and all three terminal items. The
/// proof authorizes only the one retained preparation item, not other commands.
pub(super) fn load_launched_completion_snapshot(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    evidence: &LaunchTerminalEvidence<'_>,
) -> Stored<(ThreadState, LaunchTerminalItems)> {
    prove_launch_receipts(tx, scope, evidence)?;
    let state = load_ordinary_terminal_snapshot(
        tx,
        scope,
        TerminalPhase::Completed,
        TerminalHistory::Launch(evidence),
    )?;
    let reply = format!("acp-text-reply:{}", scope.provider_turn);
    let user_id = str_field(evidence.user, "messageId").ok_or_else(refused)?;
    let proof = prove_launched_items(
        &state,
        evidence.user,
        evidence.preparation,
        user_id,
        &reply,
        scope.provider_turn.as_str(),
    )?;
    let count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1",
        [scope.thread.as_str()],
        |row| row.get(0),
    )?;
    if count != 3 {
        return Err(refused());
    }
    for item in &proof.state.turn_items {
        let id = str_field(item, "id").ok_or_else(refused)?;
        let stored: String = tx.query_row(
            "SELECT i.payload_json FROM orchestration_v2_projection_turn_items i
             JOIN orchestration_v2_turn_item_positions p USING(thread_id,turn_item_id,ordinal)
             WHERE i.thread_id=?1 AND i.turn_item_id=?2 AND i.ordinal=?3
               AND i.type=?4 AND i.status='completed' AND octet_length(i.payload_json)<=?5",
            params![
                scope.thread.as_str(),
                id,
                item["ordinal"].as_i64(),
                str_field(item, "type"),
                ROW_BYTES
            ],
            |row| row.get(0),
        )?;
        if serde_json::from_str::<Value>(&stored).map_err(|_| refused())? != *item {
            return Err(refused());
        }
    }
    Ok((state, proof))
}

fn prove_launch_receipts(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    e: &LaunchTerminalEvidence<'_>,
) -> Stored<()> {
    if e.launch_sequence <= 0
        || e.release_sequence <= e.launch_sequence
        || e.release_sequence > 9_007_199_254_740_991
        || e.release.as_str() != format!("{}:release", e.launch)
        || e.binding.thread() != scope.thread
        || e.binding.instance() != scope.instance
        || e.binding.provider_thread() != scope.provider_thread
    {
        return Err(refused());
    }
    let receipts = ReceiptStore::on_connection(tx);
    for (cmd, seq, version, kind, terminal, item) in [
        (
            e.launch,
            e.launch_sequence,
            7,
            "thread.create",
            "turn-item.updated",
            e.user,
        ),
        (
            e.release,
            e.release_sequence,
            11,
            "prepared-run.release",
            "run.updated",
            e.preparation,
        ),
    ] {
        let receipt = receipts.get(cmd.as_str())?.ok_or_else(refused)?;
        if receipt.aggregate_kind != Aggregate::Thread
            || receipt.aggregate_id != scope.thread.as_str()
            || receipt.command_type != kind
            || receipt.result_sequence != seq
            || receipt.status != "accepted"
            || receipt.error.is_some()
        {
            return Err(refused());
        }
        let terminal_exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM orchestration_events WHERE sequence=?1 AND stream_version=?2
             AND event_type=?3 AND stream_id=?4 AND aggregate_kind='thread' AND actor_kind='server'
             AND application_event_version=2 AND command_id=?5 AND correlation_id=?5
             AND causation_event_id IS NULL AND occurred_at=?6)",
            params![seq,version,terminal,scope.thread.as_str(),cmd.as_str(),receipt.accepted_at],
            |row| row.get(0),
        )?;
        if !terminal_exists {
            return Err(refused());
        }
        let payload: String = tx.query_row(
            "SELECT payload_json FROM orchestration_events WHERE stream_version=?1
             AND event_type='turn-item.updated' AND stream_id=?2 AND aggregate_kind='thread'
             AND actor_kind='server' AND application_event_version=2
             AND command_id=?3 AND correlation_id=?3 AND causation_event_id IS NULL
             AND occurred_at=?4 AND sequence<?5 AND octet_length(payload_json)<=?6",
            params![
                version - 1,
                scope.thread.as_str(),
                cmd.as_str(),
                receipt.accepted_at,
                seq,
                ROW_BYTES
            ],
            |row| row.get(0),
        )?;
        if serde_json::from_str::<Value>(&payload).map_err(|_| refused())? != *item {
            return Err(refused());
        }
    }
    Ok(())
}

fn prove_launched_items(
    state: &ThreadState,
    expected_user: &Value,
    expected_preparation: &Value,
    user_id: &str,
    reply: &str,
    turn: &str,
) -> Stored<LaunchTerminalItems> {
    if !matches!(state.turn_items.as_slice(), [user, prep, assistant]
        if user == expected_user && prep == expected_preparation
            && valid_launch_turn_items(user,prep,assistant, user_id,reply,turn))
        || !matches!(state.messages.as_slice(), [first, second]
            if (str_field(first,"id") == Some(user_id) && first["role"] == "user"
                && str_field(second,"id") == Some(reply) && second["role"] == "assistant")
            || (str_field(second,"id") == Some(user_id) && second["role"] == "user"
                && str_field(first,"id") == Some(reply) && first["role"] == "assistant"))
    {
        return Err(refused());
    }
    Ok(LaunchTerminalItems {
        state: state.clone(),
    })
}

fn valid_launch_turn_items(
    user: &Value,
    prep: &Value,
    assistant: &Value,
    user_id: &str,
    reply: &str,
    turn: &str,
) -> bool {
    user["ordinal"] == 1_000_001
        && user["type"] == "user_message"
        && user["messageId"] == user_id
        && user["status"] == "completed"
        && prep["ordinal"] == 1_000_002
        && prep["type"] == "command_execution"
        // The original release updates the display title, retaining its
        // original input. Compare the completed fact, not its preparing label.
        && prep["title"] == "Workspace ready"
        && prep["input"] == "Preparing workspace"
        && prep["output"] == "Workspace preparation completed."
        && prep["exitCode"] == 0
        && prep["status"] == "completed"
        && assistant["ordinal"] == 1_000_003
        && assistant["type"] == "assistant_message"
        && assistant["status"] == "completed"
        && assistant["phase"] == "final_answer"
        && assistant["providerTurnId"] == turn
        && assistant["messageId"] == reply
}

#[derive(Clone, Copy)]
enum TerminalHistory<'a> {
    Ordinary,
    Generated(&'a ProvedHistory),
    Wire(&'a ProvedHistory),
    Bound(&'a ProvedHistory, &'a BoundAcpStart),
    Launch(&'a LaunchTerminalEvidence<'a>),
}

impl<'a> TerminalHistory<'a> {
    fn proved(self) -> Option<&'a ProvedHistory> {
        match self {
            Self::Ordinary | Self::Launch(_) => None,
            Self::Generated(history) => Some(history),
            Self::Wire(history) | Self::Bound(history, _) => Some(history),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalPhase {
    Completed,
    Interrupted,
}

fn load_ordinary_terminal_snapshot(
    tx: &Transaction<'_>,
    scope: &RootCompletionScope<'_>,
    phase: TerminalPhase,
    fixture: TerminalHistory<'_>,
) -> Stored<ThreadState> {
    let history = fixture.proved();
    let thread = scope.thread.as_str();
    let run = scope.run.as_str();
    let attempt = scope.attempt.as_str();
    let node = scope.root_node.as_str();
    let provider_thread = scope.provider_thread.as_str();
    let turn = scope.provider_turn.as_str();
    let checkpoint = scope.checkpoint_scope.as_str();
    let instance = scope.instance.as_str();
    let driver = scope.driver;
    if phase == TerminalPhase::Interrupted && driver != "acp" {
        return Err(refused());
    }
    let args = params![
        thread,
        run,
        attempt,
        node,
        provider_thread,
        turn,
        checkpoint,
        instance,
        driver,
        ROW_BYTES
    ];
    if [
        thread,
        run,
        attempt,
        node,
        provider_thread,
        turn,
        checkpoint,
        instance,
        driver,
    ]
    .into_iter()
    .any(|id| !entity(id))
    {
        return Err(refused());
    }
    require_current_running_attempt(tx, scope.thread, scope.run, scope.attempt)?;

    // Inspect all structurally relevant keys, not only rows which already
    // satisfy the ordinary branch's filters. Therefore foreign side work,
    // pending records, and malformed linked rows cannot silently disappear.
    let unsupported: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM orchestration_v2_projection_subagents
             WHERE thread_id=?1 OR child_thread_id=?1 OR run_id=?2
                OR parent_node_id=?4 OR provider_thread_id=?5
           UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests
             WHERE thread_id=?1 OR node_id=?4 OR provider_turn_id=?6
           UNION ALL SELECT 1 FROM orchestration_v2_projection_context_handoffs
             WHERE thread_id=?1 OR target_run_id=?2 OR to_provider_thread_id=?5
           UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers
             WHERE source_thread_id=?1 OR target_thread_id=?1 OR target_run_id=?2
           UNION ALL SELECT 1 FROM orchestration_v2_projection_plans
             WHERE thread_id=?1 OR run_id=?2 OR node_id=?4
           UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoints
             WHERE thread_id=?1 OR run_id=?2 OR scope_id=?7 OR node_id=?4
         )",
        &args[..7],
        |row| row.get(0),
    )?;
    if unsupported {
        return Err(refused());
    }

    let mut reader = Reader {
        tx,
        args,
        read_bytes: 0,
        history,
    };
    let app = reader.one(
        "orchestration_v2_projection_threads",
        "thread_id",
        "thread_id=?1",
        "active_provider_thread_id=?5 AND provider_instance_id=?8
         AND archived_at IS NULL AND deleted_at IS NULL",
    )?;
    fields(
        &app,
        &[
            ("id", thread),
            ("activeProviderThreadId", provider_thread),
            ("providerInstanceId", instance),
        ],
    )?;
    if !null(&app, "archivedAt") || !null(&app, "deletedAt") {
        return Err(refused());
    }
    let updated = app
        .get("updatedAt")
        .and_then(Value::as_str)
        .filter(|time| time.ends_with('Z') && time.parse::<jiff::Timestamp>().is_ok())
        .ok_or_else(refused)?;
    let updated_at = Timestamp::new(updated);

    let root_run = reader.one(
        "orchestration_v2_projection_runs",
        "run_id",
        "thread_id=?1 OR run_id=?2 OR provider_thread_id=?5",
        "run_id=?2 AND thread_id=?1 AND provider_instance_id=?8 AND provider_thread_id=?5
         AND status='running' AND completed_at IS NULL",
    )?;
    fields(
        &root_run,
        &[
            ("id", run),
            ("threadId", thread),
            ("providerThreadId", provider_thread),
            ("activeAttemptId", attempt),
            ("rootNodeId", node),
            ("providerInstanceId", instance),
            ("status", "running"),
        ],
    )?;
    let root_attempt = reader.one(
        "orchestration_v2_projection_run_attempts", "attempt_id",
        "thread_id=?1 OR run_id=?2 OR attempt_id=?3 OR root_node_id=?4 OR provider_thread_id=?5 OR provider_turn_id=?6",
        "attempt_id=?3 AND run_id=?2 AND thread_id=?1 AND root_node_id=?4 AND provider_instance_id=?8
         AND provider_thread_id=?5 AND (provider_turn_id IS NULL OR provider_turn_id=?6)
         AND provider_turn_id IS CASE WHEN json_valid(payload_json)
             THEN json_extract(payload_json, '$.providerTurnId') END
         AND attempt_ordinal=1 AND status='running'",
    )?;
    fields(
        &root_attempt,
        &[
            ("id", attempt),
            ("runId", run),
            ("rootNodeId", node),
            ("providerThreadId", provider_thread),
            ("providerInstanceId", instance),
            ("reason", "initial"),
            ("status", "running"),
        ],
    )?;
    // Pinned ordinary starts keep this back-reference null even after the
    // provider-turn row exists. Accept only explicit null or the exact turn.
    if root_attempt["attemptOrdinal"].as_i64() != Some(1)
        || !bound_or_null(&root_attempt, "providerTurnId", turn)
    {
        return Err(refused());
    }
    let root_node = reader.one(
        "orchestration_v2_projection_nodes", "node_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4 OR root_node_id=?4 OR provider_thread_id=?5 OR provider_turn_id=?6",
        "node_id=?4 AND root_node_id=?4 AND thread_id=?1 AND run_id=?2 AND kind='root_turn'
         AND provider_thread_id=?5 AND (provider_turn_id IS NULL OR provider_turn_id=?6)
         AND provider_turn_id IS CASE WHEN json_valid(payload_json)
             THEN json_extract(payload_json, '$.providerTurnId') END
         AND status='running'
         AND parent_node_id IS NULL AND runtime_request_id IS NULL AND completed_at IS NULL",
    )?;
    fields(
        &root_node,
        &[
            ("id", node),
            ("rootNodeId", node),
            ("threadId", thread),
            ("runId", run),
            ("providerThreadId", provider_thread),
            ("kind", "root_turn"),
            ("status", "running"),
        ],
    )?;
    if ![&root_run, &root_attempt, &root_node]
        .into_iter()
        .all(|v| null(v, "completedAt"))
        || !bound_or_null(&root_node, "providerTurnId", turn)
        || !null(&root_node, "runtimeRequestId")
        || !null(&root_node, "parentNodeId")
    {
        return Err(refused());
    }

    let native = reader.one(
        "orchestration_v2_projection_provider_threads",
        "provider_thread_id",
        "thread_id=?1 OR owner_node_id=?4 OR provider_thread_id=?5",
        "provider_thread_id=?5 AND thread_id=?1 AND (owner_node_id IS NULL OR owner_node_id=?4)
         AND driver=?9 AND provider_instance_id=?8 AND status='active'",
    )?;
    fields(
        &native,
        &[
            ("id", provider_thread),
            ("appThreadId", thread),
            ("providerInstanceId", instance),
            ("driver", driver),
            ("status", "active"),
        ],
    )?;
    if !(null(&native, "ownerNodeId") || str_field(&native, "ownerNodeId") == Some(node))
        || native
            .get("pendingBackgroundTasks")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
    {
        return Err(refused());
    }
    let session_id = str_field(&native, "providerSessionId")
        .filter(|value| entity(value))
        .ok_or_else(refused)?;
    let denormalized_session: String = tx.query_row(
        "SELECT provider_session_id FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?1",
        [provider_thread], |row| row.get(0),
    )?;
    if denormalized_session != session_id {
        return Err(refused());
    }
    let provider_sessions = reader.read(
        "orchestration_v2_projection_provider_sessions", "provider_session_id",
        "thread_id=?1 OR provider_session_id IN (
           SELECT provider_session_id FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?5)",
        "provider_session_id IN (
           SELECT provider_session_id FROM orchestration_v2_projection_provider_threads WHERE provider_thread_id=?5)
         AND (thread_id IS NULL OR thread_id=?1) AND provider_instance_id=?8 AND driver=?9",
        1,
    )?;
    if let Some(session) = provider_sessions.first() {
        fields(
            session,
            &[
                ("id", session_id),
                ("driver", driver),
                ("providerInstanceId", instance),
            ],
        )?;
    }

    let interrupted_predicate = "provider_turn_id=?6 AND thread_id=?1 AND provider_thread_id=?5 AND node_id=?4
                 AND run_attempt_id=?3 AND ordinal=1 AND status='interrupted' AND completed_at IS NOT NULL
                 AND CASE WHEN json_valid(payload_json) THEN
                     json_extract(payload_json,'$.status')=status
                     AND NOT EXISTS (
                         SELECT 1 FROM json_each(payload_json)
                         WHERE key IN ('id','providerThreadId','nodeId','runAttemptId',
                                       'ordinal','startedAt','completedAt','status')
                         GROUP BY key HAVING COUNT(*)>1
                     )
                     AND json_extract(payload_json,'$.ordinal')=ordinal
                     AND json_extract(payload_json,'$.startedAt')=started_at
                     AND json_extract(payload_json,'$.completedAt')=completed_at
                 ELSE 0 END";
    let second_interrupted;
    let interrupted_predicate = if history.is_some() {
        second_interrupted = interrupted_predicate.replacen("ordinal=1", "ordinal=2", 1);
        second_interrupted.as_str()
    } else {
        interrupted_predicate
    };
    let completed_wire_predicate =
        "provider_turn_id=?6 AND thread_id=?1 AND provider_thread_id=?5 AND node_id=?4
         AND run_attempt_id=?3 AND ordinal=2 AND status='completed'
         AND typeof(started_at)='text' AND typeof(completed_at)='text'
         AND CASE WHEN json_valid(payload_json) THEN
             json_extract(payload_json,'$.status')=status
             AND json_extract(payload_json,'$.ordinal')=ordinal
             AND json_extract(payload_json,'$.startedAt')=started_at
             AND json_extract(payload_json,'$.completedAt')=completed_at
             AND NOT EXISTS (
                 SELECT 1 FROM json_each(payload_json)
                 GROUP BY key HAVING COUNT(*)>1
             )
         ELSE 0 END";
    let interrupted_wire_predicate =
        "provider_turn_id=?6 AND thread_id=?1 AND provider_thread_id=?5 AND node_id=?4
         AND run_attempt_id=?3 AND ordinal=2 AND status='interrupted'
         AND typeof(started_at)='text' AND typeof(completed_at)='text'
         AND CASE WHEN json_valid(payload_json) THEN
             json_extract(payload_json,'$.status')=status
             AND json_extract(payload_json,'$.ordinal')=ordinal
             AND json_extract(payload_json,'$.startedAt')=started_at
             AND json_extract(payload_json,'$.completedAt')=completed_at
             AND NOT EXISTS (
                 SELECT 1 FROM json_each(payload_json)
                 GROUP BY key HAVING COUNT(*)>1
             )
         ELSE 0 END";
    let completed_launch_predicate = completed_wire_predicate.replacen("ordinal=2", "ordinal=1", 1);
    let terminal = reader.one(
        "orchestration_v2_projection_provider_turns", "provider_turn_id",
        "thread_id=?1 OR node_id=?4 OR run_attempt_id=?3 OR provider_thread_id=?5 OR provider_turn_id=?6",
        match phase {
            TerminalPhase::Completed if matches!(fixture, TerminalHistory::Wire(_) | TerminalHistory::Bound(..)) => completed_wire_predicate,
            TerminalPhase::Completed if matches!(fixture, TerminalHistory::Launch(_)) => completed_launch_predicate.as_str(),
            TerminalPhase::Completed =>
                "provider_turn_id=?6 AND thread_id=?1 AND provider_thread_id=?5 AND node_id=?4
                 AND run_attempt_id=?3 AND status='completed' AND completed_at IS NOT NULL",
            TerminalPhase::Interrupted if matches!(fixture, TerminalHistory::Wire(_) | TerminalHistory::Bound(..)) => interrupted_wire_predicate,
            TerminalPhase::Interrupted => interrupted_predicate,
        },
    )?;
    fields(
        &terminal,
        &[
            ("id", turn),
            ("providerThreadId", provider_thread),
            ("nodeId", node),
            ("runAttemptId", attempt),
            (
                "status",
                match phase {
                    TerminalPhase::Completed => "completed",
                    TerminalPhase::Interrupted => "interrupted",
                },
            ),
        ],
    )?;

    if history.is_some() {
        let (native_thread_id, valid_turn) = match fixture {
            TerminalHistory::Ordinary | TerminalHistory::Launch(_) => return Err(refused()),
            TerminalHistory::Generated(_) => (
                thread.to_owned(),
                terminal["nativeTurnRef"]
                    == serde_json::json!({"driver":"acp","nativeId":turn,"strength":"strong"}),
            ),
            TerminalHistory::Wire(_) => (
                format!("wire-preview-native:{thread}"),
                terminal.get("nativeTurnRef") == Some(&Value::Null)
                    && turn == format!("acp-text-turn:{attempt}:2"),
            ),
            TerminalHistory::Bound(_, binding) => (
                binding.native_session().to_owned(),
                terminal.get("nativeTurnRef") == Some(&Value::Null)
                    && turn == format!("acp-text-turn:{attempt}:2")
                    && root_attempt["nativeThreadId"] == binding.native_session()
                    && bound_ready_session_matches(&provider_sessions, session_id, binding)
                    && null(&native, "ownerNodeId"),
            ),
        };
        let native_reference =
            serde_json::json!({"driver":"acp","nativeId":native_thread_id,"strength":"strong"});
        if root_run["ordinal"] != 2
            || terminal["ordinal"] != 2
            || !null(&app, "worktreePath")
            || !valid_turn
            || terminal["nativeThreadRef"] != native_reference
            || native["firstRunOrdinal"] != 1
            || native["lastRunOrdinal"] != 2
            || native["nativeThreadRef"] != native_reference
            || provider_sessions.len() != 1
            || provider_sessions[0]["status"] != "ready"
            || (!matches!(fixture, TerminalHistory::Bound(..))
                && (session_id != format!("fixture-project:provider-session:{thread}")
                    || provider_sessions[0]["cwd"] != "/fixture-not-executed"))
        {
            return Err(refused());
        }
    }

    if let TerminalHistory::Launch(e) = fixture {
        let native_ref = serde_json::json!({"driver":"acp","nativeId":e.binding.native_session(),"strength":"strong"});
        if driver != "acp"
            || root_run["ordinal"] != 1
            || terminal["ordinal"] != 1
            || root_run["workspacePreparation"] != serde_json::json!({"type":"root"})
            || turn != format!("acp-text-turn:{attempt}:1")
            || root_attempt["nativeThreadId"] != e.binding.native_session()
            || native["nativeThreadRef"] != native_ref
            || terminal["nativeThreadRef"] != native_ref
            || terminal.get("nativeTurnRef") != Some(&Value::Null)
            || !bound_ready_session_matches(&provider_sessions, session_id, e.binding)
        {
            return Err(refused());
        }
    }

    let capture_scope = reader.one(
        "orchestration_v2_projection_checkpoint_scopes",
        "scope_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4 OR provider_thread_id=?5 OR scope_id=?7",
        "scope_id=?7 AND thread_id=?1 AND run_id=?2 AND node_id=?4 AND provider_thread_id=?5
         AND parent_scope_id IS NULL AND kind='root_run' AND advances_app_run_count=1",
    )?;
    fields(
        &capture_scope,
        &[
            ("id", checkpoint),
            ("threadId", thread),
            ("runId", run),
            ("nodeId", node),
            ("providerThreadId", provider_thread),
            ("kind", "root_run"),
        ],
    )?;
    if !null(&capture_scope, "parentScopeId")
        || capture_scope["advancesAppRunCount"].as_bool() != Some(true)
        || (history.is_some()
            && (capture_scope["cwd"]
                != match fixture {
                    TerminalHistory::Bound(_, binding) => binding.cwd(),
                    _ => "/fixture-not-executed",
                }
                || capture_scope["ordinalWithinParent"] != 0))
    {
        return Err(refused());
    }

    if let TerminalHistory::Launch(e) = fixture
        && (capture_scope["cwd"] != e.binding.cwd() || capture_scope["ordinalWithinParent"] != 0)
    {
        return Err(refused());
    }

    let messages = reader.read(
        "orchestration_v2_projection_messages", "message_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4",
        "thread_id=?1 AND run_id=?2 AND node_id=?4 AND streaming=0 AND role IN ('user','assistant')",
        HISTORY_ROWS,
    )?;
    for message in &messages {
        fields(
            message,
            &[("threadId", thread), ("runId", run), ("nodeId", node)],
        )?;
        if !matches!(str_field(message, "role"), Some("user" | "assistant"))
            || message["streaming"].as_bool() != Some(false)
        {
            return Err(refused());
        }
    }
    let mut turn_items = reader.read(
        "orchestration_v2_projection_turn_items",
        "turn_item_id",
        "thread_id=?1 OR run_id=?2 OR node_id=?4 OR provider_thread_id=?5 OR provider_turn_id=?6",
        match phase {
            TerminalPhase::Completed if matches!(fixture, TerminalHistory::Launch(_)) => {
                "thread_id=?1 AND run_id=?2 AND node_id=?4 AND status='completed'
                 AND type IN ('user_message','command_execution','assistant_message')
                 AND parent_item_id IS NULL
                 AND (provider_thread_id IS NULL OR provider_thread_id=?5)
                 AND (provider_turn_id IS NULL OR provider_turn_id=?6)"
            }
            TerminalPhase::Completed => {
                "thread_id=?1 AND run_id=?2 AND node_id=?4 AND status='completed'
                 AND type IN ('user_message','assistant_message') AND parent_item_id IS NULL
                 AND (provider_thread_id IS NULL OR provider_thread_id=?5)
                 AND (provider_turn_id IS NULL OR provider_turn_id=?6)"
            }
            TerminalPhase::Interrupted => {
                "thread_id=?1 AND run_id=?2 AND node_id=?4 AND status='completed'
                 AND parent_item_id IS NULL
                 AND ((type IN ('user_message','assistant_message')
                       AND (provider_thread_id IS NULL OR provider_thread_id=?5)
                       AND (provider_turn_id IS NULL OR provider_turn_id=?6))
                   OR (type='run_interrupt_request'
                       AND provider_thread_id=?5 AND provider_turn_id=?6))
                 AND CASE WHEN json_valid(payload_json) THEN
                     json_extract(payload_json,'$.type')=type
                     AND json_extract(payload_json,'$.ordinal')=ordinal
                     AND json_extract(payload_json,'$.updatedAt')=updated_at
                     AND (type!='run_interrupt_request' OR
                          (SELECT COUNT(*) FROM json_each(payload_json))=16)
                 ELSE 0 END"
            }
        },
        HISTORY_ROWS,
    )?;
    let mut requests = 0;
    for item in &turn_items {
        fields(
            item,
            &[
                ("threadId", thread),
                ("runId", run),
                ("nodeId", node),
                ("status", "completed"),
            ],
        )?;
        match str_field(item, "type") {
            Some("user_message" | "assistant_message") => {}
            Some("command_execution") if matches!(fixture, TerminalHistory::Launch(e) if item == e.preparation) =>
                {}
            Some("run_interrupt_request") if phase == TerminalPhase::Interrupted => {
                requests += 1;
                validate_interrupt_request(item, run, provider_thread, turn, &terminal)?;
            }
            _ => return Err(refused()),
        }
        if item["ordinal"]
            .as_u64()
            .is_none_or(|n| n > 9_007_199_254_740_991)
        {
            return Err(refused());
        }
    }
    if phase == TerminalPhase::Interrupted && requests != 1 {
        return Err(refused());
    }
    turn_items.sort_by_key(|value| value["ordinal"].as_u64());
    if turn_items
        .windows(2)
        .any(|pair| pair[0]["ordinal"] == pair[1]["ordinal"])
    {
        return Err(refused());
    }

    Ok(ThreadState {
        thread: Some(app),
        runs: vec![root_run],
        attempts: vec![root_attempt],
        nodes: vec![root_node],
        provider_sessions,
        provider_threads: vec![native],
        provider_turns: vec![terminal],
        messages,
        turn_items,
        checkpoint_scopes: vec![capture_scope],
        updated_at,
        ..ThreadState::default()
    })
}

fn bound_ready_session_matches(sessions: &[Value], id: &str, binding: &BoundAcpStart) -> bool {
    id == binding.session().as_str()
        && matches!(sessions, [ready] if ready == binding.ready() && ready["cwd"] == binding.cwd())
}

fn validate_interrupt_request(
    item: &Value,
    run: &str,
    provider_thread: &str,
    turn: &str,
    terminal: &Value,
) -> Stored<()> {
    const MAX_REASON_BYTES: usize = 64 * 1024;
    let id = interrupt_request_id(run);
    let at = str_field(item, "updatedAt").ok_or_else(refused)?;
    let time = |value: &Value, key: &str| {
        str_field(value, key)
            .filter(|time| time.ends_with('Z'))
            .and_then(|time| time.parse::<jiff::Timestamp>().ok())
            .ok_or_else(refused)
    };
    fields(
        item,
        &[
            ("id", &id),
            ("providerThreadId", provider_thread),
            ("providerTurnId", turn),
            ("title", "Interrupt requested"),
            ("startedAt", at),
            ("completedAt", at),
        ],
    )?;
    let request_time = time(item, "updatedAt")?;
    if !item.as_object().is_some_and(|fields| fields.len() == 16)
        || !["nativeItemRef", "parentItemId"]
            .into_iter()
            .all(|key| null(item, key))
        || !item["ordinal"].as_u64().is_some_and(|ordinal| ordinal > 0)
        || !str_field(item, "message").is_some_and(|message| {
            message.len() <= MAX_REASON_BYTES
                && !message
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
        || request_time < time(terminal, "startedAt")?
        || request_time > time(terminal, "completedAt")?
    {
        return Err(refused());
    }
    Ok(())
}

fn interrupt_request_id(run: &str) -> String {
    use std::fmt::Write;
    let mut encoded = String::from("turn-item:run:");
    for byte in run.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            write!(&mut encoded, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
    encoded.push_str(":signal:interrupt-request");
    encoded
}

struct Reader<'a, 'b, 'c> {
    tx: &'a Transaction<'b>,
    args: &'c [&'c dyn ToSql],
    read_bytes: usize,
    history: Option<&'a ProvedHistory>,
}

impl Reader<'_, '_, '_> {
    fn one(&mut self, table: &str, key: &str, related: &str, exact: &str) -> Stored<Value> {
        self.read(table, key, related, exact, 1)?
            .pop()
            .ok_or_else(refused)
    }

    // The table/column/predicate fragments are private static call-site
    // constants. Every scoped value is bound. A mismatched related row
    // produces NULL, not disappearance; limit+1 detects truncation.
    fn read(
        &mut self,
        table: &str,
        key: &str,
        related: &str,
        exact: &str,
        limit: usize,
    ) -> Stored<Vec<Value>> {
        let omitted = self
            .history
            .map_or(&[][..], |history| history.omitted(table));
        // The historical row identities were proved on this same transaction.
        // All other related rows are still surfaced, even malformed siblings.
        let exclusion = if omitted.is_empty() {
            String::new()
        } else {
            let placeholders = (11..11 + omitted.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            format!(" AND {key} NOT IN ({placeholders})")
        };
        let sql = format!(
            "SELECT {key}, CASE WHEN typeof(payload_json)='text'
                 AND octet_length(payload_json)<=?10 AND ({exact}) THEN payload_json END
             FROM {table} WHERE ({related}){exclusion} LIMIT {}",
            limit + 1
        );
        let mut statement = self.tx.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(
            self.args
                .iter()
                .copied()
                .chain(omitted.iter().map(|id| id as &dyn ToSql)),
        ))?;
        let mut output = Vec::new();
        while let Some(row) = rows.next()? {
            if output.len() == limit {
                return Err(refused());
            }
            let id: String = row.get(0)?;
            let raw = row.get::<_, Option<String>>(1)?.ok_or_else(refused)?;
            self.read_bytes += raw.len();
            if self.read_bytes > SNAPSHOT_BYTES {
                return Err(refused());
            }
            let record: Value = serde_json::from_str(&raw).map_err(|_| refused())?;
            if !entity(&id) || str_field(&record, "id") != Some(id.as_str()) {
                return Err(refused());
            }
            output.push(record);
        }
        Ok(output)
    }
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn fields(value: &Value, expected: &[(&str, &str)]) -> Stored<()> {
    if expected
        .iter()
        .all(|(key, expected)| str_field(value, key) == Some(*expected))
    {
        Ok(())
    } else {
        Err(refused())
    }
}

fn null(value: &Value, key: &str) -> bool {
    value.get(key) == Some(&Value::Null)
}

fn bound_or_null(value: &Value, key: &str, expected: &str) -> bool {
    null(value, key) || str_field(value, key) == Some(expected)
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn refused() -> StoreError {
    StoreError("incomplete or unsupported root completion snapshot".into())
}

#[cfg(test)]
mod bound_second_interrupted_authorship_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn bound_second_interrupted_snapshot_keeps_only_prompt_and_interrupt_request() {
        let snapshot = ThreadState {
            messages: vec![json!({"id":"second-message","role":"user"})],
            turn_items: vec![
                json!({"type":"user_message","messageId":"second-message"}),
                json!({"type":"run_interrupt_request"}),
            ],
            ..ThreadState::default()
        };
        assert!(require_bound_second_interrupted_authorship(&snapshot, "second-message").is_ok());
        assert!(require_bound_second_interrupted_authorship(&snapshot, "first-message").is_err());

        let mut with_reply = snapshot.clone();
        with_reply
            .messages
            .push(json!({"id":"second-reply","role":"assistant"}));
        assert!(
            require_bound_second_interrupted_authorship(&with_reply, "second-message").is_err()
        );

        let mut no_request = snapshot.clone();
        no_request.turn_items.pop();
        assert!(
            require_bound_second_interrupted_authorship(&no_request, "second-message").is_err()
        );

        let mut wrong_prompt_item = snapshot;
        wrong_prompt_item.turn_items[0]["messageId"] = json!("first-message");
        assert!(
            require_bound_second_interrupted_authorship(&wrong_prompt_item, "second-message")
                .is_err()
        );
    }
}

#[cfg(test)]
mod launched_timeline_tests {
    use super::{ThreadState, prove_launched_items};
    use serde_json::json;

    #[test]
    fn launched_terminal_timeline_retains_only_exact_preparation_at_pinned_ordinals() {
        let user = json!({"ordinal":1_000_001,"type":"user_message","status":"completed","messageId":"prompt"});
        let prep = json!({"ordinal":1_000_002,"type":"command_execution","status":"completed",
            "title":"Workspace ready","input":"Preparing workspace",
            "output":"Workspace preparation completed.","exitCode":0});
        let assistant = json!({"ordinal":1_000_003,"type":"assistant_message","status":"completed",
            "phase":"final_answer","providerTurnId":"turn","messageId":"reply"});
        let original = ThreadState {
            turn_items: vec![user.clone(), prep.clone(), assistant],
            messages: vec![
                json!({"id":"prompt","role":"user"}),
                json!({"id":"reply","role":"assistant"}),
            ],
            ..Default::default()
        };
        let prove = |state: &ThreadState| {
            prove_launched_items(state, &user, &prep, "prompt", "reply", "turn")
        };
        let evidence = prove(&original).unwrap();
        assert_eq!(evidence.preparation(), &prep);
        assert!(evidence.matches(&original));
        // Matching injected evidence alone cannot redefine the required
        // original completed preparation shape.
        for (field, value) in [
            ("title", json!("Preparing workspace")),
            ("output", json!("Not prepared")),
            ("exitCode", json!(1)),
        ] {
            let mut wrong = original.clone();
            wrong.turn_items[1][field] = value;
            assert!(
                prove_launched_items(
                    &wrong,
                    &user,
                    &wrong.turn_items[1],
                    "prompt",
                    "reply",
                    "turn",
                )
                .is_err()
            );
        }
        let mut wrong = original.clone();
        wrong.turn_items[1]["input"] = json!("Not the original workspace preparation");
        assert!(prove(&wrong).is_err());
        assert!(!evidence.matches(&wrong));
        wrong = original.clone();
        wrong.turn_items[2]["ordinal"] = json!(1_000_004);
        assert!(prove(&wrong).is_err());
        wrong = original.clone();
        wrong.turn_items[2]["providerTurnId"] = json!("different");
        assert!(prove(&wrong).is_err());
        wrong.turn_items = original.turn_items[..2].into();
        assert!(prove(&wrong).is_err());
    }
}
