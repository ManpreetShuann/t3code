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
    ids::{EventId, RunAttemptId},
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
    let provider_thread = binding.provider_thread.ok_or_else(conflict)?;
    let provider_turn = binding.provider_turn.ok_or_else(conflict)?;
    let message_id = format!("acp-text-reply:{provider_turn}");
    let item_id = message_item_id(&message_id);
    let completed_at = reply.base.occurred_at.as_str();
    let created_at = reply.payload["createdAt"].as_str().ok_or_else(conflict)?;
    let text = reply.payload["text"].as_str().ok_or_else(conflict)?;
    if binding.driver != "acp"
        || provider_turn.as_str() != format!("acp-text-turn:{attempt}:1")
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
           AND t.ordinal=1 AND t.status='running' AND t.completed_at IS NULL AND t.started_at=?5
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
            ],
            |row| row.get(0),
        )
        .map_err(|_| conflict())?;
    if serde_json::from_str::<Value>(&durable).map_err(|_| conflict())? != reply.payload {
        return Err(conflict());
    }

    let ordinal = next_ordinal(tx, binding.thread.as_str())?;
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

fn message_item_id(message: &str) -> String {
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
