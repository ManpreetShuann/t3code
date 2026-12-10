//! Which threads the poller looks at: `getThreadsWithPullRequests`.

use std::sync::Arc;

use serde_json::Value;

use super::super::orch_engine::sqlite_store::SqliteEngineStore;
use super::super::orch_engine::store::BoxFut;

/// `ProjectionThreadPullRequests`: the part of a thread the poller reads.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadRow {
    pub id: String,
    pub project_id: String,
    pub settled_override: Option<String>,
    /// `settledAt === null`; a payload without the field reads as unsettled.
    pub settled_at_is_null: bool,
    pub handoff_state: Option<String>,
    pub relationship_to_parent: Option<String>,
    pub pull_requests: Vec<Value>,
}

impl ThreadRow {
    /// `isUnsettled`.
    pub fn is_unsettled(&self) -> bool {
        self.settled_override.as_deref() != Some("settled") && self.settled_at_is_null
    }

    pub fn from_payload(payload: &Value) -> Option<Self> {
        let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            id: text(payload.get("id"))?,
            project_id: text(payload.get("projectId"))?,
            settled_override: text(payload.get("settledOverride")),
            settled_at_is_null: payload.get("settledAt").is_none_or(Value::is_null),
            handoff_state: text(
                payload
                    .get("handoff")
                    .and_then(|handoff| handoff.get("state")),
            ),
            relationship_to_parent: text(
                payload
                    .get("lineage")
                    .and_then(|lineage| lineage.get("relationshipToParent")),
            ),
            pull_requests: payload
                .get("pullRequests")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        })
    }
}

pub type ThreadsRead<'a> = BoxFut<'a, Result<Vec<Arc<ThreadRow>>, String>>;

/// The projection read the poller sweeps. Archived and deleted threads are
/// left out unless `include_archived` asks for the archived ones.
pub trait ThreadSource: Send + Sync {
    fn threads_with_pull_requests<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        include_archived: bool,
    ) -> ThreadsRead<'a>;
}

/// `statev2.sqlite`, through the engine's own connection.
pub struct SqliteThreads {
    pub store: Arc<SqliteEngineStore>,
}

impl ThreadSource for SqliteThreads {
    fn threads_with_pull_requests<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        include_archived: bool,
    ) -> ThreadsRead<'a> {
        Box::pin(async move {
            let payloads: Vec<String> = self
                .store
                .read(|connection| {
                    // The same filter as migration 123's index, so the sweep walks it.
                    let mut statement = connection.prepare(
                        "SELECT payload_json FROM orchestration_v2_projection_threads
                         WHERE deleted_at IS NULL
                           AND (?1 IS NULL OR thread_id = ?1)
                           AND (?2 = 1 OR archived_at IS NULL)
                           AND (CASE WHEN json_valid(payload_json)
                                THEN json_type(payload_json, '$.pullRequests[0]') END) IS NOT NULL
                         ORDER BY updated_at ASC, thread_id ASC",
                    )?;
                    let rows = statement.query_map(
                        rusqlite::params![thread_id, i64::from(include_archived)],
                        |row| row.get::<_, String>(0),
                    )?;
                    Ok(rows.collect::<Result<Vec<_>, _>>()?)
                })
                .map_err(|error| error.0)?;
            Ok(payloads
                .iter()
                .filter_map(|payload| serde_json::from_str::<Value>(payload).ok())
                .filter_map(|payload| ThreadRow::from_payload(&payload))
                .map(Arc::new)
                .collect())
        })
    }
}
