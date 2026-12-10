//! The application event log, ported from `persistence/OrchestrationEventStore.ts`
//! and the thin `orchestration-v2/EventStore.ts` that wraps it.
//!
//! One table, `orchestration_events`, holds both aggregates. A thread's agent
//! events are the rows with `application_event_version = 2` and
//! `aggregate_kind = 'thread'`; a project's are `aggregate_kind = 'project'`.
//! An event's `runId`, `nodeId`, `driver`, `providerInstanceId` and
//! `rawEventId` live in `metadata_json`, not in columns.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value, json};

use super::db::{Store, StoreError, Stored};

/// `READ_PAGE_SIZE`: one page of a replay read.
const READ_PAGE_SIZE: i64 = 500;

/// A project aggregate's event, as `append_project_event` takes it.
pub struct ProjectEvent<'a> {
    pub event_id: &'a str,
    pub aggregate_id: &'a str,
    pub event_type: &'a str,
    pub occurred_at: &'a str,
    pub command_id: Option<&'a str>,
    pub causation_event_id: Option<&'a str>,
    pub correlation_id: Option<&'a str>,
    pub payload: &'a Value,
    pub metadata: &'a Value,
}

/// A domain event with no sequence yet, as `append` takes it.
pub struct AgentEvent {
    pub id: String,
    pub thread_id: String,
    pub event_type: String,
    pub occurred_at: String,
    pub payload: Value,
    pub run_id: Option<String>,
    pub node_id: Option<String>,
    pub driver: Option<String>,
    pub provider_instance_id: Option<String>,
    /// Set when a provider, not the server, raised the event.
    pub raw_event_id: Option<String>,
}

/// An event as the log holds it: `OrchestrationV2StoredEvent`.
pub struct StoredEvent {
    pub sequence: i64,
    pub command_id: Option<String>,
    pub event: Value,
}

/// One application event as a shell replay needs it.
pub struct ShellEvent {
    pub sequence: i64,
    pub aggregate_kind: String,
    pub stream_id: String,
    pub event_type: String,
    pub payload: Option<Value>,
}

/// Which rows a read wants.
#[derive(Default)]
pub struct ReadQuery {
    pub after_sequence: i64,
    pub through_sequence: Option<i64>,
    pub thread_id: Option<String>,
    pub command_id: Option<String>,
    pub event_type: Option<String>,
    pub limit: Option<i64>,
}

/// The columns every read selects, with the prompt-anchor restore the original
/// applies in SQL (`restoredPayloadJson`): a repeated subagent prompt is
/// stored once and the later rows point at that anchor's sequence.
const RESTORED_PAYLOAD_JSON: &str = "CASE
    WHEN orchestration_events.event_type IN ('subagent.updated', 'turn-item.updated')
      AND json_type(orchestration_events.payload_json, '$.promptSequence') = 'integer'
    THEN json_set(
      json_remove(orchestration_events.payload_json, '$.promptSequence'),
      '$.prompt',
      (SELECT json_extract(anchor.payload_json, '$.prompt')
       FROM orchestration_events AS anchor
       WHERE anchor.sequence = json_extract(orchestration_events.payload_json, '$.promptSequence'))
    )
    ELSE orchestration_events.payload_json
  END";

pub struct EventStore<'a> {
    sql: &'a Connection,
}

impl<'a> EventStore<'a> {
    pub fn new(store: &'a Store) -> Self {
        Self {
            sql: store.connection(),
        }
    }

    pub fn on_connection(sql: &'a Connection) -> Self {
        Self { sql }
    }

    /// `appendAgentEvents`: one row per event, each taking the next
    /// `stream_version` of its thread. The prompt-anchor deduplication the
    /// original keeps in memory is left out; it only shrinks stored bytes.
    pub fn append(
        &self,
        command_id: Option<&str>,
        events: &[AgentEvent],
    ) -> Stored<Vec<StoredEvent>> {
        let transaction = self.sql.unchecked_transaction()?;
        let appended = Self::append_in_transaction(&transaction, command_id, events)?;
        transaction.commit()?;
        Ok(appended)
    }

    /// Appends agent events as part of the caller's transaction, with no
    /// independently committed writes. Roll back the transaction if any
    /// step fails, including a partially appended batch.
    pub(crate) fn append_in_transaction(
        transaction: &Transaction<'_>,
        command_id: Option<&str>,
        events: &[AgentEvent],
    ) -> Stored<Vec<StoredEvent>> {
        let mut appended = Vec::with_capacity(events.len());
        for event in events {
            let payload = serde_json::to_string(&event.payload)
                .map_err(|error| StoreError(error.to_string()))?;
            let metadata = serde_json::to_string(&metadata_for_event(event))
                .map_err(|error| StoreError(error.to_string()))?;
            let actor_kind = if event.raw_event_id.is_some() {
                "provider"
            } else {
                "server"
            };
            let sequence: i64 = transaction.query_row(
                "INSERT INTO orchestration_events (
                   event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
                   command_id, causation_event_id, correlation_id, actor_kind, payload_json,
                   metadata_json, application_event_version
                 ) VALUES (
                   ?1, 'thread', ?2,
                   COALESCE((
                     SELECT MAX(stream_version) + 1 FROM orchestration_events
                     WHERE aggregate_kind = 'thread' AND stream_id = ?2
                   ), 0),
                   ?3, ?4, ?5, NULL, ?5, ?6, ?7, ?8, 2
                 ) RETURNING sequence",
                params![
                    event.id,
                    event.thread_id,
                    event.event_type,
                    event.occurred_at,
                    command_id,
                    actor_kind,
                    payload,
                    metadata,
                ],
                |row| row.get(0),
            )?;
            appended.push(StoredEvent {
                sequence,
                command_id: command_id.map(str::to_owned),
                event: event_json(event),
            });
        }
        Ok(appended)
    }

    /// `appendProjectEvent`: a project stream's next version, `actor_kind`
    /// inferred from the command id and metadata (`inferActorKind`).
    pub fn append_project_event(&self, event: &ProjectEvent<'_>) -> Stored<i64> {
        let ProjectEvent {
            event_id,
            aggregate_id,
            event_type,
            occurred_at,
            command_id,
            causation_event_id,
            correlation_id,
            payload,
            metadata,
        } = event;
        let payload_json =
            serde_json::to_string(payload).map_err(|error| StoreError(error.to_string()))?;
        let metadata_json =
            serde_json::to_string(metadata).map_err(|error| StoreError(error.to_string()))?;
        let sequence: i64 = self.sql.query_row(
            "INSERT INTO orchestration_events (
               event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
               command_id, causation_event_id, correlation_id, actor_kind, payload_json,
               metadata_json, application_event_version
             ) VALUES (
               ?1, 'project', ?2,
               COALESCE((
                 SELECT stream_version + 1 FROM orchestration_events
                 WHERE aggregate_kind = 'project' AND stream_id = ?2
                 ORDER BY stream_version DESC LIMIT 1
               ), 0),
               ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 2
             ) RETURNING sequence",
            params![
                event_id,
                aggregate_id,
                event_type,
                occurred_at,
                command_id,
                causation_event_id,
                correlation_id,
                project_actor_kind(*command_id, metadata),
                payload_json,
                metadata_json,
            ],
            |row| row.get(0),
        )?;
        Ok(sequence)
    }

    /// `readAgentEvents`: the thread aggregate's events in sequence order,
    /// read a page at a time as the original's stream does.
    pub fn read_agent_events(&self, query: &ReadQuery) -> Stored<Vec<StoredEvent>> {
        let total = query.limit.unwrap_or(i64::MAX).max(0);
        if total == 0 {
            return Ok(vec![]);
        }
        let mut cursor = query.after_sequence;
        let mut remaining = total;
        let mut events = Vec::new();
        while remaining > 0 {
            let page_limit = remaining.min(READ_PAGE_SIZE);
            let rows = self.rows(query, cursor, page_limit, true)?;
            let count = rows.len() as i64;
            let last = rows.last().map(|row| row.sequence);
            events.extend(rows);
            remaining -= count;
            match last {
                Some(sequence) if count >= page_limit && remaining > 0 => {
                    if query
                        .through_sequence
                        .is_some_and(|bound| sequence >= bound)
                    {
                        break;
                    }
                    cursor = sequence;
                }
                _ => break,
            }
        }
        Ok(events)
    }

    /// `readByCommandId`: the events one command wrote.
    pub fn read_by_command_id(&self, command_id: &str) -> Stored<Vec<StoredEvent>> {
        self.read_agent_events(&ReadQuery {
            command_id: Some(command_id.to_owned()),
            ..ReadQuery::default()
        })
    }

    fn rows(
        &self,
        query: &ReadQuery,
        after_sequence: i64,
        limit: i64,
        only_agent_events: bool,
    ) -> Stored<Vec<StoredEvent>> {
        // The original pins an index per shape, so the planner seeks instead
        // of scanning every V2 event.
        let index = if query.command_id.is_some() {
            "INDEXED BY idx_orch_events_command_id"
        } else if only_agent_events {
            ""
        } else {
            "INDEXED BY idx_orchestration_events_application_high_water"
        };
        let aggregate = if only_agent_events {
            "application_event_version = 2 AND aggregate_kind = 'thread'"
        } else {
            "aggregate_kind = 'project'
             OR (application_event_version = 2 AND aggregate_kind = 'thread')"
        };
        let mut filters = String::new();
        if query.thread_id.is_some() {
            filters.push_str(" AND stream_id = :thread_id");
        }
        if query.command_id.is_some() {
            filters.push_str(" AND command_id = :command_id");
        }
        if query.event_type.is_some() {
            filters.push_str(" AND event_type = :event_type");
        }
        let sql = format!(
            "SELECT sequence, event_id, command_id, stream_id, event_type, occurred_at,
               {RESTORED_PAYLOAD_JSON} AS payload_json, metadata_json
             FROM orchestration_events {index}
             WHERE sequence > :after AND sequence <= :through AND ({aggregate}){filters}
             ORDER BY sequence ASC LIMIT :limit"
        );
        let mut statement = self.sql.prepare(&sql)?;
        // Named parameters, so the optional filters need no index bookkeeping.
        let through = query.through_sequence.unwrap_or(9_007_199_254_740_991);
        let mut bound: Vec<(&str, &dyn rusqlite::ToSql)> = vec![
            (":after", &after_sequence),
            (":through", &through),
            (":limit", &limit),
        ];
        if let Some(thread_id) = &query.thread_id {
            bound.push((":thread_id", thread_id));
        }
        if let Some(command_id) = &query.command_id {
            bound.push((":command_id", command_id));
        }
        if let Some(event_type) = &query.event_type {
            bound.push((":event_type", event_type));
        }
        let rows = statement
            .query_map(&bound[..], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    sequence,
                    event_id,
                    command_id,
                    stream_id,
                    event_type,
                    occurred_at,
                    payload_json,
                    metadata_json,
                )| {
                    StoredEvent {
                        sequence,
                        command_id,
                        event: row_to_event(
                            &event_id,
                            &stream_id,
                            &event_type,
                            &occurred_at,
                            &payload_json,
                            &metadata_json,
                        ),
                    }
                },
            )
            .collect())
    }

    /// `latestAgentSequence`: the thread aggregate's high-water mark, for one
    /// thread or across all of them.
    pub fn latest_agent_sequence(&self, thread_id: Option<&str>) -> Stored<i64> {
        let sequence: Option<i64> = match thread_id {
            None => self.sql.query_row(
                "SELECT MAX(sequence) FROM orchestration_events
                 INDEXED BY idx_orchestration_events_application_sequence
                 WHERE application_event_version = 2 AND aggregate_kind = 'thread'",
                [],
                |row| row.get(0),
            )?,
            Some(thread_id) => self.sql.query_row(
                "SELECT MAX(sequence) FROM orchestration_events
                 INDEXED BY idx_orchestration_events_agent_stream_sequence
                 WHERE application_event_version = 2 AND aggregate_kind = 'thread'
                   AND stream_id = ?1",
                [thread_id],
                |row| row.get(0),
            )?,
        };
        Ok(sequence.unwrap_or(0))
    }

    /// `latestApplicationSequence`: both aggregates' high-water mark, which
    /// every shell read reports as its `snapshotSequence`.
    pub fn latest_application_sequence(&self) -> Stored<i64> {
        let sequence: Option<i64> = self.sql.query_row(
            "SELECT MAX(sequence) FROM orchestration_events
             INDEXED BY idx_orchestration_events_application_high_water
             WHERE aggregate_kind = 'project'
               OR (application_event_version = 2 AND aggregate_kind = 'thread')",
            [],
            |row| row.get(0),
        )?;
        Ok(sequence.unwrap_or(0))
    }

    /// `prunedThroughSequence`: how far the event log has been pruned.
    pub fn pruned_through_sequence(&self) -> Stored<Option<i64>> {
        let sequence = self
            .sql
            .query_row(
                "SELECT last_sequence FROM orchestration_v2_projection_metadata
                 WHERE projection_name = 'event-log-pruned-through'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        Ok(sequence)
    }

    /// The application stream (both aggregates) in `(after, through]`, as a
    /// shell replay reads it: the payload comes back only for the two event
    /// types the shell's subagent filter inspects.
    pub fn read_shell_events(
        &self,
        after_sequence: i64,
        through_sequence: i64,
        limit: i64,
    ) -> Stored<Vec<ShellEvent>> {
        let mut statement = self.sql.prepare(
            "SELECT sequence, aggregate_kind, stream_id, event_type,
               CASE WHEN event_type IN ('thread.created', 'turn-item.updated')
                 THEN payload_json END
             FROM orchestration_events
             INDEXED BY idx_orchestration_events_application_high_water
             WHERE sequence > ?1 AND sequence <= ?2
               AND (aggregate_kind = 'project'
                 OR (application_event_version = 2 AND aggregate_kind = 'thread'))
             ORDER BY sequence ASC LIMIT ?3",
        )?;
        let rows = statement
            .query_map(params![after_sequence, through_sequence, limit], |row| {
                Ok(ShellEvent {
                    sequence: row.get(0)?,
                    aggregate_kind: row.get(1)?,
                    stream_id: row.get(2)?,
                    event_type: row.get(3)?,
                    payload: row
                        .get::<_, Option<String>>(4)?
                        .and_then(|text| serde_json::from_str(&text).ok()),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// `getReplayStats`: the application stream's event count and stored
    /// payload bytes in `(after, through]`.
    pub fn application_replay_stats(
        &self,
        after_sequence: i64,
        through_sequence: i64,
    ) -> Stored<(i64, i64)> {
        let sql = format!(
            "SELECT COUNT(*), COALESCE(SUM(octet_length({RESTORED_PAYLOAD_JSON})), 0)
             FROM orchestration_events
             INDEXED BY idx_orchestration_events_application_high_water
             WHERE sequence > ?1 AND sequence <= ?2
               AND (aggregate_kind = 'project'
                 OR (application_event_version = 2 AND aggregate_kind = 'thread'))"
        );
        Ok(self
            .sql
            .query_row(&sql, params![after_sequence, through_sequence], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })?)
    }

    /// `getAgentReplayStats`: how much a thread's replay would read.
    pub fn agent_replay_stats(
        &self,
        thread_id: &str,
        after_sequence: i64,
        through_sequence: i64,
        max_events: i64,
    ) -> Stored<(i64, i64, bool)> {
        let sql = format!(
            "SELECT COUNT(*), COALESCE(SUM(octet_length(payload_json)), 0),
               COALESCE(MAX(event_type = 'thread.created'), 0)
             FROM (
               SELECT {RESTORED_PAYLOAD_JSON} AS payload_json, event_type
               FROM orchestration_events
               WHERE aggregate_kind = 'thread' AND stream_id = ?1
                 AND application_event_version = 2
                 AND sequence > ?2 AND sequence <= ?3
               ORDER BY sequence ASC LIMIT ?4
             )"
        );
        let stats = self.sql.query_row(
            &sql,
            params![
                thread_id,
                after_sequence,
                through_sequence,
                max_events.max(0) + 1
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)? != 0,
                ))
            },
        )?;
        Ok(stats)
    }
}

/// `metadataForV2Event`: the event fields the log keeps outside its columns.
fn metadata_for_event(event: &AgentEvent) -> Value {
    let mut metadata = Map::new();
    for (key, value) in [
        ("runId", &event.run_id),
        ("nodeId", &event.node_id),
        ("driver", &event.driver),
        ("providerInstanceId", &event.provider_instance_id),
        ("rawEventId", &event.raw_event_id),
    ] {
        if let Some(value) = value {
            metadata.insert(key.to_owned(), json!(value));
        }
    }
    Value::Object(metadata)
}

fn event_json(event: &AgentEvent) -> Value {
    let mut object = Map::new();
    object.insert("id".to_owned(), json!(event.id));
    object.insert("threadId".to_owned(), json!(event.thread_id));
    object.insert("type".to_owned(), json!(event.event_type));
    object.insert("occurredAt".to_owned(), json!(event.occurred_at));
    object.insert("payload".to_owned(), event.payload.clone());
    if let Value::Object(metadata) = metadata_for_event(event) {
        object.extend(metadata);
    }
    Value::Object(object)
}

/// `rowToV2StoredEvent`: the row's columns plus whatever its metadata holds.
fn row_to_event(
    event_id: &str,
    stream_id: &str,
    event_type: &str,
    occurred_at: &str,
    payload_json: &str,
    metadata_json: &str,
) -> Value {
    let mut object = Map::new();
    object.insert("id".to_owned(), json!(event_id));
    object.insert("threadId".to_owned(), json!(stream_id));
    object.insert("type".to_owned(), json!(event_type));
    object.insert("occurredAt".to_owned(), json!(occurred_at));
    object.insert(
        "payload".to_owned(),
        serde_json::from_str(payload_json).unwrap_or(Value::Null),
    );
    if let Ok(Value::Object(metadata)) = serde_json::from_str::<Value>(metadata_json) {
        for key in [
            "runId",
            "nodeId",
            "driver",
            "providerInstanceId",
            "rawEventId",
        ] {
            if let Some(value) = metadata.get(key) {
                object.insert(key.to_owned(), value.clone());
            }
        }
    }
    Value::Object(object)
}

/// `inferActorKind`, for a project event.
fn project_actor_kind(command_id: Option<&str>, metadata: &Value) -> &'static str {
    match command_id {
        Some(id) if id.starts_with("provider:") => return "provider",
        Some(id) if id.starts_with("server:") => return "server",
        _ => {}
    }
    let provider_metadata = ["providerTurnId", "providerItemId", "adapterKey"]
        .iter()
        .any(|key| metadata.get(key).is_some_and(|value| !value.is_null()));
    if provider_metadata {
        return "provider";
    }
    if command_id.is_none() {
        return "server";
    }
    "client"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_event(id: &str, thread: &str, raw_event_id: Option<&str>) -> AgentEvent {
        AgentEvent {
            id: id.into(),
            thread_id: thread.into(),
            event_type: "run.requested".into(),
            occurred_at: "2026-12-06T00:00:00.000Z".into(),
            payload: json!({"source": id}),
            run_id: Some("run-1".into()),
            node_id: Some("node-1".into()),
            driver: Some("acp".into()),
            provider_instance_id: Some("provider-1".into()),
            raw_event_id: raw_event_id.map(str::to_owned),
        }
    }

    #[test]
    fn append_in_transaction_shares_sequence_order_and_metadata_with_existing_log() {
        let store = Store::open_memory().unwrap();
        let log = EventStore::new(&store);
        let initial = log.append(None, &[agent_event("e1", "t1", None)]).unwrap();
        let transaction = store.connection().unchecked_transaction().unwrap();
        let appended = EventStore::append_in_transaction(
            &transaction,
            Some("command-1"),
            &[
                agent_event("e2", "t2", None),
                agent_event("e3", "t1", Some("raw-1")),
            ],
        )
        .unwrap();
        assert_eq!(appended[0].sequence, initial[0].sequence + 1);
        assert_eq!(appended[1].sequence, initial[0].sequence + 2);
        transaction.commit().unwrap();

        let rows = log.read_by_command_id("command-1").unwrap();
        assert_eq!(rows.len(), 2);
        for (actual, expected) in rows.iter().zip(&appended) {
            assert_eq!(actual.sequence, expected.sequence);
            assert_eq!(actual.command_id.as_deref(), Some("command-1"));
            assert_eq!(actual.event, expected.event);
        }
        assert_eq!(rows[1].event["rawEventId"], "raw-1");
        assert_eq!(rows[1].event["providerInstanceId"], "provider-1");

        let row: (i64, String, String) = store
            .connection()
            .query_row(
                "SELECT stream_version, actor_kind, correlation_id
                   FROM orchestration_events WHERE event_id = 'e3'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, (1, "provider".into(), "command-1".into()));
    }

    #[test]
    fn append_in_transaction_does_not_commit_caller_work_or_partial_batch() {
        let store = Store::open_memory().unwrap();
        let log = EventStore::new(&store);
        store
            .connection()
            .execute_batch("CREATE TEMP TABLE marker (value TEXT NOT NULL)")
            .unwrap();
        let transaction = store.connection().unchecked_transaction().unwrap();
        transaction
            .execute("INSERT INTO marker VALUES ('caller write')", [])
            .unwrap();
        let event = agent_event("duplicate", "t1", None);
        assert!(
            EventStore::append_in_transaction(
                &transaction,
                Some("command-1"),
                &[agent_event("duplicate", "t1", None), event],
            )
            .is_err()
        );
        let written_before_rollback: i64 = transaction
            .query_row("SELECT COUNT(*) FROM orchestration_events", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(written_before_rollback, 1);
        transaction.rollback().unwrap();

        assert!(log.read_by_command_id("command-1").unwrap().is_empty());
        let marker_count: i64 = store
            .connection()
            .query_row("SELECT COUNT(*) FROM marker", [], |r| r.get(0))
            .unwrap();
        assert_eq!(marker_count, 0);
    }
}
