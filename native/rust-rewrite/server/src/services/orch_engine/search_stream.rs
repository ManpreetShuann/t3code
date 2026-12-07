//! Bounded finite frame planning for `orchestration.searchThreadStream`.
//! This does not register an RPC, write a database, or open a provider.

use rusqlite::Connection;
use serde_json::Value;

use super::super::{
    Dispatch, ServiceContext,
    orchestration::{
        db::{StoreError, Stored},
        thread_find::{self, Request, ThreadFindSnapshot},
    },
};

/// No public routing until auth and caller-selected disposable storage are wired.
pub const OWNED_TAGS: &[&str] = &[];

pub async fn handle(_ctx: &ServiceContext, _tag: &str, _payload: &Value) -> Option<Dispatch> {
    None
}

const MAX_ROWS: i64 = 8_192;
const MAX_BYTES: i64 = 8 * 1024 * 1024;
const MAX_QUERY_UNITS: usize = 200;
const MAX_ENTITY_BYTES: usize = 4_096;
const MAX_WIRE_INTEGER: u64 = 9_007_199_254_740_991;

/// Owns all searchable input and the exact reader snapshot sequence. Both
/// frames are pure and can be computed separately after releasing SQLite.
pub struct FrozenThreadSearch {
    snapshot: ThreadFindSnapshot,
    request: Request,
}

impl FrozenThreadSearch {
    pub fn provisional(&self) -> Option<Value> {
        self.snapshot.first(&self.request)
    }

    pub fn complete(&self) -> Value {
        self.snapshot.finish(&self.request)
    }
}

/// Freeze a single read transaction; the caller supplies the already-open
/// disposable/read-only database. Oversized inputs fail rather than silently
/// reporting partial totals, and an absent thread has no frames.
pub fn freeze(sql: &Connection, request: &Request) -> Stored<Option<FrozenThreadSearch>> {
    let tx = sql.unchecked_transaction()?;
    let frozen = freeze_in(&tx, request)?;
    tx.commit()?;
    Ok(frozen)
}

/// Freeze against a caller's already-verified read snapshot, so provider-free
/// retained provenance and authored matches cannot span SQLite revisions.
pub(super) fn freeze_in(
    tx: &rusqlite::Transaction<'_>,
    request: &Request,
) -> Stored<Option<FrozenThreadSearch>> {
    let valid_entity = |id: &str| !id.is_empty() && id.len() <= MAX_ENTITY_BYTES;
    let valid_ordinal =
        |value: usize| u64::try_from(value).is_ok_and(|value| value <= MAX_WIRE_INTEGER);
    if request.query.trim().is_empty()
        || request
            .query
            .encode_utf16()
            .take(MAX_QUERY_UNITS + 1)
            .count()
            > MAX_QUERY_UNITS
        || !valid_entity(&request.thread_id)
        || request.index.is_some_and(|index| !valid_ordinal(index))
        || request
            .offset
            .is_some_and(|offset| offset.unsigned_abs() > MAX_WIRE_INTEGER)
        || request
            .start
            .as_ref()
            .is_some_and(|(id, occurrence)| !valid_entity(id) || !valid_ordinal(*occurrence))
    {
        return Err(StoreError(
            "thread search stream request exceeds supported bounds".into(),
        ));
    }
    let mut total_bytes = 0;
    for table in [
        "orchestration_v2_projection_turn_items",
        "orchestration_v2_projection_runs",
        "orchestration_v2_projection_run_attempts",
    ] {
        // All table names are static. Bound the number and payload bytes
        // before the shared loader parses any JSON in these candidate rows.
        let (count, bytes): (i64, i64) = tx.query_row(
            &format!(
                "SELECT count(*),COALESCE(sum(length(CAST(payload_json AS BLOB))),0)
                      FROM (SELECT payload_json FROM {table} WHERE thread_id=?1 LIMIT ?2)"
            ),
            rusqlite::params![request.thread_id, MAX_ROWS + 1],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        total_bytes += bytes;
        if count > MAX_ROWS || total_bytes > MAX_BYTES {
            return Err(StoreError(
                "thread search stream snapshot exceeds supported bounds".into(),
            ));
        }
    }
    let snapshot = thread_find::search_snapshot(tx, request)?;
    Ok(snapshot.map(|snapshot| FrozenThreadSearch {
        snapshot,
        request: request.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn database() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE projection_projects(project_id TEXT, deleted_at TEXT);
             CREATE TABLE orchestration_v2_projection_threads(thread_id TEXT, project_id TEXT, deleted_at TEXT, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_turn_items(
                thread_id TEXT, run_id TEXT, node_id TEXT, type TEXT, status TEXT,
                payload_json TEXT, turn_item_id TEXT, ordinal INTEGER);
             CREATE TABLE orchestration_v2_projection_runs(thread_id TEXT, run_id TEXT, ordinal INTEGER, payload_json TEXT);
             CREATE TABLE orchestration_v2_projection_run_attempts(
                thread_id TEXT, run_id TEXT, root_node_id TEXT, attempt_ordinal INTEGER, payload_json TEXT);
             CREATE TABLE orchestration_events(
                sequence INTEGER, aggregate_kind TEXT, stream_id TEXT, application_event_version INTEGER);
             INSERT INTO projection_projects VALUES ('project',NULL);
             INSERT INTO orchestration_v2_projection_threads VALUES ('thread','project',NULL,'{}');
             INSERT INTO orchestration_events VALUES (10,'thread','thread',2);
             INSERT INTO orchestration_events VALUES (99,'thread','other',2);",
        ).unwrap();
        db
    }

    fn item(db: &Connection, id: &str, ordinal: u64, text: &str) {
        db.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             VALUES ('thread','run','node','user_message','completed',?1,?2,?3)",
            rusqlite::params![json!({"messageId":id,"text":text}).to_string(), id, ordinal],
        )
        .unwrap();
    }

    fn request() -> Request {
        Request {
            thread_id: "thread".into(),
            query: "needle".into(),
            index: None,
            offset: None,
            start: None,
        }
    }

    #[test]
    fn provisional_and_final_retain_the_same_snapshot() {
        let db = database();
        item(&db, "first", 1, "needle");
        item(&db, "last", 2, "needle needle");
        let input = Request {
            start: Some(("last".into(), 1)),
            ..request()
        };
        let frozen = freeze(&db, &input).unwrap().unwrap();
        assert!(
            db.is_autocommit(),
            "the reader is released before either frame"
        );
        let provisional = frozen.provisional().unwrap();
        assert_eq!(
            provisional,
            json!({
                "complete": false,
                "snapshotSequence": 10,
                "totalMatches": 1,
                "activeIndex": 0,
                "match": {"entryId":"last","runId":"run","occurrence":1}
            })
        );
        let thread_find::Found::Result(expected) = thread_find::search_thread(&db, &input).unwrap()
        else {
            panic!("fixture should be searchable")
        };
        item(&db, "inserted", 0, "needle");
        db.execute(
            "INSERT INTO orchestration_events VALUES (11,'thread','thread',2)",
            [],
        )
        .unwrap();
        assert_eq!(frozen.complete(), expected);
        let refreshed = freeze(&db, &input).unwrap().unwrap().complete();
        assert_eq!(refreshed["snapshotSequence"], 11);
        assert_eq!(refreshed["totalMatches"], 4);
        assert_eq!(refreshed["activeIndex"], 3);
    }

    #[test]
    fn anchor_wraps_and_index_offset_or_no_match_only_finalize() {
        let db = database();
        item(&db, "first", 1, "needle");
        item(&db, "last", 2, "needle");
        let wrapped = freeze(
            &db,
            &Request {
                start: Some(("last".into(), 99)),
                ..request()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(wrapped.provisional().unwrap()["match"]["entryId"], "first");
        assert_eq!(wrapped.complete()["match"]["entryId"], "first");
        for req in [
            Request {
                index: Some(1),
                ..request()
            },
            Request {
                offset: Some(1),
                ..request()
            },
            Request {
                query: "absent".into(),
                ..request()
            },
        ] {
            let result = freeze(&db, &req).unwrap().unwrap();
            assert!(result.provisional().is_none());
            assert_ne!(result.complete().get("complete"), Some(&Value::Bool(false)));
        }
    }

    #[test]
    fn malformed_or_unsafe_request_never_starts_a_read() {
        let db = Connection::open_in_memory().unwrap();
        for req in [
            Request {
                query: " ".into(),
                ..request()
            },
            Request {
                query: "文".repeat(MAX_QUERY_UNITS + 1),
                ..request()
            },
            Request {
                offset: Some(i64::MIN),
                ..request()
            },
            Request {
                start: Some(("a".repeat(MAX_ENTITY_BYTES + 1), 0)),
                ..request()
            },
        ] {
            let Err(StoreError(error)) = freeze(&db, &req) else {
                panic!("must reject input")
            };
            assert_eq!(
                error,
                "thread search stream request exceeds supported bounds"
            );
            assert!(db.is_autocommit());
        }
    }

    #[test]
    fn missing_or_oversized_snapshots_are_not_partial_results() {
        let db = database();
        assert!(
            freeze(
                &db,
                &Request {
                    thread_id: "missing".into(),
                    ..request()
                }
            )
            .unwrap()
            .is_none()
        );
        db.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             VALUES ('thread',NULL,NULL,'user_message','completed',zeroblob(?1),'large',1)",
            [MAX_BYTES + 1],
        )
        .unwrap();
        assert!(freeze(&db, &request()).is_err());
        assert!(db.is_autocommit());
    }
}
