//! Original message-row projection for already-normalized plain root text.
//!
//! ProjectionStore upserts the full message and touches its app thread. Here
//! only the original ordinary assistant subset is supported: no tool, link
//! search rewrite, citation, attachment, cross-scope overwrite, or edits to a
//! settled message. SQLite's original triggers maintain the settled index.
//! Project events in durable sequence order, with the caller's write
//! transaction encompassing append, this projection, and any later writes.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::services::orch_engine::{event::StoredEvent, ingest::TextBinding};
use crate::services::orchestration::db::{StoreError, Stored};

const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_JSON_BYTES: i64 = 512 * 1024;
const MAX_BATCH: usize = 64;
const MAX_BATCH_JSON_BYTES: usize = 2 * 1024 * 1024;

/// Only the bound ACP completion path stamps authoritative provider
/// provenance. Generated and legacy records keep their original shape.
#[derive(Clone, Copy)]
pub(super) enum AssistantMessageProvenance {
    Legacy,
    BoundAcpProvider,
}

impl AssistantMessageProvenance {
    pub(super) fn accepts(self, payload: &Value) -> bool {
        let Some(fields) = payload.as_object() else {
            return false;
        };
        match self {
            Self::Legacy => fields.len() == 10,
            Self::BoundAcpProvider => {
                fields.len() == 12
                    && payload["createdBy"] == "agent"
                    && payload["creationSource"] == "provider"
            }
        }
    }
}

pub fn project_plain_assistant_messages(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    events: &[StoredEvent],
) -> Stored<()> {
    project_plain_assistant_messages_with_provenance(
        tx,
        binding,
        events,
        AssistantMessageProvenance::Legacy,
    )
}

pub(super) fn project_plain_assistant_messages_with_provenance(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    events: &[StoredEvent],
    provenance: AssistantMessageProvenance,
) -> Stored<()> {
    if events.is_empty()
        || events.len() > MAX_BATCH
        || ![
            binding.thread.as_str(),
            binding.run.as_str(),
            binding.node.as_str(),
            binding.driver,
            binding.instance.as_str(),
        ]
        .into_iter()
        .all(entity)
        || events
            .windows(2)
            .any(|pair| pair[0].sequence >= pair[1].sequence)
    {
        return Err(unsupported());
    }
    let mut previous = None;
    let mut bytes = 0;
    let mut prepared = Vec::with_capacity(events.len());
    for row in events {
        let event = &row.event;
        let base = &event.base;
        let occurred = date(base.occurred_at.as_str())?;
        if !(1..=9_007_199_254_740_991).contains(&row.sequence)
            || event.kind.as_str() != "message.updated"
            || &base.thread_id != binding.thread
            || base.run_id.as_ref() != Some(binding.run)
            || base.node_id.as_ref() != Some(binding.node)
            || base.driver.as_deref() != Some(binding.driver)
            || base.provider_instance_id.as_ref() != Some(binding.instance)
            || previous.is_some_and(|time| occurred < time)
        {
            return Err(unsupported());
        }
        previous = Some(occurred);
        let message = prepare_message(&event.payload, binding, provenance)?;
        bytes += message.payload_json.len();
        if bytes > MAX_BATCH_JSON_BYTES {
            return Err(unsupported());
        }
        prepared.push((message, occurred));
    }

    let mut last_touch = None;
    let app_time = ensure_running_root(tx, binding)?;
    for (message, occurred) in &prepared {
        if should_update(tx, binding, message, provenance)? {
            if *occurred < app_time {
                return Err(conflict());
            }
            store_message(tx, binding, message)?;
            last_touch = Some(*occurred);
        }
    }
    if let Some(last_touch) = last_touch {
        let time = format_timestamp(last_touch);
        if tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET updated_at=?1, payload_json=json_set(payload_json,'$.updatedAt',?1)
             WHERE thread_id=?2 AND archived_at IS NULL AND deleted_at IS NULL",
            params![time, binding.thread.as_str()],
        )? != 1
        {
            return Err(conflict());
        }
    }
    Ok(())
}

fn ensure_running_root(tx: &Transaction<'_>, binding: &TextBinding<'_>) -> Stored<jiff::Timestamp> {
    let (provider_thread, provider_turn) = match (binding.provider_thread, binding.provider_turn) {
        (Some(thread), Some(turn)) if entity(thread.as_str()) && entity(turn.as_str()) => {
            (Some(thread.as_str()), Some(turn.as_str()))
        }
        (None, None) => (None, None),
        _ => return Err(unsupported()),
    };
    let app_time = tx.query_row(
        "SELECT threads.updated_at
         FROM orchestration_v2_projection_threads AS threads
         JOIN orchestration_v2_projection_runs AS runs ON runs.thread_id=threads.thread_id
         JOIN orchestration_v2_projection_nodes AS nodes
           ON nodes.thread_id=threads.thread_id AND nodes.run_id=runs.run_id
         WHERE threads.thread_id=?1 AND runs.run_id=?2 AND nodes.node_id=?3
           AND threads.archived_at IS NULL AND threads.deleted_at IS NULL
           AND threads.provider_instance_id=?4 AND runs.provider_instance_id=?4
           AND runs.status='running' AND runs.completed_at IS NULL
           AND nodes.kind='root_turn' AND nodes.root_node_id=?3 AND nodes.parent_node_id IS NULL
           AND nodes.status='running' AND nodes.completed_at IS NULL
           AND (?5 IS NULL OR (threads.active_provider_thread_id=?5
                             AND runs.provider_thread_id=?5 AND nodes.provider_thread_id=?5))
           AND (?6 IS NULL OR (nodes.provider_turn_id IS NULL OR nodes.provider_turn_id=?6))
           AND (?6 IS NULL OR CASE WHEN typeof(nodes.payload_json)='text'
                   AND octet_length(nodes.payload_json)<=?7 AND json_valid(nodes.payload_json) THEN
                (SELECT COUNT(*) FROM json_each(nodes.payload_json) WHERE key='providerTurnId')=1
                AND ((nodes.provider_turn_id IS NULL AND json_type(nodes.payload_json,'$.providerTurnId')='null')
                     OR (nodes.provider_turn_id=?6 AND json_extract(nodes.payload_json,'$.providerTurnId')=?6))
               ELSE 0 END)
           AND CASE WHEN typeof(threads.payload_json)='text' AND octet_length(threads.payload_json)<=?7
                        AND json_valid(threads.payload_json) THEN
                   json_extract(threads.payload_json,'$.id')=?1
                   AND json_type(threads.payload_json,'$.archivedAt')='null'
                   AND json_type(threads.payload_json,'$.deletedAt')='null'
                   AND json_extract(threads.payload_json,'$.providerInstanceId')=?4
                   AND (json_type(threads.payload_json,'$.lineage') IS NULL
                        OR json_type(threads.payload_json,'$.lineage')='null'
                        OR (json_type(threads.payload_json,'$.lineage.parentThreadId')='null'
                            AND json_type(threads.payload_json,'$.lineage.relationshipToParent')='null'))
                   AND (?5 IS NULL OR json_extract(threads.payload_json,'$.activeProviderThreadId')=?5)
                   AND json_extract(threads.payload_json,'$.updatedAt')=threads.updated_at
               ELSE 0 END
           AND CASE WHEN typeof(runs.payload_json)='text' AND octet_length(runs.payload_json)<=?7
                        AND json_valid(runs.payload_json) THEN
                   json_extract(runs.payload_json,'$.id')=?2
                   AND json_extract(runs.payload_json,'$.threadId')=?1
                   AND json_extract(runs.payload_json,'$.rootNodeId')=?3
                   AND json_extract(runs.payload_json,'$.providerInstanceId')=?4
                   AND json_extract(runs.payload_json,'$.status')='running'
                   AND (?6 IS NULL OR (
                       (SELECT COUNT(*) FROM json_each(runs.payload_json) WHERE key='activeAttemptId')=1
                       AND json_type(runs.payload_json,'$.activeAttemptId')='text'
                       AND EXISTS (
                           SELECT 1 FROM orchestration_v2_projection_provider_turns AS turns
                           WHERE turns.provider_turn_id=?6 AND turns.thread_id=?1
                             AND turns.provider_thread_id=?5 AND turns.node_id=?3
                             AND turns.status='running' AND turns.completed_at IS NULL
                             AND length(turns.run_attempt_id)>0
                             AND turns.run_attempt_id=json_extract(runs.payload_json,'$.activeAttemptId')
                             AND CASE WHEN typeof(turns.payload_json)='text'
                                   AND octet_length(turns.payload_json)<=?7 AND json_valid(turns.payload_json) THEN
                                  json_extract(turns.payload_json,'$.id')=?6
                                  AND json_extract(turns.payload_json,'$.providerThreadId')=?5
                                  AND json_extract(turns.payload_json,'$.nodeId')=?3
                                  AND json_extract(turns.payload_json,'$.runAttemptId')=turns.run_attempt_id
                                  AND json_extract(turns.payload_json,'$.status')='running'
                                  AND json_type(turns.payload_json,'$.completedAt')='null'
                                 ELSE 0 END
                       )
                   ))
               ELSE 0 END",
        params![
            binding.thread.as_str(), binding.run.as_str(), binding.node.as_str(),
            binding.instance.as_str(), provider_thread, provider_turn, MAX_JSON_BYTES
        ],
        |row| row.get::<_, String>(0),
    ).optional()?.ok_or_else(conflict)?;
    date(&app_time).map_err(|_| conflict())
}

struct TextRow {
    id: String,
    streaming: bool,
    created: jiff::Timestamp,
    updated: jiff::Timestamp,
    payload_json: String,
}

fn prepare_message(
    payload: &Value,
    binding: &TextBinding<'_>,
    provenance: AssistantMessageProvenance,
) -> Stored<TextRow> {
    if !provenance.accepts(payload)
        || payload["role"] != "assistant"
        || payload["threadId"] != binding.thread.as_str()
        || payload["runId"] != binding.run.as_str()
        || payload["nodeId"] != binding.node.as_str()
        || !payload["attachments"].as_array().is_some_and(Vec::is_empty)
    {
        return Err(unsupported());
    }
    let id = payload["id"]
        .as_str()
        .filter(|id| entity(id))
        .ok_or_else(unsupported)?;
    let streaming = payload["streaming"].as_bool().ok_or_else(unsupported)?;
    let text = payload["text"].as_str().ok_or_else(unsupported)?;
    // Pinned readableSearchText only rewrites citation links and specific
    // Markdown labels. Keep the identity branch, not a partial rewriter.
    if text.len() > MAX_TEXT_BYTES || text.contains('\0') || text.contains("](") {
        return Err(unsupported());
    }
    let created = date(payload["createdAt"].as_str().ok_or_else(unsupported)?)?;
    let updated = date(payload["updatedAt"].as_str().ok_or_else(unsupported)?)?;
    if updated < created {
        return Err(unsupported());
    }
    let mut normalized = payload.clone();
    normalized["createdAt"] = Value::from(format_timestamp(created));
    normalized["updatedAt"] = Value::from(format_timestamp(updated));
    let payload_json = serde_json::to_string(&normalized).map_err(|_| unsupported())?;
    if payload_json.len() > MAX_JSON_BYTES as usize {
        return Err(unsupported());
    }
    Ok(TextRow {
        id: id.to_owned(),
        streaming,
        created,
        updated,
        payload_json,
    })
}

fn should_update(
    tx: &Transaction<'_>,
    binding: &TextBinding<'_>,
    message: &TextRow,
    provenance: AssistantMessageProvenance,
) -> Stored<bool> {
    let prior = tx
        .query_row(
            "SELECT thread_id, run_id, node_id, role, streaming, created_at, updated_at,
           CASE WHEN typeof(payload_json)='text' AND octet_length(payload_json)<=?2
             THEN payload_json END, search_text IS NULL
         FROM orchestration_v2_projection_messages WHERE message_id=?1",
            params![message.id, MAX_JSON_BYTES],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, bool>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((thread, run, node, role, streaming, created, updated, raw, plain)) = prior else {
        return Ok(true);
    };
    if thread != binding.thread.as_str()
        || run.as_deref() != Some(binding.run.as_str())
        || node.as_deref() != Some(binding.node.as_str())
        || role != "assistant"
        || !plain
    {
        return Err(conflict());
    }
    let raw = raw.ok_or_else(conflict)?;
    let old = serde_json::from_str::<Value>(&raw).map_err(|_| conflict())?;
    let old = prepare_message(&old, binding, provenance).map_err(|_| conflict())?;
    if old.id != message.id
        || i64::from(old.streaming) != streaming
        || old.created != date(&created).map_err(|_| conflict())?
        || old.updated != date(&updated).map_err(|_| conflict())?
        || old.created != message.created
        || old.updated > message.updated
    {
        return Err(conflict());
    }
    if old.payload_json == message.payload_json {
        return Ok(false);
    }
    if !old.streaming {
        return Err(conflict());
    }
    Ok(true)
}

fn store_message(tx: &Transaction<'_>, binding: &TextBinding<'_>, message: &TextRow) -> Stored<()> {
    let changed = tx.execute(
        "INSERT INTO orchestration_v2_projection_messages
            (message_id,thread_id,run_id,node_id,role,streaming,created_at,updated_at,payload_json,search_text)
         VALUES (?1,?2,?3,?4,'assistant',?5,?6,?7,?8,NULL)
         ON CONFLICT(message_id) DO UPDATE SET
           streaming=excluded.streaming,updated_at=excluded.updated_at,payload_json=excluded.payload_json
         WHERE orchestration_v2_projection_messages.thread_id=excluded.thread_id
           AND orchestration_v2_projection_messages.run_id=excluded.run_id
           AND orchestration_v2_projection_messages.node_id=excluded.node_id
           AND orchestration_v2_projection_messages.role='assistant'",
        params![message.id,binding.thread.as_str(),binding.run.as_str(),binding.node.as_str(),
            message.streaming,format_timestamp(message.created),format_timestamp(message.updated),
            message.payload_json],
    )?;
    if changed != 1 {
        return Err(conflict());
    }
    Ok(())
}

fn date(value: &str) -> Stored<jiff::Timestamp> {
    if !value.ends_with('Z') {
        return Err(unsupported());
    }
    let time = value
        .parse::<jiff::Timestamp>()
        .map_err(|_| unsupported())?;
    // Effect DateTime's wire timestamp has millisecond precision; do not
    // silently merge source times which differ below that precision.
    if format_timestamp(time).parse::<jiff::Timestamp>().ok() != Some(time) {
        return Err(unsupported());
    }
    Ok(time)
}

fn format_timestamp(time: jiff::Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn entity(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn unsupported() -> StoreError {
    StoreError("unsupported plain assistant message projection".into())
}

fn conflict() -> StoreError {
    StoreError("plain assistant message projection conflict".into())
}
