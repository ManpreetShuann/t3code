//! Original thread-history page shape for a proved, terminal bound ACP
//! first send. This is a read-only local timeline slice, not an RPC or
//! cursor implementation. Unsupported history is never silently truncated.

use rusqlite::{Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};

use super::{
    bound_acp_native_history::BoundAcpNativeHistoryScope,
    bound_acp_start::BoundAcpStart,
    command::ServerCommand,
    first_send::FirstSendIds,
    first_send_sqlite::{FirstSendOutcome, FirstSendRequest, read_scoped_first_send_outcome},
    ids::{ProjectId, ThreadId, TurnItemId},
    ordinary_text_dispatch::bind_ordinary_text_dispatch,
};

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const MAX_ITEM_BYTES: i64 = 512 * 1024;

#[derive(PartialEq, Eq)]
pub enum BoundAcpOriginalHistory {
    Absent,
    Pending,
    /// Stop can create other original timeline kinds. This slice cannot
    /// prove their visibility, and must not return a user-only page.
    Interrupted,
    Completed(Box<BoundAcpOriginalHistoryPage>),
}

impl std::fmt::Debug for BoundAcpOriginalHistory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Absent => "Absent",
            Self::Pending => "Pending",
            Self::Interrupted => "Interrupted",
            Self::Completed(_) => "Completed",
        })
    }
}

/// Matches the pinned OrchestrationV2ThreadHistoryPage for a complete local
/// timeline without subagents, a detached gap, an ID table or an older page.
#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundAcpOriginalHistoryPage {
    pub snapshot_sequence: u64,
    pub items: [BoundAcpOriginalHistoryItem; 2],
    pub next_cursor: Option<String>,
    pub has_more_history: bool,
}

#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundAcpOriginalHistoryItem {
    pub position: u64,
    pub visibility: &'static str,
    pub source_thread_id: ThreadId,
    pub source_item_id: TurnItemId,
    pub item: Value,
}

/// Actor-only view of two naturally completed pairs. The first-Send
/// bounded reader still owns its original fixed two-item page.
pub struct BoundAcpOriginalTwoTurnPage {
    pub snapshot_sequence: u64,
    pub items: [BoundAcpOriginalHistoryItem; 4],
}

pub fn read_bound_acp_original_history(
    store: &Store,
    scope: BoundAcpNativeHistoryScope<'_>,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<BoundAcpOriginalHistory> {
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| conflict())?;
    let result = read_bound_acp_original_history_in(store, &tx, scope, binding, command, request)?;
    tx.commit().map_err(|_| conflict())?;
    Ok(result)
}

/// Read the exact page and watermark inside a sibling reader's SQLite
/// snapshot. The receipt and EventStore readers use the Store's connection,
/// so reject a transaction from any other connection.
pub(super) fn read_bound_acp_original_history_in(
    store: &Store,
    tx: &Transaction<'_>,
    scope: BoundAcpNativeHistoryScope<'_>,
    binding: &BoundAcpStart,
    command: &ServerCommand,
    request: FirstSendRequest<'_>,
) -> Stored<BoundAcpOriginalHistory> {
    let ids = request.target;
    let message = request.message;
    if !std::ptr::eq(store.connection(), &**tx)
        || tx.is_autocommit()
        || scope.project != binding.project()
        || scope.thread != binding.thread()
        || scope.thread != request.thread
        || scope.thread != command.thread_id()
        || scope.command != command.command_id()
        || ids.instance != binding.instance()
        || ids.provider_thread != binding.provider_thread()
        || request.provider_template != binding.idle()
    {
        return Err(conflict());
    }
    let dispatch =
        bind_ordinary_text_dispatch(command, scope.thread, message).map_err(|_| conflict())?;
    require_local_root(tx, scope.project, scope.thread)?;
    Ok(
        match read_scoped_first_send_outcome(store, scope.project, command, request)
            .map_err(|_| conflict())?
        {
            None => BoundAcpOriginalHistory::Absent,
            Some(FirstSendOutcome::Pending) => BoundAcpOriginalHistory::Pending,
            Some(FirstSendOutcome::Interrupted) => BoundAcpOriginalHistory::Interrupted,
            Some(FirstSendOutcome::Completed {
                reply,
                completed_at,
            }) => {
                let (turn, reply_id, started) =
                    completed_wire_turn(tx, binding, ids, &completed_at)?;
                let snapshot_sequence =
                    EventStore::new(store).latest_agent_sequence(Some(scope.thread.as_str()))?;
                let snapshot_sequence = safe_positive(snapshot_sequence)?;
                let group = LocalItems::read(tx, scope.thread)?;
                let user = group.user;
                let authored = json!({
                    "id": user.id, "threadId":scope.thread, "runId":ids.run, "nodeId":ids.root,
                    "providerThreadId":ids.provider_thread, "providerTurnId":null, "nativeItemRef":null,
                    "parentItemId":null, "ordinal":user.ordinal, "status":"completed", "title":null,
                    "startedAt":user.updated_at, "completedAt":user.updated_at, "updatedAt":user.updated_at,
                    "type":"user_message", "messageId":message, "inputIntent":"turn_start",
                    "text":dispatch.text(), "attachments":[], "createdBy":"user",
                    "creationSource":dispatch.source().as_str()
                });
                let assistant = group.assistant;
                let final_item = json!({
                    "id":assistant.id, "threadId":scope.thread, "runId":ids.run, "nodeId":ids.root,
                    "providerThreadId":ids.provider_thread, "providerTurnId":turn, "nativeItemRef":null,
                    "parentItemId":null, "ordinal":assistant.ordinal, "status":"completed", "title":null,
                    "startedAt":started, "completedAt":completed_at, "updatedAt":completed_at,
                    "type":"assistant_message", "phase":"final_answer", "messageId":reply_id,
                    "text":reply, "attachments":[], "streaming":false
                });
                if user.id != item_id_for_message(message.as_str())
                    || assistant.id != item_id_for_message(&reply_id)
                    || user.ordinal != 1
                    || assistant.ordinal <= user.ordinal
                    || !ordered_times(&[&user.updated_at, &started, &completed_at])
                    || assistant.updated_at != completed_at
                    || !user.matches_projection(ids, None, &authored)
                    || !assistant.matches_projection(ids, Some(&turn), &final_item)
                {
                    return Err(conflict());
                }
                require_no_extra_positions(tx, scope.thread, &user, &assistant)?;
                let user_sequence =
                    user.require_event(tx, scope.thread, ids, Some(scope.command.as_str()))?;
                let assistant_sequence = assistant.require_event(tx, scope.thread, ids, None)?;
                if user_sequence >= assistant_sequence || assistant_sequence > snapshot_sequence {
                    return Err(conflict());
                }
                BoundAcpOriginalHistory::Completed(Box::new(BoundAcpOriginalHistoryPage {
                    snapshot_sequence,
                    items: [
                        user.into_original(scope.thread, 0),
                        assistant.into_original(scope.thread, 1),
                    ],
                    next_cursor: None,
                    has_more_history: false,
                }))
            }
        },
    )
}

pub(super) fn require_local_root(
    tx: &Transaction<'_>,
    project: &ProjectId,
    thread: &ThreadId,
) -> Stored<()> {
    let thread = thread.as_str();
    let raw: String = tx
        .query_row(
            "SELECT t.payload_json
         FROM orchestration_v2_projection_threads AS t
         JOIN projection_projects AS p ON p.project_id=t.project_id
         WHERE t.thread_id=?1 AND t.project_id=?2 AND p.archived_at IS NULL AND p.deleted_at IS NULL
           AND t.fork_run_ids_json IS NULL
           AND typeof(t.payload_json)='text' AND octet_length(t.payload_json)<=131072",
            params![thread, project.as_str()],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    let value: Value = serde_json::from_str(&raw).map_err(|_| conflict())?;
    let empty = |record: &Value, key: &str| record.get(key).is_none_or(Value::is_null);
    if !value.is_object()
        || value.get("forkedFrom") != Some(&Value::Null)
        || ["delegatedFrom", "handoff", "linkOrigin", "workflowRun"]
            .into_iter()
            .any(|key| !empty(&value, key))
        || value.get("lineage").is_some_and(|lineage| {
            lineage["rootThreadId"].as_str() != Some(thread)
                || lineage.get("parentThreadId") != Some(&Value::Null)
                || lineage.get("relationshipToParent") != Some(&Value::Null)
                || !empty(lineage, "sideChat")
        })
        || value
            .get("historyOrigin")
            .is_some_and(|v| v.as_str() != Some("native"))
    {
        return Err(conflict());
    }
    Ok(())
}

fn completed_wire_turn(
    tx: &Transaction<'_>,
    binding: &BoundAcpStart,
    ids: FirstSendIds<'_>,
    completed: &str,
) -> Stored<(String, String, String)> {
    let turn = format!("acp-text-turn:{}:1", ids.attempt);
    let reply = format!("acp-text-reply:{turn}");
    let started: String = tx.query_row(
        "SELECT t.started_at FROM orchestration_v2_projection_provider_turns AS t
         JOIN orchestration_v2_projection_provider_threads AS p
           ON p.thread_id=t.thread_id AND p.provider_thread_id=t.provider_thread_id
         JOIN orchestration_v2_projection_messages AS m
           ON m.thread_id=t.thread_id AND m.node_id=t.node_id AND m.created_at=t.started_at
         JOIN orchestration_v2_projection_checkpoint_scopes AS c
           ON c.thread_id=t.thread_id AND c.node_id=t.node_id AND c.run_id=m.run_id
         WHERE t.provider_turn_id=?1 AND t.thread_id=?2 AND t.run_attempt_id=?3 AND t.node_id=?4
           AND t.provider_thread_id=?5 AND t.ordinal=1 AND t.status='completed' AND t.completed_at=?6
           AND p.driver='acp' AND p.provider_instance_id=?7 AND p.provider_session_id=?8
           AND m.message_id=?9 AND m.run_id=?10 AND m.role='assistant' AND m.streaming=0
           AND m.updated_at=?6 AND c.scope_id=?11 AND c.provider_thread_id=?5
           AND CASE WHEN typeof(t.payload_json)='text' AND octet_length(t.payload_json)<=131072
                         AND json_valid(t.payload_json)
                    THEN json_extract(t.payload_json,'$.nativeThreadRef.nativeId')=?12
                         AND json_extract(t.payload_json,'$.nativeThreadRef.driver')='acp'
                         AND json_extract(t.payload_json,'$.nativeThreadRef.strength')='strong'
                         AND json_type(t.payload_json,'$.nativeTurnRef')='null'
                    ELSE 0 END
           AND CASE WHEN typeof(c.payload_json)='text' AND octet_length(c.payload_json)<=131072
                         AND json_valid(c.payload_json)
                    THEN json_extract(c.payload_json,'$.cwd')=?13 ELSE 0 END",
        params![turn, binding.thread().as_str(), ids.attempt.as_str(), ids.root.as_str(),
            binding.provider_thread().as_str(), completed, binding.instance().as_str(),
            binding.session().as_str(), reply, ids.run.as_str(), ids.checkpoint_scope.as_str(),
            binding.native_session(), binding.cwd()],
        |row| row.get(0),
    ).map_err(|_| conflict())?;
    if !is_utc(&started) || !is_utc(completed) {
        return Err(conflict());
    }
    Ok((turn, reply, started))
}

struct LocalItems {
    user: LocalItem,
    assistant: LocalItem,
}

struct LocalItem {
    id: String,
    run: String,
    node: String,
    provider_thread: String,
    provider_turn: Option<String>,
    ordinal: u64,
    kind: String,
    updated_at: String,
    encoded: String,
    payload: Value,
}

impl LocalItems {
    fn read(tx: &Transaction<'_>, thread: &ThreadId) -> Stored<Self> {
        let mut query = tx.prepare(
            "SELECT turn_item_id,run_id,node_id,provider_thread_id,provider_turn_id,
                    ordinal,type,updated_at,
                    CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?2
                              AND parent_item_id IS NULL AND status='completed' AND inline_work_output=0
                         THEN payload_json END
             FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
             ORDER BY ordinal,turn_item_id LIMIT 3",
        ).map_err(|_| conflict())?;
        let mut rows = query
            .query(params![thread.as_str(), MAX_ITEM_BYTES])
            .map_err(|_| conflict())?;
        let mut next = || -> Stored<LocalItem> {
            let row = rows.next().map_err(|_| conflict())?.ok_or_else(conflict)?;
            let encoded: String = row.get(8).map_err(|_| conflict())?;
            let payload: Value = serde_json::from_str(&encoded).map_err(|_| conflict())?;
            // Both writers serialize these bounded JSON records from Value.
            // A noncanonical stored blob is not their exact event fact.
            let canonical = payload.to_string();
            if canonical != encoded {
                return Err(conflict());
            }
            Ok(LocalItem {
                id: row.get(0).map_err(|_| conflict())?,
                run: row.get(1).map_err(|_| conflict())?,
                node: row.get(2).map_err(|_| conflict())?,
                provider_thread: row.get(3).map_err(|_| conflict())?,
                provider_turn: row.get(4).map_err(|_| conflict())?,
                ordinal: safe_positive(row.get(5).map_err(|_| conflict())?)?,
                kind: row.get(6).map_err(|_| conflict())?,
                updated_at: row.get(7).map_err(|_| conflict())?,
                payload,
                encoded,
            })
        };
        let user = next()?;
        let assistant = next()?;
        if user.kind != "user_message"
            || assistant.kind != "assistant_message"
            || rows.next().map_err(|_| conflict())?.is_some()
        {
            return Err(conflict());
        }
        Ok(Self { user, assistant })
    }
}

impl LocalItem {
    fn matches_projection(
        &self,
        ids: FirstSendIds<'_>,
        turn: Option<&str>,
        expected: &Value,
    ) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 4096
            && self.id.trim() == self.id
            && !self.id.chars().any(char::is_control)
            && self.run == ids.run.as_str()
            && self.node == ids.root.as_str()
            && self.provider_thread == ids.provider_thread.as_str()
            && self.provider_turn.as_deref() == turn
            && &self.payload == expected
    }

    fn require_event(
        &self,
        tx: &Transaction<'_>,
        thread: &ThreadId,
        ids: FirstSendIds<'_>,
        command: Option<&str>,
    ) -> Stored<u64> {
        // The event log and indexed item are both required. Read a bounded
        // suffix of this exact thread; old or pruned/unproved history cannot
        // be advertised as a complete page through this first-Send slice.
        let mut query = tx
            .prepare(
                "SELECT sequence FROM (
                SELECT sequence,occurred_at,event_type,command_id,payload_json,metadata_json
                FROM orchestration_events INDEXED BY idx_orchestration_events_agent_stream_sequence
                WHERE application_event_version=2 AND aggregate_kind='thread' AND stream_id=?1
                ORDER BY sequence DESC LIMIT 64
             )
             WHERE event_type='turn-item.updated' AND command_id IS ?2 AND occurred_at=?3
               AND payload_json=?4
               AND CASE WHEN typeof(metadata_json)='text' AND octet_length(metadata_json)<=16384
                             AND json_valid(metadata_json)
                        THEN json_extract(metadata_json,'$.runId')=?5
                             AND json_extract(metadata_json,'$.nodeId')=?6
                             AND json_extract(metadata_json,'$.providerInstanceId')=?7
                        ELSE 0 END
             LIMIT 2",
            )
            .map_err(|_| conflict())?;
        let mut rows = query
            .query(params![
                thread.as_str(),
                command,
                self.updated_at,
                self.encoded,
                ids.run.as_str(),
                ids.root.as_str(),
                ids.instance.as_str()
            ])
            .map_err(|_| conflict())?;
        let row = rows.next().map_err(|_| conflict())?.ok_or_else(conflict)?;
        let sequence = safe_positive(row.get(0).map_err(|_| conflict())?)?;
        if rows.next().map_err(|_| conflict())?.is_some() {
            return Err(conflict());
        }
        Ok(sequence)
    }

    fn into_original(self, thread: &ThreadId, position: u64) -> BoundAcpOriginalHistoryItem {
        BoundAcpOriginalHistoryItem {
            position,
            visibility: "local",
            source_thread_id: thread.clone(),
            source_item_id: TurnItemId::new(self.id),
            item: self.payload,
        }
    }
}

fn safe_positive(value: i64) -> Stored<u64> {
    u64::try_from(value)
        .ok()
        .filter(|v| (1..=MAX_SAFE_INTEGER).contains(v))
        .ok_or_else(conflict)
}

fn is_utc(value: &str) -> bool {
    value.ends_with('Z') && value.parse::<jiff::Timestamp>().is_ok()
}

fn ordered_times(values: &[&str]) -> bool {
    let mut previous = None;
    for value in values {
        if !value.ends_with('Z') {
            return false;
        }
        let Ok(time) = value.parse::<jiff::Timestamp>() else {
            return false;
        };
        if previous.is_some_and(|prior| prior > time) {
            return false;
        }
        previous = Some(time);
    }
    true
}

fn require_no_extra_positions(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    user: &LocalItem,
    assistant: &LocalItem,
) -> Stored<()> {
    let extra: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
             AND NOT ((turn_item_id=?2 AND ordinal=?3) OR (turn_item_id=?4 AND ordinal=?5)))",
            params![
                thread.as_str(),
                user.id,
                user.ordinal,
                assistant.id,
                assistant.ordinal
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if extra {
        return Err(conflict());
    }
    Ok(())
}

// Use the same pinned encodeURIComponent identity rule as the two writers.
// This is only a proof against a forged row; the page returns the stored ID.
fn item_id_for_message(message: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut id = String::from("turn-item:message:");
    for byte in message.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            id.push(char::from(byte));
        } else {
            id.push('%');
            id.push(char::from(HEX[usize::from(byte >> 4)]));
            id.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    id
}

fn conflict() -> StoreError {
    StoreError("bound ACP original history scope conflict".into())
}
