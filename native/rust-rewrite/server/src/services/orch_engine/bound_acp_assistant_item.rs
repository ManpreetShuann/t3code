//! Durable final assistant turn item for the narrow owned ACP completion.
//! The provider emits a final message but no native item identity in this
//! lane. Use the message-backed ID namespace, not a UI-only display ID.

use rusqlite::{Transaction, params};
use serde_json::{Value, json};

use crate::services::orchestration::{
    db::{StoreError, Stored},
    events::EventStore,
};

use super::{
    event::{DomainEvent, StoredEvent},
    first_send::FirstSendIds,
    ids::{EventId, MessageId, RunAttemptId},
    ingest::{TextBinding, normalize_assistant_text},
    provider::AdapterEvent,
    run_fence_sqlite::require_current_running_attempt,
    store_sqlite::agent_event,
};

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// Append and project the final item after the corresponding durable message
/// has been written, before the running turn is settled, in that same write
/// transaction. The caller must roll back the whole settlement on any error.
pub(super) fn persist_bound_acp_assistant_item_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    reply: &DomainEvent,
    item_event_id: EventId,
) -> Stored<StoredEvent> {
    persist_item_in(tx, binding, attempt, reply, item_event_id, ItemLane::First)
}

pub(super) struct BoundAcpSecondItemPredecessor<'a> {
    pub(super) first: FirstSendIds<'a>,
    pub(super) first_message: &'a MessageId,
    pub(super) second_message: &'a MessageId,
}

/// The private non-retained continuation admits only the natural final
/// second reply and its ordinal-four authored item, not arbitrary history.
pub(super) fn persist_bound_acp_second_assistant_item_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    prior: BoundAcpSecondItemPredecessor<'_>,
    reply: &DomainEvent,
    item_event_id: EventId,
) -> Stored<StoredEvent> {
    persist_item_in(
        tx,
        binding,
        attempt,
        reply,
        item_event_id,
        ItemLane::Second(prior),
    )
}

enum ItemLane<'a> {
    First,
    Second(BoundAcpSecondItemPredecessor<'a>),
}

fn persist_item_in(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    reply: &DomainEvent,
    item_event_id: EventId,
    lane: ItemLane<'_>,
) -> Stored<StoredEvent> {
    let turn_ordinal = match &lane {
        ItemLane::First => 1u64,
        ItemLane::Second(_) => 2,
    };
    let provider_thread = binding.provider_thread.ok_or_else(conflict)?;
    let provider_turn = binding.provider_turn.ok_or_else(conflict)?;
    let message_id = format!("acp-text-reply:{provider_turn}");
    let item_id = message_item_id(&message_id);
    let completed_at = reply.base.occurred_at.as_str();
    let created_at = reply.payload["createdAt"].as_str().ok_or_else(conflict)?;
    let text = reply.payload["text"].as_str().ok_or_else(conflict)?;
    if binding.driver != "acp"
        || provider_turn.as_str() != format!("acp-text-turn:{attempt}:{turn_ordinal}")
        || reply.kind.as_str() != "message.updated"
        || reply.thread_id() != binding.thread
        || reply.base.run_id.as_ref() != Some(binding.run)
        || reply.base.node_id.as_ref() != Some(binding.node)
        || reply.base.driver.as_deref() != Some(binding.driver)
        || reply.base.provider_instance_id.as_ref() != Some(binding.instance)
        || reply.payload["id"] != message_id
        || reply.payload["threadId"] != binding.thread.as_str()
        || reply.payload["runId"] != binding.run.as_str()
        || reply.payload["nodeId"] != binding.node.as_str()
        || reply.payload["role"] != "assistant"
        || reply.payload["createdBy"] != "agent"
        || reply.payload["creationSource"] != "provider"
        || reply.payload["streaming"] != false
        || !reply.payload["attachments"]
            .as_array()
            .is_some_and(Vec::is_empty)
        || reply.payload["updatedAt"] != completed_at
        || text.trim().is_empty()
        || text.len() > 64 * 1024
        || text.contains('\0')
        || item_id.len() > 4096
        || item_event_id == reply.base.id
    {
        return Err(conflict());
    }

    require_current_running_attempt(tx, binding.thread, binding.run, attempt)?;
    let durable: String = tx
        .query_row(
            "SELECT m.payload_json
         FROM orchestration_v2_projection_messages AS m
         JOIN orchestration_v2_projection_provider_turns AS t
           ON t.thread_id=m.thread_id AND t.node_id=m.node_id
         JOIN orchestration_v2_projection_provider_threads AS p
           ON p.provider_thread_id=t.provider_thread_id AND p.thread_id=t.thread_id
         WHERE m.message_id=?1 AND m.thread_id=?2 AND m.run_id=?3 AND m.node_id=?4
           AND m.role='assistant' AND m.streaming=0 AND m.created_at=?5 AND m.updated_at=?6
           AND t.provider_turn_id=?7 AND t.provider_thread_id=?8 AND t.run_attempt_id=?9
           AND t.ordinal=?11 AND t.status='running' AND t.completed_at IS NULL AND t.started_at=?5
           AND p.provider_instance_id=?10 AND p.driver='acp' AND p.status='active'
           AND typeof(m.payload_json)='text' AND octet_length(m.payload_json)<=512*1024
           AND CASE WHEN json_valid(m.payload_json) THEN NOT EXISTS (
               SELECT 1 FROM json_each(m.payload_json) GROUP BY key HAVING COUNT(*)>1
           ) ELSE 0 END",
            params![
                message_id,
                binding.thread.as_str(),
                binding.run.as_str(),
                binding.node.as_str(),
                created_at,
                completed_at,
                provider_turn.as_str(),
                provider_thread.as_str(),
                attempt.as_str(),
                binding.instance.as_str(),
                turn_ordinal,
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if serde_json::from_str::<Value>(&durable).map_err(|_| conflict())? != reply.payload {
        return Err(conflict());
    }

    let ordinal = next_ordinal(tx, binding.thread.as_str())?;
    if let ItemLane::Second(prior) = &lane {
        prove_second_item_prefix(tx, binding, attempt, prior)?;
        if ordinal != 4 {
            return Err(conflict());
        }
    }
    let adapter_item = AdapterEvent::decode(&json!({
        "type":"turn_item.updated", "driver":binding.driver,
        "turnItem":{
            "id":item_id, "threadId":binding.thread, "runId":binding.run, "nodeId":binding.node,
            "providerThreadId":provider_thread, "providerTurnId":provider_turn,
            "nativeItemRef":null, "parentItemId":null, "ordinal":ordinal,
            "status":"completed", "title":null, "startedAt":created_at,
            "completedAt":completed_at, "updatedAt":completed_at,
            "type":"assistant_message", "phase":"final_answer",
            "messageId":message_id, "text":text, "attachments":[], "streaming":false,
        }
    }))
    .map_err(|_| conflict())?;
    let event = normalize_assistant_text(
        TextBinding {
            thread: binding.thread,
            run: binding.run,
            node: binding.node,
            driver: binding.driver,
            instance: binding.instance,
            provider_thread: Some(provider_thread),
            provider_turn: Some(provider_turn),
        },
        binding.instance,
        &adapter_item,
        item_event_id,
        None,
        reply.base.occurred_at.clone(),
    )
    .map_err(|_| conflict())?;
    let sequence = EventStore::append_in_transaction(tx, None, &[agent_event(&event)])?
        .pop()
        .and_then(|row| u64::try_from(row.sequence).ok())
        .filter(|sequence| (1..=MAX_SAFE_INTEGER).contains(sequence))
        .ok_or_else(conflict)?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
         (turn_item_id,thread_id,run_id,node_id,provider_thread_id,provider_turn_id,parent_item_id,
          ordinal,type,status,updated_at,payload_json)
         VALUES (?1,?2,?3,?4,?5,?6,NULL,?7,'assistant_message','completed',?8,?9)",
        params![
            item_id,
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            provider_thread.as_str(),
            provider_turn.as_str(),
            ordinal,
            completed_at,
            event.payload.to_string(),
        ],
    )?;
    Ok(StoredEvent {
        sequence,
        command_id: None,
        event,
    })
}

fn next_ordinal(tx: &Transaction<'_>, thread: &str) -> Stored<u64> {
    let max: u64 = tx.query_row(
        "SELECT COALESCE(MAX(ordinal),0) FROM (
            SELECT MAX(ordinal) AS ordinal FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
            UNION ALL
            SELECT MAX(ordinal) FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
         )",
        [thread],
        |row| row.get(0),
    ).map_err(|_| conflict())?;
    max.checked_add(1)
        .filter(|ordinal| *ordinal <= MAX_SAFE_INTEGER)
        .ok_or_else(conflict)
}

pub(super) fn message_item_id(message: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut id = String::from("turn-item:message:");
    for byte in message.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            id.push(char::from(byte));
        } else {
            id.push('%');
            id.push(char::from(HEX[(byte >> 4) as usize]));
            id.push(char::from(HEX[(byte & 15) as usize]));
        }
    }
    id
}

fn conflict() -> StoreError {
    StoreError("bound ACP assistant item conflict".into())
}

/// Bind all three preceding items to their actual messages and source
/// events, and bind the first authored pair to the completed first turn.
fn prove_second_item_prefix(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    attempt: &RunAttemptId,
    prior: &BoundAcpSecondItemPredecessor<'_>,
) -> Stored<()> {
    let first = prior.first;
    let provider = binding.provider_thread.ok_or_else(conflict)?;
    if provider != first.provider_thread
        || binding.instance != first.instance
        || binding.run == first.run
        || binding.node == first.root
        || attempt == first.attempt
        || prior.first_message == prior.second_message
    {
        return Err(conflict());
    }
    let first_turn = format!("acp-text-turn:{}:1", first.attempt);
    let first_reply = format!("acp-text-reply:{first_turn}");
    let first_user_item = message_item_id(prior.first_message.as_str());
    let first_reply_item = message_item_id(&first_reply);
    let second_user_item = message_item_id(prior.second_message.as_str());
    let scoped: bool = tx.query_row(
        "SELECT EXISTS(
           SELECT 1
           FROM orchestration_v2_projection_threads AS app
           JOIN projection_projects AS project ON project.project_id=app.project_id
           JOIN orchestration_v2_projection_provider_threads AS p ON p.thread_id=app.thread_id
           JOIN orchestration_v2_projection_provider_turns AS t ON t.thread_id=app.thread_id
           JOIN orchestration_v2_projection_runs AS r ON r.thread_id=app.thread_id
           JOIN orchestration_v2_projection_run_attempts AS a ON a.thread_id=app.thread_id AND a.run_id=r.run_id
           JOIN orchestration_v2_projection_nodes AS n ON n.thread_id=app.thread_id AND n.run_id=r.run_id
           JOIN orchestration_v2_projection_runs AS next ON next.thread_id=app.thread_id
           JOIN orchestration_v2_projection_run_attempts AS next_attempt
             ON next_attempt.thread_id=app.thread_id AND next_attempt.run_id=next.run_id
           WHERE app.thread_id=?1 AND app.active_provider_thread_id=?2
             AND app.provider_instance_id=?3 AND app.archived_at IS NULL AND app.deleted_at IS NULL
             AND project.archived_at IS NULL AND project.deleted_at IS NULL
             AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='bound_acp_retention')
             AND p.provider_thread_id=?2 AND p.provider_instance_id=?3 AND p.driver='acp'
             AND p.status='active' AND p.first_run_ordinal=1 AND p.last_run_ordinal=2
             AND t.provider_turn_id=?4 AND t.provider_thread_id=?2 AND t.run_attempt_id=?5 AND t.node_id=?6
             AND t.ordinal=1 AND t.status='completed' AND t.completed_at IS NOT NULL
             AND r.run_id=?7 AND r.ordinal=1 AND r.status='completed' AND r.provider_thread_id=?2
             AND r.provider_instance_id=?3 AND r.completed_at=t.completed_at
             AND a.attempt_id=?5 AND a.attempt_ordinal=1 AND a.status='completed'
             AND a.root_node_id=?6 AND a.provider_instance_id=?3 AND a.provider_thread_id=?2
             AND n.node_id=?6 AND n.root_node_id=?6 AND n.kind='root_turn' AND n.status='completed'
             AND n.parent_node_id IS NULL AND n.provider_thread_id=?2 AND n.completed_at=t.completed_at
             AND n.checkpoint_scope_id=?8
             AND next.run_id=?9 AND next.ordinal=2 AND next.status='running'
             AND next.provider_thread_id=?2 AND next.provider_instance_id=?3
             AND next_attempt.attempt_id=?10 AND next_attempt.attempt_ordinal=1
             AND next_attempt.status='running' AND next_attempt.provider_thread_id=?2
             AND next_attempt.provider_instance_id=?3 AND next_attempt.root_node_id=?11
             AND CASE WHEN json_valid(r.payload_json) AND octet_length(r.payload_json)<=65536 THEN
                  json_extract(r.payload_json,'$.userMessageId')=?12
                  AND json_extract(r.payload_json,'$.activeAttemptId')=?5
                  AND json_extract(r.payload_json,'$.rootNodeId')=?6
                ELSE 0 END
             AND CASE WHEN json_valid(next.payload_json) AND octet_length(next.payload_json)<=65536 THEN
                  json_extract(next.payload_json,'$.userMessageId')=?13
                  AND json_extract(next.payload_json,'$.activeAttemptId')=?10
                  AND json_extract(next.payload_json,'$.rootNodeId')=?11
                ELSE 0 END
             AND (SELECT COUNT(*) FROM (
                  SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 LIMIT 4
                ))=3
             AND NOT EXISTS (
                 SELECT 1 FROM orchestration_v2_turn_item_positions AS pos WHERE pos.thread_id=?1
                   AND NOT EXISTS (
                       SELECT 1 FROM orchestration_v2_projection_turn_items AS i
                        WHERE i.thread_id=pos.thread_id AND i.turn_item_id=pos.turn_item_id
                          AND i.ordinal=pos.ordinal AND i.turn_item_id IN (?14,?15,?16)
                   )
             )
        )",
        params![
            binding.thread.as_str(), provider.as_str(), binding.instance.as_str(),first_turn,
            first.attempt.as_str(),first.root.as_str(),first.run.as_str(),first.checkpoint_scope.as_str(),
            binding.run.as_str(),attempt.as_str(),binding.node.as_str(),
            prior.first_message.as_str(),prior.second_message.as_str(),
            first_user_item,first_reply_item,second_user_item,
        ],
        |row| row.get(0),
    ).map_err(|_| conflict())?;
    if !scoped {
        return Err(conflict());
    }
    for (ordinal, id, message, run, root, turn) in [
        (
            1,
            first_user_item.as_str(),
            prior.first_message.as_str(),
            first.run.as_str(),
            first.root.as_str(),
            None,
        ),
        (
            2,
            first_reply_item.as_str(),
            first_reply.as_str(),
            first.run.as_str(),
            first.root.as_str(),
            Some(first_turn.as_str()),
        ),
        (
            3,
            second_user_item.as_str(),
            prior.second_message.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            None,
        ),
    ] {
        prove_authored_item(
            tx,
            binding,
            AuthoredItem {
                ordinal,
                id,
                message,
                run,
                root,
                turn,
            },
        )?;
    }
    Ok(())
}

struct AuthoredItem<'a> {
    ordinal: u64,
    id: &'a str,
    message: &'a str,
    run: &'a str,
    root: &'a str,
    turn: Option<&'a str>,
}

fn prove_authored_item(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    expected: AuthoredItem<'_>,
) -> Stored<()> {
    let assistant = expected.turn.is_some();
    let role = if assistant { "assistant" } else { "user" };
    let kind = if assistant {
        "assistant_message"
    } else {
        "user_message"
    };
    let provider = binding.provider_thread.ok_or_else(conflict)?;
    let (item, message): (String, String) = tx.query_row(
        "SELECT i.payload_json,m.payload_json
         FROM orchestration_v2_projection_turn_items AS i
         JOIN orchestration_v2_projection_messages AS m
           ON m.thread_id=i.thread_id AND m.run_id=i.run_id AND m.node_id=i.node_id AND m.message_id=?8
         WHERE i.thread_id=?1 AND i.turn_item_id=?2 AND i.ordinal=?3 AND i.run_id=?4 AND i.node_id=?5
           AND i.provider_thread_id=?6 AND i.provider_turn_id IS ?7 AND i.parent_item_id IS NULL
           AND i.type=?9 AND i.status='completed' AND m.role=?10 AND m.streaming=0 AND i.updated_at=m.updated_at
           AND CASE WHEN json_valid(i.payload_json) AND octet_length(i.payload_json)<=512*1024 THEN NOT EXISTS (
                 SELECT 1 FROM json_each(i.payload_json) GROUP BY key HAVING COUNT(*)>1
               ) ELSE 0 END
           AND CASE WHEN json_valid(m.payload_json) AND octet_length(m.payload_json)<=512*1024 THEN NOT EXISTS (
                 SELECT 1 FROM json_each(m.payload_json) GROUP BY key HAVING COUNT(*)>1
               ) ELSE 0 END
           AND EXISTS (SELECT 1 FROM orchestration_events AS e
                        WHERE e.aggregate_kind='thread' AND e.stream_id=?1 AND e.application_event_version=2
                          AND e.event_type='turn-item.updated' AND e.occurred_at=i.updated_at AND e.payload_json=i.payload_json)
           AND EXISTS (SELECT 1 FROM orchestration_events AS e
                        WHERE e.aggregate_kind='thread' AND e.stream_id=?1 AND e.application_event_version=2
                          AND e.event_type='message.updated' AND e.occurred_at=m.updated_at AND e.payload_json=m.payload_json)",
        params![
            binding.thread.as_str(),expected.id,expected.ordinal,expected.run,expected.root,provider.as_str(),
            expected.turn,expected.message,kind,role,
        ],
        |row| Ok((row.get(0)?,row.get(1)?)),
    ).map_err(|_| conflict())?;
    let item: Value = serde_json::from_str(&item).map_err(|_| conflict())?;
    let message: Value = serde_json::from_str(&message).map_err(|_| conflict())?;
    let provenance = if assistant {
        item["phase"] == "final_answer"
            && message["createdBy"] == "agent"
            && message["creationSource"] == "provider"
    } else {
        item["createdBy"] == "user"
            && message["createdBy"] == "user"
            && item["creationSource"] == message["creationSource"]
            && matches!(message["creationSource"].as_str(), Some("web" | "mobile"))
    };
    if !provenance
        || item["id"] != expected.id
        || message["id"] != expected.message
        || item["messageId"] != expected.message
        || item["ordinal"] != expected.ordinal
        || item["status"] != "completed"
        || item["type"] != kind
        || message["role"] != role
        || item["threadId"] != binding.thread.as_str()
        || message["threadId"] != binding.thread.as_str()
        || item["runId"] != expected.run
        || message["runId"] != expected.run
        || item["nodeId"] != expected.root
        || message["nodeId"] != expected.root
        || item["providerThreadId"] != provider.as_str()
        || item["providerTurnId"] != json!(expected.turn)
        || message["streaming"] != false
        || (assistant && item["streaming"] != false)
        || item["text"] != message["text"]
        || !message["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
        || item["startedAt"] != message["createdAt"]
        || item["completedAt"] != message["updatedAt"]
        || item["updatedAt"] != message["updatedAt"]
    {
        return Err(conflict());
    }
    Ok(())
}
