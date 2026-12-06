//! Transaction-local admission of an existing empty root for the first-send fixture.
//! The caller still owns authorization, identity allocation, receipt and writes.

use rusqlite::Transaction;
use serde_json::Value;

use super::super::orchestration::db::{StoreError, Stored};
use super::ids::{ProviderInstanceId, ThreadId};

const MAX_THREAD_BYTES: i64 = 128 * 1024;

pub fn require_pristine_first_send(
    tx: &Transaction<'_>,
    thread: &ThreadId,
    instance: &ProviderInstanceId,
) -> Stored<()> {
    let thread = thread.as_str();
    let instance = instance.as_str();
    if !valid_id(thread) || !valid_id(instance) {
        return Err(refused());
    }

    // Look up the single indexed row first. Keep the bound check in SQL so
    // arbitrarily large payloads never cross into the Rust decoder.
    let (payload, project, mode, interaction, updated) = tx
        .query_row(
            "SELECT payload_json, project_id, runtime_mode, interaction_mode, updated_at
             FROM orchestration_v2_projection_threads
             WHERE thread_id=?1 AND provider_instance_id=?2
               AND archived_at IS NULL AND deleted_at IS NULL
               AND active_provider_thread_id IS NULL AND fork_run_ids_json IS NULL
               AND typeof(payload_json)='text'
               AND length(CAST(payload_json AS BLOB))<=?3",
            (thread, instance, MAX_THREAD_BYTES),
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .map_err(|_| refused())?;
    let record: Value = serde_json::from_str(&payload).map_err(|_| refused())?;
    let matches = [
        ("id", thread),
        ("providerInstanceId", instance),
        ("projectId", project.as_str()),
        ("runtimeMode", mode.as_str()),
        ("interactionMode", interaction.as_str()),
        ("updatedAt", updated.as_str()),
    ];
    if !matches
        .into_iter()
        .all(|(key, value)| record.get(key).and_then(Value::as_str) == Some(value))
        || ![
            "activeProviderThreadId",
            "archivedAt",
            "deletedAt",
            "forkedFrom",
            "worktreePath",
        ]
        .into_iter()
        .all(|key| record.get(key) == Some(&Value::Null))
        || [
            "activeRunId",
            "delegatedFrom",
            "handoff",
            "linkOrigin",
            "workflowRun",
        ]
        .into_iter()
        .any(|key| has_value(&record, key))
        || record.get("lineage").is_some_and(|lineage| {
            lineage.get("rootThreadId").and_then(Value::as_str) != Some(thread)
                || lineage.get("parentThreadId") != Some(&Value::Null)
                || lineage.get("relationshipToParent") != Some(&Value::Null)
                || has_value(lineage, "sideChat")
        })
    {
        return Err(refused());
    }

    // The existing ready session is resolved later by startup and is not a
    // turn. Everything in this list is scoped work, not global state; the
    // indexed EXISTS deliberately stops on the first match.
    let occupied: bool = tx
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_nodes WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_messages WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_turn_item_positions WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_plans WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers WHERE target_thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_context_transfers WHERE source_thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_projection_subagents WHERE child_thread_id=?1
                 UNION ALL SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1
             )",
            [thread],
            |row| row.get(0),
        )
        .map_err(|_| refused())?;
    if occupied { Err(refused()) } else { Ok(()) }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && id.trim() == id && !id.chars().any(char::is_control)
}

fn has_value(record: &Value, key: &str) -> bool {
    record.get(key).is_some_and(|value| !value.is_null())
}

fn refused() -> StoreError {
    StoreError("thread is not an ordinary pristine first-send fixture".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orchestration::db::Store;
    use serde_json::json;

    const TIME: &str = "2026-12-06T19:00:00.000Z";

    fn insert_thread(tx: &Transaction<'_>, id: &str, extra: Option<(&str, Value)>) {
        let mut payload = json!({
            "id": id, "projectId": "project", "providerInstanceId": "fixture-acp",
            "activeProviderThreadId": null, "archivedAt": null, "deletedAt": null,
            "forkedFrom": null, "worktreePath": null, "runtimeMode": "approval-required",
            "interactionMode": "default", "updatedAt": TIME
        });
        if let Some((key, value)) = extra {
            payload[key] = value;
        }
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
              created_at, updated_at, payload_json, provider_instance_id)
             VALUES (?1, 'project', 'Fixture', 'fixture-acp', 'approval-required', 'default',
              ?2, ?2, ?3, 'fixture-acp')",
            (id, TIME, payload.to_string()),
        )
        .unwrap();
    }

    fn insert_prompt(tx: &Transaction<'_>, thread: &str, id: &str) {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id, thread_id, role, streaming, created_at, updated_at, payload_json)
             VALUES (?1, ?2, 'user', 0, ?3, ?3, '{}')",
            (id, thread, TIME),
        )
        .unwrap();
    }

    fn check(tx: &Transaction<'_>, thread: &str) -> Stored<()> {
        require_pristine_first_send(
            tx,
            &ThreadId::new(thread),
            &ProviderInstanceId::new("fixture-acp"),
        )
    }

    #[test]
    fn pristine_root_accepts_ready_session_and_unrelated_work() {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        insert_thread(&tx, "root", None);
        insert_thread(&tx, "other", None);
        insert_prompt(&tx, "other", "other-message");
        tx.execute(
            "INSERT INTO orchestration_v2_projection_provider_sessions
             (provider_session_id, thread_id, provider, status, updated_at, payload_json)
             VALUES ('ready', 'root', 'fixture-acp', 'ready', ?1, '{}')",
            [TIME],
        )
        .unwrap();
        let total = tx.total_changes();
        check(&tx, "root").unwrap();
        assert!(check(&tx, "other").is_err());
        assert!(check(&tx, "missing").is_err());
        assert_eq!(tx.total_changes(), total);
    }

    #[test]
    fn refuses_scoped_work_or_non_root_and_divergent_payloads() {
        let db = Store::open_memory().unwrap();
        let tx = db.connection().unchecked_transaction().unwrap();
        insert_thread(&tx, "prompt", None);
        insert_prompt(&tx, "prompt", "own-message");
        insert_thread(&tx, "active", Some(("activeRunId", json!("run"))));
        insert_thread(
            &tx,
            "fork",
            Some(("forkedFrom", json!({"threadId": "parent"}))),
        );
        insert_thread(
            &tx,
            "wrong-instance",
            Some(("providerInstanceId", json!("other"))),
        );
        insert_thread(
            &tx,
            "oversized",
            Some(("title", json!("x".repeat(MAX_THREAD_BYTES as usize)))),
        );
        insert_thread(&tx, "position", None);
        tx.execute(
            "INSERT INTO orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal)
             VALUES ('position', 'orphan', 1)",
            [],
        )
        .unwrap();
        insert_thread(&tx, "archived", None);
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET archived_at=?1
             WHERE thread_id='archived'",
            [TIME],
        )
        .unwrap();
        for id in [
            "prompt",
            "active",
            "fork",
            "wrong-instance",
            "oversized",
            "position",
            "archived",
        ] {
            assert!(check(&tx, id).is_err(), "unexpectedly admitted {id}");
        }
    }
}
