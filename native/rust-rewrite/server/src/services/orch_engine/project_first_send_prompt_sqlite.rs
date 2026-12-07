//! Insert-only prompt side of a scoped first send. The caller holds the
//! transaction and has already projected the linked starting run and root.

use rusqlite::{Transaction, params};
use serde_json::Value;

use crate::services::orch_engine::{
    event::StoredEvent, ids::ThreadId, ordinary_text_dispatch::MAX_ORDINARY_TEXT_BYTES,
};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

pub(super) fn project_first_send_prompt(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    events: &[StoredEvent],
) -> Stored<()> {
    project_first_send_prompt_in_cwd(tx, thread, events, super::first_send::FIXTURE_CWD)
}

pub(super) fn project_first_send_prompt_in_cwd(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    events: &[StoredEvent],
    expected_cwd: &str,
) -> Stored<()> {
    let [scope, message, item] = events else {
        return Err(refused());
    };
    let base = &scope.event.base;
    let run = base
        .run_id
        .as_ref()
        .map(|id| id.as_str())
        .ok_or_else(refused)?;
    let root = base
        .node_id
        .as_ref()
        .map(|id| id.as_str())
        .ok_or_else(refused)?;
    let instance = base
        .provider_instance_id
        .as_ref()
        .map(|id| id.as_str())
        .ok_or_else(refused)?;
    let time = base.occurred_at.as_str();
    if ![thread.as_str(), run, root, instance]
        .into_iter()
        .all(entity)
        || time.len() > 40
        || !time.ends_with('Z')
        || time.parse::<jiff::Timestamp>().is_err()
        || events
            .windows(2)
            .any(|pair| pair[0].sequence >= pair[1].sequence)
    {
        return Err(refused());
    }
    for (row, expected) in events.iter().zip([
        "checkpoint-scope.created",
        "message.updated",
        "turn-item.updated",
    ]) {
        let event = &row.event;
        let b = &event.base;
        if !(1..=MAX_SAFE_INTEGER).contains(&row.sequence)
            || scope.command_id.is_none()
            || row.command_id != scope.command_id
            || event.kind.as_str() != expected
            || &b.thread_id != thread
            || b.run_id != base.run_id
            || b.node_id != base.node_id
            || b.provider_instance_id != base.provider_instance_id
            || b.occurred_at != base.occurred_at
            || b.driver.is_some()
            || b.raw_event_id.is_some()
            || event.payload["threadId"] != thread.as_str()
            || event.payload["runId"] != run
            || event.payload["nodeId"] != root
        {
            return Err(refused());
        }
    }

    let scope = &scope.event.payload;
    let message = &message.event.payload;
    let item = &item.event.payload;
    let scope_id = id(scope, "id")?;
    let provider_thread = id(scope, "providerThreadId")?;
    let message_id = id(message, "id")?;
    let item_id = item["id"].as_str().ok_or_else(refused)?;
    let ordinal = item["ordinal"]
        .as_u64()
        .filter(|n| (1..=MAX_SAFE_INTEGER).contains(n))
        .ok_or_else(refused)? as i64;
    let text = message["text"].as_str().ok_or_else(refused)?;
    let source = message["creationSource"].as_str().ok_or_else(refused)?;
    if text.len() > MAX_ORDINARY_TEXT_BYTES {
        return Err(refused());
    }
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if !object_len(scope, 11)
        || scope["kind"] != "root_run"
        || !entity(expected_cwd)
        || !std::path::Path::new(expected_cwd).is_absolute()
        || scope["cwd"] != expected_cwd
        || scope["ordinalWithinParent"].as_u64() != Some(0)
        || scope["advancesAppRunCount"].as_bool() != Some(true)
        || !is_null(scope, "parentScopeId")
        || scope["createdAt"] != time
        || !object_len(message, 12)
        || message["role"] != "user"
        || message["streaming"].as_bool() != Some(false)
        || !empty_attachments(message)
        || message["createdBy"] != "user"
        || !matches!(source, "web" | "mobile")
        || message["createdAt"] != time
        || message["updatedAt"] != time
        || trimmed.is_empty()
        || trimmed.starts_with('/')
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || !object_len(item, 21)
        || item_id != user_turn_item_id(message_id)
        || item["messageId"] != message_id
        || item["providerThreadId"] != provider_thread
        || item["type"] != "user_message"
        || item["inputIntent"] != "turn_start"
        || item["status"] != "completed"
        || item["text"] != text
        || !empty_attachments(item)
        || item["creationSource"] != source
        || item["createdBy"] != "user"
        || ["nativeItemRef", "providerTurnId", "parentItemId", "title"]
            .into_iter()
            .any(|key| !is_null(item, key))
        || ["startedAt", "completedAt", "updatedAt"]
            .into_iter()
            .any(|key| item[key] != time)
    {
        return Err(refused());
    }

    let bound: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1
         FROM orchestration_v2_projection_nodes AS n
         JOIN orchestration_v2_projection_runs AS r
           ON r.thread_id=n.thread_id AND r.run_id=n.run_id
         WHERE n.thread_id=?1 AND n.run_id=?2 AND n.node_id=?3
           AND n.root_node_id=?3 AND n.kind='root_turn' AND n.status='pending'
           AND n.parent_node_id IS NULL AND n.provider_thread_id=?4
           AND n.checkpoint_scope_id=?5 AND r.provider_instance_id=?6
           AND r.provider_thread_id=?4 AND r.status='starting'
           AND json_extract(r.payload_json,'$.userMessageId')=?7)",
        params![
            thread.as_str(),
            run,
            root,
            provider_thread,
            scope_id,
            instance,
            message_id
        ],
        |row| row.get(0),
    )?;
    if !bound {
        return Err(refused());
    }

    tx.execute(
        "INSERT INTO orchestration_v2_projection_checkpoint_scopes
         (scope_id,thread_id,run_id,node_id,provider_thread_id,kind,ordinal_within_parent,
          advances_app_run_count,created_at,payload_json)
         VALUES (?1,?2,?3,?4,?5,'root_run',0,1,?6,?7)",
        params![
            scope_id,
            thread.as_str(),
            run,
            root,
            provider_thread,
            time,
            scope.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_messages
         (message_id,thread_id,run_id,node_id,role,streaming,created_at,updated_at,payload_json)
         VALUES (?1,?2,?3,?4,'user',0,?5,?5,?6)",
        params![
            message_id,
            thread.as_str(),
            run,
            root,
            time,
            message.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO orchestration_v2_projection_turn_items
         (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json)
         VALUES (?1,?2,?3,?4,?5,?6,'user_message','completed',?7,?8)",
        params![item_id, thread.as_str(), run, root, provider_thread, ordinal, time, item.to_string()],
    )?;
    Ok(())
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') == value
        && !value.chars().any(char::is_control)
}

fn id<'a>(value: &'a Value, key: &str) -> Stored<&'a str> {
    value[key]
        .as_str()
        .filter(|s| entity(s))
        .ok_or_else(refused)
}

fn object_len(value: &Value, len: usize) -> bool {
    value.as_object().is_some_and(|fields| fields.len() == len)
}

fn is_null(value: &Value, key: &str) -> bool {
    value.get(key).is_some_and(Value::is_null)
}

fn empty_attachments(value: &Value) -> bool {
    value["attachments"].as_array().is_some_and(Vec::is_empty)
}

// IdAllocator.ts derives this identity using encodeURIComponent, not URL form encoding.
fn user_turn_item_id(message_id: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut result = String::from("turn-item:message:");
    for b in message_id.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            result.push(char::from(b));
        } else {
            result.push('%');
            result.push(char::from(HEX[(b >> 4) as usize]));
            result.push(char::from(HEX[(b & 15) as usize]));
        }
    }
    result
}

fn refused() -> StoreError {
    StoreError("ordinary first send prompt projection is outside scope".into())
}
