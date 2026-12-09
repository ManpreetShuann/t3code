//! The persisted fold: committed domain events onto the
//! `orchestration_v2_projection_*` rows of `statev2.sqlite`.
//!
//! Ported from `ProjectionStore.ts`'s `apply` (the SQL path, not the in-memory
//! `applyToProjection`), `EventSink.recordProjectedSequence` and
//! `TurnItemPositionStore.normalize`. Each row keeps the original's column
//! layout so the read side in `services/orchestration` and a database the
//! original wrote stay interchangeable.
//!
//! The merges a lifecycle write must not regress (recorded run fields,
//! completion delivery, token usage, background-task attribution, visits and
//! pull-request links) reuse the in-memory projector's helpers, so the two
//! folds cannot drift apart.
//!
//! Gap: the provider batch that defers thread touches is not ported; every
//! event touches its thread row immediately, which is the original's unbatched
//! behaviour.

use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{OptionalExtension, Transaction, params, types::Value as Sql};
use serde_json::{Value, json};

use super::super::orchestration::db::{StoreError, Stored};
use super::event::{DomainEvent, RecordTarget, StoredEvent};
use super::ids::Timestamp;
use super::projector;
use super::state::{ThreadState, field, record_id};

/// `ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION`.
pub const PROJECTION_SCHEMA_VERSION: i64 = 2;

/// Applies committed events in order and records the projected sequence, as
/// `EventSink.applyStoredEvents` does inside the commit transaction.
pub fn apply_stored(tx: &Transaction<'_>, stored: &[StoredEvent]) -> Stored<()> {
    for event in stored {
        apply(tx, &event.event)?;
    }
    if let Some(last) = stored.last() {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_metadata (
               projection_name, schema_version, last_sequence, updated_at
             ) VALUES ('thread-projections', ?1, ?2, ?3)
             ON CONFLICT(projection_name) DO UPDATE SET
               schema_version = excluded.schema_version,
               last_sequence = excluded.last_sequence,
               updated_at = excluded.updated_at",
            params![
                PROJECTION_SCHEMA_VERSION,
                i64::try_from(last.sequence).unwrap_or(i64::MAX),
                Timestamp::now().as_str(),
            ],
        )?;
    }
    Ok(())
}

/// `TurnItemPositionStore.normalize` for every `turn-item.updated` in a batch,
/// before the batch is appended: each item takes a stable position inside its
/// run's ordinal range (`runOrdinal * 1_000_000`).
pub fn normalize_turn_items(tx: &Transaction<'_>, events: &mut [DomainEvent]) -> Stored<()> {
    let run_ordinals: Vec<(String, i64)> = events
        .iter()
        .filter(|event| matches!(event.kind.as_str(), "run.created" | "run.updated"))
        .filter_map(|event| {
            Some((
                record_id(&event.payload)?.to_owned(),
                event.payload.get("ordinal")?.as_i64()?,
            ))
        })
        .collect();
    for event in events.iter_mut() {
        if event.kind.as_str() != "turn-item.updated" {
            continue;
        }
        let item = &event.payload;
        let (Some(thread_id), Some(item_id)) = (field(item, "threadId"), record_id(item)) else {
            continue;
        };
        let run_id = field(item, "runId");
        let supplied = run_id.and_then(|run| {
            run_ordinals
                .iter()
                .rev()
                .find(|(id, _)| id == run)
                .map(|(_, ordinal)| *ordinal)
        });
        let ordinal = allocate_position(
            tx,
            thread_id,
            item_id,
            run_id,
            supplied,
            field(item, "status") == Some("pending"),
        )?;
        if item.get("ordinal").and_then(Value::as_i64) != Some(ordinal)
            && let Some(object) = event.payload.as_object_mut()
        {
            object.insert("ordinal".to_owned(), json!(ordinal));
        }
    }
    Ok(())
}

/// `TurnItemPositionStore.allocate` with `placement: "append"`.
fn allocate_position(
    tx: &Transaction<'_>,
    thread_id: &str,
    item_id: &str,
    run_id: Option<&str>,
    supplied_run_ordinal: Option<i64>,
    keep_existing: bool,
) -> Stored<i64> {
    let existing: Option<i64> = tx
        .query_row(
            "SELECT ordinal FROM orchestration_v2_turn_item_positions
             WHERE thread_id = ?1 AND turn_item_id = ?2 LIMIT 1",
            params![thread_id, item_id],
            |row| row.get(0),
        )
        .optional()?;
    let run_ordinal = match (run_id, supplied_run_ordinal) {
        (_, Some(ordinal)) => Some(ordinal),
        (None, None) => None,
        (Some(run), None) => tx
            .query_row(
                "SELECT ordinal FROM orchestration_v2_projection_runs
                 WHERE thread_id = ?1 AND run_id = ?2 LIMIT 1",
                params![thread_id, run],
                |row| row.get(0),
            )
            .optional()?,
    };
    let lower = run_ordinal.map_or(0, |ordinal| ordinal * 1_000_000);
    let upper = run_ordinal.map_or(999_999, |_| lower + 999_999);
    match existing {
        Some(current)
            if keep_existing || run_ordinal.is_none() || (lower..=upper).contains(&current) =>
        {
            return Ok(current);
        }
        Some(current) => {
            tx.execute(
                "UPDATE orchestration_v2_turn_item_positions
                 SET ordinal = (
                   SELECT CASE WHEN MAX(ordinal) = ?1 THEN ?1
                               ELSE COALESCE(MAX(ordinal), ?2) + 1 END
                   FROM orchestration_v2_turn_item_positions
                   WHERE thread_id = ?3 AND ordinal >= ?2 AND ordinal <= ?4
                 )
                 WHERE thread_id = ?3 AND turn_item_id = ?5",
                params![current, lower, thread_id, upper, item_id],
            )?;
        }
        None => {
            tx.execute(
                "INSERT INTO orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal)
                 SELECT ?1, ?2, COALESCE(MAX(ordinal), ?3) + 1
                 FROM orchestration_v2_turn_item_positions
                 WHERE thread_id = ?1 AND ordinal >= ?3 AND ordinal <= ?4
                 ON CONFLICT(thread_id, turn_item_id) DO NOTHING",
                params![thread_id, item_id, lower, upper],
            )?;
        }
    }
    tx.query_row(
        "SELECT ordinal FROM orchestration_v2_turn_item_positions
         WHERE thread_id = ?1 AND turn_item_id = ?2 LIMIT 1",
        params![thread_id, item_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| StoreError("Position allocation returned no row.".into()))
}

/// One event onto its row, then the thread touch every non-thread event makes.
pub fn apply(tx: &Transaction<'_>, event: &DomainEvent) -> Stored<()> {
    let thread_id = event.thread_id().as_str();
    let payload = &event.payload;
    let target = event.kind.record();
    match target {
        RecordTarget::Thread => write_thread(tx, event.kind.as_str(), payload)?,
        RecordTarget::ThreadPullRequestLink | RecordTarget::ThreadVisit => {
            let mut state = ThreadState {
                thread: read_payload(tx, "threads", "thread_id", thread_id)?,
                ..ThreadState::default()
            };
            if target == RecordTarget::ThreadVisit {
                projector::apply_thread_visit(&mut state, payload);
            } else {
                projector::apply_pull_request_link(&mut state, payload);
            }
            if let Some(thread) = state.thread {
                write_thread(tx, event.kind.as_str(), &thread)?;
            }
        }
        RecordTarget::Runs => {
            let previous = read_payload(tx, "runs", "run_id", record_id(payload).unwrap_or(""))?;
            let run = projector::preserve_run_recorded_fields(previous.as_ref(), payload);
            upsert(
                tx,
                "runs",
                &[
                    ("run_id", text(&run, "id")),
                    ("thread_id", text(&run, "threadId")),
                    ("ordinal", int(&run, "ordinal")),
                    ("provider", text(&run, "providerInstanceId")),
                    ("provider_instance_id", text(&run, "providerInstanceId")),
                    ("provider_thread_id", text(&run, "providerThreadId")),
                    ("status", text(&run, "status")),
                    ("requested_at", text(&run, "requestedAt")),
                    ("completed_at", text(&run, "completedAt")),
                ],
                &run,
            )?;
        }
        RecordTarget::RunPatch => {
            if let (Some(name), Some(run_id)) = (event.kind.patch_field(), field(payload, "runId"))
            {
                let value = payload.get(name).cloned().unwrap_or(Value::Null);
                tx.execute(
                    &format!(
                        "UPDATE orchestration_v2_projection_runs
                         SET payload_json = json_set(payload_json, '$.{name}', json(?1))
                         WHERE run_id = ?2 AND thread_id = ?3"
                    ),
                    params![value.to_string(), run_id, thread_id],
                )?;
            }
        }
        RecordTarget::Attempts => upsert(
            tx,
            "run_attempts",
            &[
                ("attempt_id", text(payload, "id")),
                ("thread_id", Sql::Text(thread_id.to_owned())),
                ("run_id", text(payload, "runId")),
                ("attempt_ordinal", int(payload, "attemptOrdinal")),
                ("root_node_id", text(payload, "rootNodeId")),
                ("provider", text(payload, "providerInstanceId")),
                ("provider_instance_id", text(payload, "providerInstanceId")),
                ("provider_thread_id", text(payload, "providerThreadId")),
                ("provider_turn_id", text(payload, "providerTurnId")),
                ("status", text(payload, "status")),
            ],
            payload,
        )?,
        RecordTarget::Nodes => upsert(
            tx,
            "nodes",
            &[
                ("node_id", text(payload, "id")),
                ("thread_id", text(payload, "threadId")),
                ("run_id", text(payload, "runId")),
                ("parent_node_id", text(payload, "parentNodeId")),
                ("root_node_id", text(payload, "rootNodeId")),
                ("kind", text(payload, "kind")),
                ("status", text(payload, "status")),
                ("provider_thread_id", text(payload, "providerThreadId")),
                ("provider_turn_id", text(payload, "providerTurnId")),
                ("started_at", text(payload, "startedAt")),
                ("completed_at", text(payload, "completedAt")),
            ],
            payload,
        )?,
        RecordTarget::Subagents => {
            let previous = read_payload(
                tx,
                "subagents",
                "subagent_id",
                record_id(payload).unwrap_or(""),
            )?;
            let subagent = projector::preserve_completion_delivery(previous.as_ref(), payload);
            let delivery = subagent
                .get("completionDelivery")
                .and_then(|delivery| delivery.get("state"))
                .and_then(Value::as_str)
                .map_or(Sql::Null, |state| Sql::Text(state.to_owned()));
            upsert(
                tx,
                "subagents",
                &[
                    ("subagent_id", text(&subagent, "id")),
                    ("thread_id", text(&subagent, "threadId")),
                    ("run_id", text(&subagent, "runId")),
                    ("parent_node_id", text(&subagent, "parentNodeId")),
                    ("provider", text(&subagent, "providerInstanceId")),
                    ("driver", text(&subagent, "driver")),
                    (
                        "provider_instance_id",
                        text(&subagent, "providerInstanceId"),
                    ),
                    ("provider_thread_id", text(&subagent, "providerThreadId")),
                    ("child_thread_id", text(&subagent, "childThreadId")),
                    ("origin", text(&subagent, "origin")),
                    ("status", text(&subagent, "status")),
                    ("started_at", text(&subagent, "startedAt")),
                    ("completed_at", text(&subagent, "completedAt")),
                    ("updated_at", text(&subagent, "updatedAt")),
                    ("completion_delivery_state", delivery),
                ],
                &subagent,
            )?;
        }
        RecordTarget::ProviderSessions => {
            upsert(
                tx,
                "provider_sessions",
                &[
                    ("provider_session_id", text(payload, "id")),
                    ("thread_id", Sql::Text(thread_id.to_owned())),
                    ("provider", text(payload, "providerInstanceId")),
                    ("driver", text(payload, "driver")),
                    ("provider_instance_id", text(payload, "providerInstanceId")),
                    ("status", text(payload, "status")),
                    ("updated_at", text(payload, "updatedAt")),
                ],
                payload,
            )?;
            if event.kind.as_str() == "provider-session.attached" {
                tx.execute(
                    "INSERT OR IGNORE INTO orchestration_v2_projection_provider_session_bindings (
                       provider_session_id, thread_id
                     ) VALUES (?1, ?2)",
                    params![record_id(payload), thread_id],
                )?;
            }
        }
        RecordTarget::ProviderSessionRemoved => {
            tx.execute(
                "DELETE FROM orchestration_v2_projection_provider_session_bindings
                 WHERE provider_session_id = ?1 AND thread_id = ?2",
                params![field(payload, "providerSessionId"), thread_id],
            )?;
        }
        RecordTarget::ProviderThreads => write_provider_thread(tx, event)?,
        RecordTarget::ProviderTurns => {
            let previous = read_payload(
                tx,
                "provider_turns",
                "provider_turn_id",
                record_id(payload).unwrap_or(""),
            )?;
            let turn = projector::preserve_token_usage(previous.as_ref(), payload);
            upsert(
                tx,
                "provider_turns",
                &[
                    ("provider_turn_id", text(&turn, "id")),
                    ("thread_id", Sql::Text(thread_id.to_owned())),
                    ("provider_thread_id", text(&turn, "providerThreadId")),
                    ("node_id", text(&turn, "nodeId")),
                    ("run_attempt_id", text(&turn, "runAttemptId")),
                    ("ordinal", int(&turn, "ordinal")),
                    ("status", text(&turn, "status")),
                    ("started_at", text(&turn, "startedAt")),
                    ("completed_at", text(&turn, "completedAt")),
                ],
                &turn,
            )?;
        }
        RecordTarget::RuntimeRequests => upsert(
            tx,
            "runtime_requests",
            &[
                ("runtime_request_id", text(payload, "id")),
                ("thread_id", Sql::Text(thread_id.to_owned())),
                ("node_id", text(payload, "nodeId")),
                ("provider_turn_id", text(payload, "providerTurnId")),
                ("kind", text(payload, "kind")),
                ("status", text(payload, "status")),
                ("created_at", text(payload, "createdAt")),
                ("resolved_at", text(payload, "resolvedAt")),
            ],
            payload,
        )?,
        RecordTarget::Messages => {
            let streaming = payload
                .get("streaming")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let search_text = if streaming {
                Sql::Null
            } else {
                field(payload, "text")
                    .and_then(readable_search_text)
                    .map_or(Sql::Null, Sql::Text)
            };
            upsert(
                tx,
                "messages",
                &[
                    ("message_id", text(payload, "id")),
                    ("thread_id", text(payload, "threadId")),
                    ("run_id", text(payload, "runId")),
                    ("node_id", text(payload, "nodeId")),
                    ("role", text(payload, "role")),
                    ("streaming", Sql::Integer(i64::from(streaming))),
                    ("created_at", text(payload, "createdAt")),
                    ("updated_at", text(payload, "updatedAt")),
                    ("search_text", search_text),
                ],
                payload,
            )?;
        }
        RecordTarget::Plans => upsert(
            tx,
            "plans",
            &[
                ("plan_id", text(payload, "id")),
                ("thread_id", text(payload, "threadId")),
                ("run_id", text(payload, "runId")),
                ("node_id", text(payload, "nodeId")),
                ("kind", text(payload, "kind")),
                ("status", text(payload, "status")),
            ],
            payload,
        )?,
        RecordTarget::TurnItems => {
            let encoded = payload.to_string();
            let inline =
                field(payload, "type") == Some("dynamic_tool") && is_inline_work_output(&encoded);
            upsert(
                tx,
                "turn_items",
                &[
                    ("turn_item_id", text(payload, "id")),
                    ("thread_id", text(payload, "threadId")),
                    ("run_id", text(payload, "runId")),
                    ("node_id", text(payload, "nodeId")),
                    ("provider_thread_id", text(payload, "providerThreadId")),
                    ("provider_turn_id", text(payload, "providerTurnId")),
                    ("parent_item_id", text(payload, "parentItemId")),
                    ("ordinal", int(payload, "ordinal")),
                    ("type", text(payload, "type")),
                    ("status", text(payload, "status")),
                    ("updated_at", text(payload, "updatedAt")),
                    ("inline_work_output", Sql::Integer(i64::from(inline))),
                ],
                payload,
            )?;
        }
        RecordTarget::CheckpointScopes => upsert(
            tx,
            "checkpoint_scopes",
            &[
                ("scope_id", text(payload, "id")),
                ("thread_id", text(payload, "threadId")),
                ("run_id", text(payload, "runId")),
                ("node_id", text(payload, "nodeId")),
                ("provider_thread_id", text(payload, "providerThreadId")),
                ("kind", text(payload, "kind")),
                ("ordinal_within_parent", int(payload, "ordinalWithinParent")),
                (
                    "advances_app_run_count",
                    Sql::Integer(i64::from(
                        payload
                            .get("advancesAppRunCount")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    )),
                ),
                ("created_at", text(payload, "createdAt")),
            ],
            payload,
        )?,
        RecordTarget::Checkpoints => upsert(
            tx,
            "checkpoints",
            &[
                ("checkpoint_id", text(payload, "id")),
                ("thread_id", text(payload, "threadId")),
                ("scope_id", text(payload, "scopeId")),
                ("run_id", text(payload, "runId")),
                ("node_id", text(payload, "nodeId")),
                ("ordinal_within_scope", int(payload, "ordinalWithinScope")),
                ("app_run_ordinal", int(payload, "appRunOrdinal")),
                ("status", text(payload, "status")),
                ("captured_at", text(payload, "capturedAt")),
            ],
            payload,
        )?,
        RecordTarget::ContextHandoffs => upsert(
            tx,
            "context_handoffs",
            &[
                ("context_handoff_id", text(payload, "id")),
                ("thread_id", text(payload, "threadId")),
                ("target_run_id", text(payload, "targetRunId")),
                ("to_provider_thread_id", text(payload, "toProviderThreadId")),
                ("strategy", text(payload, "strategy")),
                ("status", text(payload, "status")),
                ("updated_at", text(payload, "updatedAt")),
            ],
            payload,
        )?,
        RecordTarget::ContextTransfers => upsert(
            tx,
            "context_transfers",
            &[
                ("context_transfer_id", text(payload, "id")),
                ("source_thread_id", text(payload, "sourceThreadId")),
                ("target_thread_id", text(payload, "targetThreadId")),
                ("target_run_id", text(payload, "targetRunId")),
                ("type", text(payload, "type")),
                ("status", text(payload, "status")),
                ("updated_at", text(payload, "updatedAt")),
            ],
            payload,
        )?,
        RecordTarget::None => {}
    }
    if !event.kind.as_str().starts_with("thread.") {
        let at = event.base.occurred_at.as_str();
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET updated_at = ?1, payload_json = json_set(payload_json, '$.updatedAt', ?1)
             WHERE thread_id = ?2",
            params![at, thread_id],
        )?;
    }
    Ok(())
}

fn write_thread(tx: &Transaction<'_>, kind: &str, thread: &Value) -> Stored<()> {
    let thread_id = record_id(thread).unwrap_or_default();
    if kind == "thread.settled"
        && field(thread, "settledOverride") == Some("settled")
        && thread
            .get("worktreePath")
            .is_some_and(|path| !path.is_null())
        && let Some(settled_at) = field(thread, "settledAt")
    {
        // Queued with the settlement so a stop before its event is handled
        // still runs the settle script on restart.
        tx.execute(
            "INSERT INTO pending_settle_scripts (thread_id, settled_at)
             SELECT ?1, ?2 WHERE NOT EXISTS (
               SELECT 1 FROM orchestration_v2_projection_threads
               WHERE thread_id = ?1 AND json_extract(payload_json, '$.settledAt') = ?2
             )
             ON CONFLICT (thread_id) DO UPDATE SET settled_at = excluded.settled_at",
            params![thread_id, settled_at],
        )?;
    }
    upsert(
        tx,
        "threads",
        &[
            ("thread_id", text(thread, "id")),
            ("project_id", text(thread, "projectId")),
            ("title", text(thread, "title")),
            ("default_provider", text(thread, "providerInstanceId")),
            ("provider_instance_id", text(thread, "providerInstanceId")),
            ("runtime_mode", text(thread, "runtimeMode")),
            ("interaction_mode", text(thread, "interactionMode")),
            (
                "active_provider_thread_id",
                text(thread, "activeProviderThreadId"),
            ),
            ("created_at", text(thread, "createdAt")),
            ("updated_at", text(thread, "updatedAt")),
            ("archived_at", text(thread, "archivedAt")),
            ("deleted_at", text(thread, "deletedAt")),
        ],
        thread,
    )?;
    if kind == "thread.created"
        && let Some(fork) = thread.get("forkedFrom")
        && field(fork, "type") == Some("run")
    {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET fork_run_ids_json = (
               SELECT json_group_array(run_id) FROM orchestration_v2_projection_runs
               WHERE thread_id = ?2 AND ordinal <= (
                 SELECT ordinal FROM orchestration_v2_projection_runs
                 WHERE thread_id = ?2 AND run_id = ?3
               ) AND status <> 'rolled_back'
             )
             WHERE thread_id = ?1 AND fork_run_ids_json IS NULL",
            params![thread_id, field(fork, "threadId"), field(fork, "runId")],
        )?;
    }
    Ok(())
}

fn write_provider_thread(tx: &Transaction<'_>, event: &DomainEvent) -> Stored<()> {
    let payload = &event.payload;
    let previous = read_payload(
        tx,
        "provider_threads",
        "provider_thread_id",
        record_id(payload).unwrap_or(""),
    )?;
    let provider_thread = projector::attribute_pending_background_tasks(
        payload,
        previous.as_ref(),
        event.base.run_id.as_ref(),
    );
    upsert(
        tx,
        "provider_threads",
        &[
            ("provider_thread_id", text(&provider_thread, "id")),
            ("thread_id", text(&provider_thread, "appThreadId")),
            ("owner_node_id", text(&provider_thread, "ownerNodeId")),
            ("provider", text(&provider_thread, "providerInstanceId")),
            ("driver", text(&provider_thread, "driver")),
            (
                "provider_instance_id",
                text(&provider_thread, "providerInstanceId"),
            ),
            (
                "provider_session_id",
                text(&provider_thread, "providerSessionId"),
            ),
            ("status", text(&provider_thread, "status")),
            (
                "first_run_ordinal",
                int(&provider_thread, "firstRunOrdinal"),
            ),
            ("last_run_ordinal", int(&provider_thread, "lastRunOrdinal")),
            ("updated_at", text(&provider_thread, "updatedAt")),
        ],
        &provider_thread,
    )?;
    if let (Some(app_thread), Some(id)) = (
        field(&provider_thread, "appThreadId"),
        record_id(&provider_thread),
    ) && !projector::is_queued_placeholder(&provider_thread)
        && let Some(mut thread) = read_payload(tx, "threads", "thread_id", app_thread)?
        && let Some(object) = thread.as_object_mut()
    {
        object.insert("activeProviderThreadId".to_owned(), json!(id));
        if let Some(updated) = provider_thread.get("updatedAt") {
            object.insert("updatedAt".to_owned(), updated.clone());
        }
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET active_provider_thread_id = ?1, updated_at = ?2, payload_json = ?3
             WHERE thread_id = ?4",
            params![
                id,
                field(&thread, "updatedAt"),
                thread.to_string(),
                app_thread
            ],
        )?;
    }
    Ok(())
}

/// `INSERT ... ON CONFLICT(<first column>) DO UPDATE SET` every other column,
/// with the payload in `payload_json`.
fn upsert(
    tx: &Transaction<'_>,
    table: &str,
    columns: &[(&str, Sql)],
    payload: &Value,
) -> Stored<()> {
    let Some(((key, _), rest)) = columns.split_first() else {
        return Ok(());
    };
    let names: Vec<&str> = columns
        .iter()
        .map(|(name, _)| *name)
        .chain(["payload_json"])
        .collect();
    let holes: Vec<String> = (1..=names.len()).map(|at| format!("?{at}")).collect();
    let updates: Vec<String> = rest
        .iter()
        .map(|(name, _)| *name)
        .chain(["payload_json"])
        .map(|name| format!("{name} = excluded.{name}"))
        .collect();
    let statement = format!(
        "INSERT INTO orchestration_v2_projection_{table} ({}) VALUES ({})
         ON CONFLICT({key}) DO UPDATE SET {}",
        names.join(", "),
        holes.join(", "),
        updates.join(", "),
    );
    let mut values: Vec<Sql> = columns.iter().map(|(_, value)| value.clone()).collect();
    values.push(Sql::Text(payload.to_string()));
    tx.execute(&statement, rusqlite::params_from_iter(values))?;
    Ok(())
}

fn read_payload(tx: &Transaction<'_>, table: &str, key: &str, id: &str) -> Stored<Option<Value>> {
    let row: Option<String> = tx
        .query_row(
            &format!(
                "SELECT payload_json FROM orchestration_v2_projection_{table}
                 WHERE {key} = ?1 LIMIT 1"
            ),
            [id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(row.and_then(|text| serde_json::from_str(&text).ok()))
}

fn text(record: &Value, name: &str) -> Sql {
    match record.get(name) {
        Some(Value::String(value)) => Sql::Text(value.clone()),
        Some(Value::Number(number)) => Sql::Text(number.to_string()),
        _ => Sql::Null,
    }
}

fn int(record: &Value, name: &str) -> Sql {
    record
        .get(name)
        .and_then(Value::as_i64)
        .map_or(Sql::Null, Sql::Integer)
}

/// `isInlineWorkOutput`: dynamic tool output the client renders inline, so its
/// work group never defers.
fn is_inline_work_output(payload_json: &str) -> bool {
    static INLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)htmlRender|t3McpApp|"viewedImagePath"|sentMessage"#).expect("valid")
    });
    static TOOL_NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)"toolName":""#).expect("valid"));
    static INLINE_TOOL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)(?:delegate.task|send.to.user)""#).expect("valid"));
    if INLINE.is_match(payload_json) {
        return true;
    }
    TOOL_NAME
        .find(payload_json)
        .is_some_and(|found| INLINE_TOOL.is_match(&payload_json[found.end()..]))
}

/// `readableSearchText` (`messageSearchIndex.ts`): the text as it reads, with
/// assistant quotes and escaped link labels unwrapped. `None` when that is
/// the stored text.
pub fn readable_search_text(text: &str) -> Option<String> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(!?\[)((?:[^\[\]\n]|\[[^\[\]\n]*\])*)(\]\((?:<(?:\\.|[^<>\\\n])*>|(?:\\\S|[^()\s\\]|\([^()\s]*\))*)"#,
            r#"(?:[ \t]+(?:"[^"\n]*"|'[^'\n]*'|\((?:\\.|[^()\\\n])*\)))?[ \t]*\))"#,
        ))
        .expect("valid")
    });
    static ESCAPE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\\([\\*_~&])|&#9(1|3);").expect("valid"));
    let plain = assistant_citations_to_plain_text(text);
    let readable = LINK.replace_all(&plain, |caps: &regex::Captures<'_>| {
        let label = &caps[2];
        let decoded = ESCAPE.replace_all(label, |escape: &regex::Captures<'_>| {
            match (escape.get(1), escape.get(2)) {
                (Some(escaped), _) => escaped.as_str().to_owned(),
                (None, Some(code)) if code.as_str() == "1" => "[".to_owned(),
                _ => "]".to_owned(),
            }
        });
        if decoded == label {
            caps[0].to_owned()
        } else {
            decoded.into_owned()
        }
    });
    (readable != text).then(|| readable.into_owned())
}

const CITATION_HREF_PREFIX: &str = "t3-citation://v1/";

/// `assistantCitationsToPlainText`: a well-formed `[Assistant quote](...)`
/// becomes its quoted text, plus its comment when there is one.
fn assistant_citations_to_plain_text(prompt: &str) -> String {
    static CITATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\[Assistant quote\]\((t3-citation://v1/[^\s)]+)\)").expect("valid")
    });
    CITATION
        .replace_all(
            prompt,
            |caps: &regex::Captures<'_>| match parse_citation_href(&caps[1]) {
                Some((quoted, None)) => quoted,
                Some((quoted, Some(comment))) => format!("{quoted}\nComment: {comment}"),
                None => caps[0].to_owned(),
            },
        )
        .into_owned()
}

/// The quoted text and comment of a citation href, under the structural checks
/// of `parseAssistantCitationHref`.
fn parse_citation_href(href: &str) -> Option<(String, Option<String>)> {
    let rest = href.strip_prefix(CITATION_HREF_PREFIX)?;
    let parsed = url::Url::parse(href).ok()?;
    let path = rest.split('?').next()?;
    if parsed.scheme() != "t3-citation"
        || parsed.host_str() != Some("v1")
        || path.split('/').count() != 3
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
    let count = |key: &str| pairs.iter().filter(|(name, _)| name == key).count();
    let get = |key: &str| {
        pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    let required = ["text", "start", "end", "prefix", "suffix"];
    let comment = get("comment");
    if pairs.len() != required.len() + usize::from(comment.is_some())
        || required.iter().any(|key| count(key) != 1)
        || count("comment") > 1
    {
        return None;
    }
    let digits = |value: Option<String>| {
        value.is_some_and(|value| {
            (1..=16).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit())
        })
    };
    if !digits(get("start")) || !digits(get("end")) {
        return None;
    }
    Some((get("text")?, comment))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::orch_engine::event::{EventBase, EventKind};
    use crate::services::orch_engine::ids::{EventId, ThreadId};
    use crate::services::orchestration::db::Store;

    fn event(kind: &str, thread: &str, at: &str, payload: Value) -> DomainEvent {
        DomainEvent::new(
            EventBase::server(
                EventId::new(format!("evt-{kind}-{at}")),
                ThreadId::new(thread),
                Timestamp::new(at),
            ),
            EventKind::parse(kind).expect("declared"),
            payload,
        )
    }

    fn thread_payload(title: &str, at: &str) -> Value {
        json!({
            "id": "thread-1", "projectId": "project-1", "title": title,
            "providerInstanceId": "codex", "runtimeMode": "full-access",
            "interactionMode": "default", "activeProviderThreadId": null,
            "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": at,
            "archivedAt": null, "deletedAt": null,
        })
    }

    #[test]
    fn thread_message_and_touch_rows_round_trip_through_the_read_side() {
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open(dir.path()).expect("open");
        let tx = store.connection().unchecked_transaction().expect("tx");
        let created = event(
            "thread.created",
            "thread-1",
            "2026-01-01T00:00:00.000Z",
            thread_payload("First", "2026-01-01T00:00:00.000Z"),
        );
        apply(&tx, &created).expect("thread");
        let message = event(
            "message.updated",
            "thread-1",
            "2026-01-01T00:00:05.000Z",
            json!({
                "id": "message-1", "threadId": "thread-1", "runId": null, "nodeId": null,
                "role": "user", "text": "see [a\\_b](file.py)", "streaming": false,
                "createdAt": "2026-01-01T00:00:05.000Z", "updatedAt": "2026-01-01T00:00:05.000Z",
            }),
        );
        apply(&tx, &message).expect("message");
        let (search, touched): (Option<String>, String) = tx
            .query_row(
                "SELECT m.search_text, t.updated_at
                 FROM orchestration_v2_projection_messages AS m
                 JOIN orchestration_v2_projection_threads AS t USING (thread_id)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("row");
        assert_eq!(search.as_deref(), Some("see a_b"));
        assert_eq!(touched, "2026-01-01T00:00:05.000Z");
        tx.commit().expect("commit");
        let crate::services::orchestration::projection::Projected::Found(projection) =
            crate::services::orchestration::projection::thread_projection(
                store.connection(),
                "thread-1",
            )
            .expect("read")
        else {
            panic!("thread missing");
        };
        assert_eq!(projection["thread"]["title"], "First");
        assert_eq!(projection["messages"][0]["id"], "message-1");
    }

    #[test]
    fn run_lifecycle_write_keeps_submitted_output() {
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open(dir.path()).expect("open");
        let tx = store.connection().unchecked_transaction().expect("tx");
        let run = |status: &str| {
            json!({
                "id": "run-1", "threadId": "thread-1", "ordinal": 1,
                "providerInstanceId": "codex", "providerThreadId": null, "status": status,
                "requestedAt": "2026-01-01T00:00:00.000Z", "completedAt": null,
            })
        };
        apply(&tx, &event("run.created", "thread-1", "t1", run("queued"))).expect("run");
        apply(
            &tx,
            &event(
                "run.output-submitted",
                "thread-1",
                "t2",
                json!({"runId": "run-1", "output": {"text": "done"}}),
            ),
        )
        .expect("output");
        apply(
            &tx,
            &event("run.updated", "thread-1", "t3", run("completed")),
        )
        .expect("update");
        let payload: String = tx
            .query_row(
                "SELECT payload_json FROM orchestration_v2_projection_runs",
                [],
                |row| row.get(0),
            )
            .expect("row");
        let payload: Value = serde_json::from_str(&payload).expect("json");
        assert_eq!(payload["status"], "completed");
        assert_eq!(payload["output"]["text"], "done");
    }

    #[test]
    fn turn_items_take_positions_inside_their_run_range() {
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open(dir.path()).expect("open");
        let tx = store.connection().unchecked_transaction().expect("tx");
        let item = |id: &str| {
            event(
                "turn-item.updated",
                "thread-1",
                "t",
                json!({"id": id, "threadId": "thread-1", "runId": "run-2", "ordinal": 0,
                       "status": "completed", "type": "user_message"}),
            )
        };
        let run = event(
            "run.created",
            "thread-1",
            "t",
            json!({"id": "run-2", "ordinal": 2}),
        );
        let mut events = vec![run, item("a"), item("b"), item("a")];
        normalize_turn_items(&tx, &mut events).expect("normalize");
        let ordinals: Vec<i64> = events[1..]
            .iter()
            .map(|event| event.payload["ordinal"].as_i64().expect("ordinal"))
            .collect();
        assert_eq!(ordinals, [2_000_001, 2_000_002, 2_000_001]);
    }

    #[test]
    fn citation_text_replaces_a_well_formed_quote_only() {
        let href = "t3-citation://v1/env/thread/msg?text=hello+world&start=0&end=5&prefix=&suffix=&comment=nice";
        assert_eq!(
            readable_search_text(&format!("[Assistant quote]({href}) ok")).as_deref(),
            Some("hello world\nComment: nice ok")
        );
        assert_eq!(
            readable_search_text("[Assistant quote](t3-citation://v1/x?text=a)"),
            None
        );
        assert_eq!(readable_search_text("plain"), None);
    }
}
