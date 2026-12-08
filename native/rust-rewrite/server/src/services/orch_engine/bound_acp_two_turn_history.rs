//! Exact read of two completed user/assistant pairs on one still owned ACP
//! binding. Both shapes share one snapshot. No transport, cursor, or synthetic rows.

use rusqlite::{Transaction, params};
use serde::Serialize;
use serde_json::Value;

use crate::services::orchestration::{
    db::{Store, StoreError, Stored},
    events::EventStore,
};

use super::{
    bound_acp_continuation_proof::{BoundAcpContinuationInput, require_bound_predecessor_terminal},
    bound_acp_original_history::{
        BoundAcpOriginalHistoryItem, BoundAcpOriginalTwoTurnPage, require_local_root,
    },
    command::ServerCommand,
    command_replay_sqlite::read_early_thread_replay,
    first_send::FirstSendIds,
    first_send_sqlite::{FirstSendOutcome, project_bound_send_outcome},
    ids::{CommandId, MessageId, ThreadId, TurnItemId},
    ordinary_text_dispatch::{OrdinaryTextDispatch, bind_ordinary_text_dispatch},
};

const MAX_BYTES: i64 = 512 * 1024;
const MAX_SAFE: u64 = 9_007_199_254_740_991;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundAcpTwoTurnHistory {
    pub snapshot_sequence: u64,
    pub turns: [BoundAcpTwoTurn; 2],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundAcpTwoTurn {
    pub ordinal: u64,
    pub command_id: CommandId,
    pub user_message_id: MessageId,
    pub assistant_message_id: MessageId,
    pub user_item_id: TurnItemId,
    pub assistant_item_id: TurnItemId,
    pub user_item_ordinal: u64,
    pub assistant_item_ordinal: u64,
    pub text: String,
    pub reply: String,
    pub completed_at: String,
}

pub fn read_bound_acp_two_turn_history(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
) -> Stored<BoundAcpTwoTurnHistory> {
    Ok(read_proved_pair(store, input, false)?.0)
}

/// Read the original visible envelope for the same proved, finished pairs.
/// The returned payloads are exact stored TurnItems, not inferred messages.
pub fn read_bound_acp_two_turn_original_history(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
) -> Stored<BoundAcpOriginalTwoTurnPage> {
    let (proved, items) = read_proved_pair(store, input, true)?;
    let [user_one, assistant_one, user_two, assistant_two] = items;
    let thread = input.binding.thread();
    Ok(BoundAcpOriginalTwoTurnPage {
        snapshot_sequence: proved.snapshot_sequence,
        items: [
            user_one.into_original(thread, 0),
            assistant_one.into_original(thread, 1),
            user_two.into_original(thread, 2),
            assistant_two.into_original(thread, 3),
        ],
    })
}

fn read_proved_pair(
    store: &Store,
    input: &BoundAcpContinuationInput<'_>,
    original: bool,
) -> Stored<(BoundAcpTwoTurnHistory, [Item; 4])> {
    let b = input.binding;
    let first = &input.first;
    let second = &input.second;
    let a = first.target;
    let z = second.target;
    if second.project != b.project()
        || second.thread != b.thread()
        || second.prior_ordinal != 1
        || second.prior_run != a.run
        || z.instance != b.instance()
        || z.provider_thread != b.provider_thread()
        || first.model != second.model
        || a.run == z.run
        || a.root == z.root
        || a.attempt == z.attempt
        || a.checkpoint_scope == z.checkpoint_scope
        || first.message == second.message
        || input.first_command.command_id() == input.second_command.command_id()
        || input.second_command.thread_id() != b.thread()
    {
        return Err(refused());
    }
    let tx = store
        .connection()
        .unchecked_transaction()
        .map_err(|_| refused())?;
    if original {
        require_local_root(&tx, b.project(), b.thread())?;
    }
    let first_completed =
        require_bound_predecessor_terminal(store, &tx, b, input.first_command, first, input.live)?;
    let first_dispatch =
        bind_ordinary_text_dispatch(input.first_command, b.thread(), first.message)
            .map_err(|_| refused())?;
    let second_dispatch =
        bind_ordinary_text_dispatch(input.second_command, b.thread(), second.message)
            .map_err(|_| refused())?;
    let exact: bool = tx.query_row(
        "SELECT
           (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 LIMIT 3))=2
           AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1 LIMIT 3))=2
           AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1 LIMIT 5))=4
           AND (SELECT count(*) FROM (SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 LIMIT 5))=4
           AND EXISTS (SELECT 1 FROM orchestration_v2_projection_provider_threads
                       WHERE thread_id=?1 AND provider_thread_id=?2 AND status='idle'
                         AND first_run_ordinal=1 AND last_run_ordinal=2)",
        params![b.thread().as_str(), b.provider_thread().as_str()], |row| row.get(0),
    ).map_err(|_| refused())?;
    if !exact {
        return Err(refused());
    }
    let ctx = ReadContext {
        store,
        tx: &tx,
        input,
    };
    let CompletedPair {
        turn: one,
        items: [user_one, assistant_one],
        sequences: one_sequences,
    } = ctx.completed(input.first_command, &first_dispatch, a, 1)?;
    let CompletedPair {
        turn: two,
        items: [user_two, assistant_two],
        sequences: two_sequences,
    } = ctx.completed(input.second_command, &second_dispatch, z, 2)?;
    if one.completed_at != first_completed
        || one.assistant_item_ordinal >= two.user_item_ordinal
        || parsed(&one.completed_at)? > parsed(second.accepted_at.as_str())?
        || parsed(second.accepted_at.as_str())? > parsed(&two.completed_at)?
    {
        return Err(refused());
    }
    let snapshot_sequence =
        u64::try_from(EventStore::new(store).latest_agent_sequence(Some(b.thread().as_str()))?)
            .ok()
            .filter(|n| (1..=MAX_SAFE).contains(n))
            .ok_or_else(refused)?;
    let items = [user_one, assistant_one, user_two, assistant_two];
    if original {
        let [authored_one, final_one] = one_sequences;
        let [authored_two, final_two] = two_sequences;
        if !(0 < authored_one
            && authored_one < final_one
            && final_one < authored_two
            && authored_two < final_two
            && final_two <= snapshot_sequence)
            || items[0].ordinal != 1
            || !items.iter().all(Item::has_exact_original_fields)
            || !exact_original_positions(&tx, b.thread(), &items)?
        {
            return Err(refused());
        }
    }
    tx.commit().map_err(|_| refused())?;
    Ok((
        BoundAcpTwoTurnHistory {
            snapshot_sequence,
            turns: [one, two],
        },
        items,
    ))
}

struct CompletedPair {
    turn: BoundAcpTwoTurn,
    items: [Item; 2],
    sequences: [u64; 2],
}

struct ReadContext<'a, 'db> {
    store: &'db Store,
    tx: &'a Transaction<'db>,
    input: &'a BoundAcpContinuationInput<'a>,
}

impl ReadContext<'_, '_> {
    fn completed(
        &self,
        command: &ServerCommand,
        dispatch: &OrdinaryTextDispatch<'_>,
        ids: FirstSendIds<'_>,
        ordinal: u64,
    ) -> Stored<CompletedPair> {
        let b = self.input.binding;
        let accepted = if ordinal == 1 {
            self.input.first.accepted_at
        } else {
            self.input.second.accepted_at
        };
        let FirstSendOutcome::Completed {
            reply,
            completed_at,
        } = project_bound_send_outcome(
            self.store,
            dispatch,
            &ids,
            self.input.first.model,
            ordinal,
        )?
        else {
            return Err(refused());
        };
        let turn = format!("acp-text-turn:{}:{ordinal}", ids.attempt);
        let reply_id = MessageId::new(format!("acp-text-reply:{turn}"));
        let terminal: String = self.tx.query_row(
            "SELECT t.started_at FROM orchestration_v2_projection_provider_turns t
             JOIN orchestration_v2_projection_provider_threads p
               ON p.thread_id=t.thread_id AND p.provider_thread_id=t.provider_thread_id
             JOIN orchestration_v2_projection_checkpoint_scopes c
               ON c.thread_id=t.thread_id AND c.node_id=t.node_id AND c.provider_thread_id=p.provider_thread_id
             JOIN orchestration_v2_projection_messages m
               ON m.thread_id=t.thread_id AND m.node_id=t.node_id AND m.run_id=c.run_id
             WHERE t.thread_id=?1 AND t.provider_turn_id=?2 AND t.run_attempt_id=?3 AND t.node_id=?4
               AND t.ordinal=?5 AND t.status='completed' AND t.completed_at=?6
               AND p.provider_thread_id=?7 AND p.provider_session_id=?8
               AND p.provider_instance_id=?9 AND p.driver='acp'
               AND c.scope_id=?10 AND c.run_id=?11 AND c.kind='root_run'
               AND m.message_id=?12 AND m.role='assistant' AND m.streaming=0
               AND m.created_at=t.started_at AND m.updated_at=?6
               AND CASE WHEN json_valid(t.payload_json) AND octet_length(t.payload_json)<=?13
                        THEN json_extract(t.payload_json,'$.nativeThreadRef.nativeId')=?14
                             AND json_extract(t.payload_json,'$.nativeThreadRef.driver')='acp'
                             AND json_extract(t.payload_json,'$.nativeThreadRef.strength')='strong'
                             AND json_type(t.payload_json,'$.nativeTurnRef')='null'
                             AND json_extract(t.payload_json,'$.status')='completed'
                             AND json_extract(t.payload_json,'$.ordinal')=?5
                             AND json_extract(t.payload_json,'$.startedAt')=t.started_at
                             AND json_extract(t.payload_json,'$.completedAt')=?6 ELSE 0 END
               AND CASE WHEN json_valid(c.payload_json) AND octet_length(c.payload_json)<=?13
                        THEN json_extract(c.payload_json,'$.cwd')=?15 ELSE 0 END",
            params![b.thread().as_str(), turn, ids.attempt.as_str(), ids.root.as_str(), ordinal,
                completed_at, b.provider_thread().as_str(), b.session().as_str(), b.instance().as_str(),
                ids.checkpoint_scope.as_str(), ids.run.as_str(), reply_id.as_str(), MAX_BYTES,
                b.native_session(), b.cwd()], |row| row.get(0),
        ).map_err(|_| refused())?;
        if parsed(accepted.as_str())? > parsed(&terminal)?
            || parsed(&terminal)? > parsed(&completed_at)?
        {
            return Err(refused());
        }
        let (user, assistant) = self.items(ids)?;
        if user.ordinal >= assistant.ordinal
            || user.message.as_str() != dispatch.message_id().as_str()
            || assistant.message != reply_id
            || user.value["text"].as_str() != Some(dispatch.text())
            || assistant.value["text"].as_str() != Some(reply.as_str())
            || user.value.get("providerTurnId") != Some(&Value::Null)
            || assistant.value["providerTurnId"].as_str() != Some(turn.as_str())
            || user.value["creationSource"].as_str() != Some(dispatch.source().as_str())
            || user.value["createdBy"] != "user"
            || user.value["inputIntent"] != "turn_start"
            || assistant.value["phase"] != "final_answer"
            || assistant.value["streaming"] != false
            || user.value["startedAt"].as_str() != Some(accepted.as_str())
            || user.value["completedAt"].as_str() != Some(accepted.as_str())
            || user.updated != accepted.as_str()
            || assistant.value["startedAt"].as_str() != Some(terminal.as_str())
            || assistant.value["completedAt"].as_str() != Some(completed_at.as_str())
            || assistant.updated != completed_at
        {
            return Err(refused());
        }
        let authored = self.require_intake(command, ids, &user)?;
        let finalized = self.require_event(ids, &assistant)?;
        let turn = BoundAcpTwoTurn {
            ordinal,
            command_id: command.command_id().clone(),
            user_message_id: user.message.clone(),
            assistant_message_id: assistant.message.clone(),
            user_item_id: user.id.clone(),
            assistant_item_id: assistant.id.clone(),
            user_item_ordinal: user.ordinal,
            assistant_item_ordinal: assistant.ordinal,
            text: dispatch.text().to_owned(),
            reply,
            completed_at,
        };
        Ok(CompletedPair {
            turn,
            items: [user, assistant],
            sequences: [authored, finalized],
        })
    }

    fn items(&self, ids: FirstSendIds<'_>) -> Stored<(Item, Item)> {
        let b = self.input.binding;
        let mut query = self
            .tx
            .prepare(
                "SELECT turn_item_id,ordinal,type,updated_at,
                    CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?5
                         THEN payload_json END, provider_turn_id
             FROM orchestration_v2_projection_turn_items
             WHERE thread_id=?1 AND run_id=?2 AND node_id=?3 AND provider_thread_id=?4
               AND parent_item_id IS NULL AND inline_work_output=0 AND status='completed'
             ORDER BY ordinal,turn_item_id LIMIT 3",
            )
            .map_err(|_| refused())?;
        let mut rows = query
            .query(params![
                b.thread().as_str(),
                ids.run.as_str(),
                ids.root.as_str(),
                b.provider_thread().as_str(),
                MAX_BYTES
            ])
            .map_err(|_| refused())?;
        let mut decode = |kind: &str| -> Stored<Item> {
            let row = rows.next().map_err(|_| refused())?.ok_or_else(refused)?;
            let id: String = row.get(0).map_err(|_| refused())?;
            let ordinal: u64 = row.get(1).map_err(|_| refused())?;
            let indexed: String = row.get(2).map_err(|_| refused())?;
            let updated: String = row.get(3).map_err(|_| refused())?;
            let raw: String = row.get(4).map_err(|_| refused())?;
            let provider_turn: Option<String> = row.get(5).map_err(|_| refused())?;
            let value: Value = serde_json::from_str(&raw).map_err(|_| refused())?;
            let message = value["messageId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(refused)?;
            if kind != indexed
                || !(1..=MAX_SAFE).contains(&ordinal)
                || id != item_id_for_message(message)
                || value["id"] != id
                || value["type"] != kind
                || value["ordinal"] != ordinal
                || value["updatedAt"] != updated
                || value["status"] != "completed"
                || value["threadId"].as_str() != Some(b.thread().as_str())
                || value["runId"].as_str() != Some(ids.run.as_str())
                || value["nodeId"].as_str() != Some(ids.root.as_str())
                || value["providerThreadId"].as_str() != Some(b.provider_thread().as_str())
                || value["providerTurnId"].as_str() != provider_turn.as_deref()
                || value.get("nativeItemRef") != Some(&Value::Null)
                || value.get("parentItemId") != Some(&Value::Null)
                || value.get("title") != Some(&Value::Null)
                || !value["attachments"].as_array().is_some_and(Vec::is_empty)
                || serde_json::to_string(&value).ok().as_deref() != Some(raw.as_str())
            {
                return Err(refused());
            }
            Ok(Item {
                id: TurnItemId::new(id),
                ordinal,
                message: MessageId::new(message),
                updated,
                value,
                raw,
            })
        };
        let user = decode("user_message")?;
        let assistant = decode("assistant_message")?;
        if rows.next().map_err(|_| refused())?.is_some() {
            return Err(refused());
        }
        Ok((user, assistant))
    }

    fn require_intake(
        &self,
        command: &ServerCommand,
        ids: FirstSendIds<'_>,
        user: &Item,
    ) -> Stored<u64> {
        let counts: (u64, u64) = self.tx.query_row(
            "SELECT count(*),COALESCE(SUM(typeof(payload_json)='text' AND octet_length(payload_json)<=?2
                  AND typeof(metadata_json)='text' AND octet_length(metadata_json)<=16384),0)
             FROM (SELECT payload_json,metadata_json FROM orchestration_events
                   INDEXED BY idx_orch_events_command_id WHERE command_id=?1 LIMIT 8)",
            params![command.command_id().as_str(), MAX_BYTES], |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(|_| refused())?;
        if counts != (7, 7) {
            return Err(refused());
        }
        let replay = read_early_thread_replay(self.store, command)
            .map_err(|_| refused())?
            .ok_or_else(refused)?;
        let [provider, run, attempt, node, checkpoint, message, item] =
            replay.stored_events.as_slice()
        else {
            return Err(refused());
        };
        if !replay
            .stored_events
            .iter()
            .zip([
                "provider-thread.updated",
                "run.created",
                "run-attempt.created",
                "node.updated",
                "checkpoint-scope.created",
                "message.updated",
                "turn-item.updated",
            ])
            .all(|(row, kind)| {
                row.event.kind.as_str() == kind
                    && row.command_id.as_ref() == Some(command.command_id())
                    && row.event.base.occurred_at.as_str() == user.updated
            })
            || provider.event.payload["providerSessionId"].as_str()
                != Some(self.input.binding.session().as_str())
            || run.event.payload["id"].as_str() != Some(ids.run.as_str())
            || attempt.event.payload["id"].as_str() != Some(ids.attempt.as_str())
            || node.event.payload["id"].as_str() != Some(ids.root.as_str())
            || checkpoint.event.payload["id"].as_str() != Some(ids.checkpoint_scope.as_str())
            || message.event.payload["id"].as_str() != Some(user.message.as_str())
            || message.event.payload["text"] != user.value["text"]
            || item.event.payload != user.value
        {
            return Err(refused());
        }
        Ok(item.sequence)
    }

    fn require_event(&self, ids: FirstSendIds<'_>, item: &Item) -> Stored<u64> {
        let b = self.input.binding;
        let (count, sequence): (u64, Option<u64>) = self.tx.query_row(
            "SELECT count(*), max(sequence) FROM (
                SELECT sequence FROM (
                  SELECT sequence,event_type,command_id,occurred_at,payload_json,metadata_json
                  FROM orchestration_events INDEXED BY idx_orchestration_events_agent_stream_sequence
                  WHERE application_event_version=2 AND aggregate_kind='thread' AND stream_id=?1
                  ORDER BY sequence DESC LIMIT 96
                )
                WHERE event_type='turn-item.updated' AND command_id IS NULL AND occurred_at=?2
                  AND payload_json=?3
                  AND CASE WHEN typeof(metadata_json)='text' AND octet_length(metadata_json)<=16384
                          AND json_valid(metadata_json)
                       THEN json_extract(metadata_json,'$.driver')='acp'
                            AND json_extract(metadata_json,'$.runId')=?4
                            AND json_extract(metadata_json,'$.nodeId')=?5
                            AND json_extract(metadata_json,'$.providerInstanceId')=?6 ELSE 0 END
                LIMIT 2
             )",
            params![b.thread().as_str(), item.updated, item.raw, ids.run.as_str(), ids.root.as_str(),
                b.instance().as_str()], |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(|_| refused())?;
        if count != 1 {
            return Err(refused());
        }
        sequence.ok_or_else(refused)
    }
}

struct Item {
    id: TurnItemId,
    ordinal: u64,
    message: MessageId,
    updated: String,
    value: Value,
    raw: String,
}

impl Item {
    fn has_exact_original_fields(&self) -> bool {
        let Some(fields) = self.value.as_object() else {
            return false;
        };
        let common = [
            "id",
            "threadId",
            "runId",
            "nodeId",
            "providerThreadId",
            "providerTurnId",
            "nativeItemRef",
            "parentItemId",
            "ordinal",
            "status",
            "title",
            "startedAt",
            "completedAt",
            "updatedAt",
            "type",
            "messageId",
            "text",
            "attachments",
        ];
        let extra: &[&str] = match fields.get("type").and_then(Value::as_str) {
            Some("user_message") => &["inputIntent", "createdBy", "creationSource"],
            Some("assistant_message") => &["phase", "streaming"],
            _ => return false,
        };
        fields.len() == common.len() + extra.len()
            && common
                .iter()
                .chain(extra)
                .all(|name| fields.contains_key(*name))
    }

    fn into_original(self, thread: &ThreadId, position: u64) -> BoundAcpOriginalHistoryItem {
        BoundAcpOriginalHistoryItem {
            position,
            visibility: "local",
            source_thread_id: thread.clone(),
            source_item_id: self.id,
            item: self.value,
        }
    }
}

fn exact_original_positions(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    items: &[Item; 4],
) -> Stored<bool> {
    tx.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
            AND NOT ((turn_item_id=?2 AND ordinal=?3) OR (turn_item_id=?4 AND ordinal=?5)
              OR (turn_item_id=?6 AND ordinal=?7) OR (turn_item_id=?8 AND ordinal=?9)))",
        params![
            thread.as_str(),
            items[0].id.as_str(),
            items[0].ordinal,
            items[1].id.as_str(),
            items[1].ordinal,
            items[2].id.as_str(),
            items[2].ordinal,
            items[3].id.as_str(),
            items[3].ordinal
        ],
        |row| row.get(0),
    )
    .map_err(|_| refused())
}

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

fn parsed(value: &str) -> Stored<jiff::Timestamp> {
    if !value.ends_with('Z') {
        return Err(refused());
    }
    value.parse().map_err(|_| refused())
}

fn refused() -> StoreError {
    StoreError("bound ACP completed two-turn history conflict".into())
}
