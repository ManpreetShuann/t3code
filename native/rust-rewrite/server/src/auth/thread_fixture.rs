//! An opt-in, read-only thread used by compatibility and desktop tests.
//! Storage is isolated from real T3 state and no provider runs.
use std::{error::Error, io, path::Path, time::Duration};

use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior, params};

use serde::Deserialize;
use serde_json::{Value, json};

const THREAD: &str = "launch-check-thread";
const DATA: &str = include_str!("../../fixtures/launch-thread.json");
const DB_NAME: &str = "native-fixture.sqlite";
const APP_ID: i64 = 0x5433_4658; // T3FX
const SCHEMA_VERSION: i64 = 1;
const MAX_ITEMS: usize = 128;
const MAX_RECORD_BYTES: usize = 8192;
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;

type StoreResult<T> = Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LaunchThread {
    thread: Value,
    turn_items: Vec<Value>,
}

impl LaunchThread {
    pub(super) fn open(state_dir: &Path) -> StoreResult<Self> {
        // A separate file prevents loading any original server database. No-follow
        // also prevents a symlink using the fixture filename from redirecting us.
        let mut db = Connection::open_with_flags(
            state_dir.join(DB_NAME),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.pragma_update(None, "trusted_schema", false)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application: i64 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match (application, version) {
            (0, 0)
                if tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
                    row.get::<_, i64>(0)
                })? == 0 =>
            {
                seed(&tx)?
            }
            (APP_ID, SCHEMA_VERSION) => {}
            _ => {
                return Err(invalid(
                    "Refusing a foreign or unsupported test transcript database.",
                ));
            }
        }
        let data = load(&tx)?;
        tx.commit()?;
        Ok(data)
    }
}

fn invalid(message: &'static str) -> Box<dyn Error> {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

fn seed(tx: &Transaction<'_>) -> StoreResult<()> {
    let data: LaunchThread = serde_json::from_str(DATA)?;
    tx.execute_batch(
        "CREATE TABLE fixture_thread (
            id TEXT PRIMARY KEY NOT NULL, body TEXT NOT NULL
         ) STRICT;
         CREATE TABLE fixture_turn_item (
            seq INTEGER PRIMARY KEY CHECK (seq > 0), body TEXT NOT NULL
         ) STRICT;",
    )?;
    tx.execute(
        "INSERT INTO fixture_thread (id, body) VALUES (?1, ?2)",
        params![THREAD, data.thread.to_string()],
    )?;
    let mut insert = tx.prepare("INSERT INTO fixture_turn_item (seq, body) VALUES (?1, ?2)")?;
    for (index, item) in data.turn_items.iter().enumerate() {
        insert.execute(params![index + 1, item.to_string()])?;
    }
    tx.pragma_update(None, "application_id", APP_ID)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

fn load(tx: &Transaction<'_>) -> StoreResult<LaunchThread> {
    let thread: String = tx.query_row(
        "SELECT body FROM fixture_thread WHERE id = ?1 AND length(CAST(body AS BLOB)) <= ?2",
        params![THREAD, MAX_RECORD_BYTES],
        |row| row.get(0),
    )?;
    let mut bytes = thread.len();
    let thread: Value = serde_json::from_str(&thread)?;
    if thread["id"] != THREAD || !thread["title"].is_string() || !thread["updatedAt"].is_string() {
        return Err(invalid("Test transcript thread metadata is invalid."));
    }
    let mut query = tx.prepare(
        "SELECT seq,
                CASE WHEN length(CAST(body AS BLOB)) <= ?1 THEN body ELSE NULL END
           FROM fixture_turn_item ORDER BY seq LIMIT ?2",
    )?;
    let mut rows = query.query(params![MAX_RECORD_BYTES, MAX_ITEMS + 1])?;
    let mut turn_items = Vec::new();
    while let Some(row) = rows.next()? {
        let sequence: usize = row.get(0)?;
        if sequence != turn_items.len() + 1 || sequence > MAX_ITEMS {
            return Err(invalid("Test transcript sequences are invalid."));
        }
        let body: String = row.get(1)?;
        bytes += body.len();
        if bytes > MAX_TRANSCRIPT_BYTES {
            return Err(invalid("Stored test transcript exceeds the preview limit."));
        }
        let item: Value = serde_json::from_str(&body)?;
        if item["threadId"] != THREAD
            || !item["id"].is_string()
            || !item["updatedAt"].is_string()
            || !item["text"].is_string()
            || !matches!(
                item["type"].as_str(),
                Some("user_message" | "assistant_message")
            )
        {
            return Err(invalid("Test transcript item is invalid."));
        }
        turn_items.push(item);
    }
    if turn_items.is_empty() {
        return Err(invalid("Stored test transcript is empty."));
    }
    Ok(LaunchThread { thread, turn_items })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Subscribe {
    thread_id: String,
    #[serde(default, deserialize_with = "optional_value")]
    after_sequence: Option<u64>,
    #[serde(default, deserialize_with = "optional_value")]
    request_completion_marker: Option<bool>,
    #[serde(
        default,
        rename = "acceptBoundedSnapshot",
        deserialize_with = "optional_value"
    )]
    _accept_bounded_snapshot: Option<bool>,
    #[serde(
        default,
        rename = "acceptDeferredWork",
        deserialize_with = "optional_value"
    )]
    _accept_deferred_work: Option<bool>,
    #[serde(
        default,
        rename = "acceptCompactTurnItems",
        deserialize_with = "optional_value"
    )]
    _accept_compact_turn_items: Option<bool>,
    #[serde(
        default,
        rename = "acceptDedupedBodies",
        deserialize_with = "optional_value"
    )]
    _accept_deduped_bodies: Option<bool>,
    #[serde(
        default,
        rename = "acceptCompactIds",
        deserialize_with = "optional_value"
    )]
    _accept_compact_ids: Option<bool>,
}

fn optional_value<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl Subscribe {
    pub(super) fn initial_items(self, launch: &LaunchThread) -> Result<Vec<Value>, Value> {
        if self.thread_id != THREAD {
            return Err(json!({
                "_tag": "OrchestrationV2GetThreadProjectionError",
                "threadId": self.thread_id,
                "message": "The requested thread is not in the Rust fixture.",
            }));
        }
        let sequence = launch.turn_items.len() as u64;
        let mut items = match self.after_sequence {
            Some(cursor) if cursor <= sequence => launch
                .turn_items
                .iter()
                .enumerate()
                .skip(cursor as usize)
                .map(|(index, item)| {
                    json!({
                        "kind": "event", "sequence": index + 1,
                        "event": {
                            "id": item["id"], "threadId": THREAD, "occurredAt": item["updatedAt"],
                            "type": "turn-item.updated", "payload": item,
                        },
                    })
                })
                .collect(),
            _ => vec![snapshot(launch, sequence)],
        };
        if self.request_completion_marker == Some(true) {
            items.push(json!({"kind": "synchronized"}));
        }
        Ok(items)
    }
}

fn snapshot(launch: &LaunchThread, sequence: u64) -> Value {
    let thread = &launch.thread;
    let items = &launch.turn_items;
    let visible: Vec<_> = items
        .iter()
        .enumerate()
        .map(|(position, item)| {
            json!({
                "position": position, "visibility": "local", "sourceThreadId": THREAD,
                "sourceItemId": item["id"], "item": item,
            })
        })
        .collect();
    json!({
        "kind": "snapshot", "snapshotSequence": sequence,
        "projection": {
            "thread": thread,
            "runs": [], "attempts": [], "nodes": [], "subagents": [], "providerSessions": [],
            "providerThreads": [], "providerTurns": [], "runtimeRequests": [], "messages": [],
            "plans": [], "turnItems": items, "visibleTurnItems": visible,
            "checkpointScopes": [], "checkpoints": [], "contextHandoffs": [],
            "contextTransfers": [], "updatedAt": thread["updatedAt"],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_is_transactional_and_reopening_does_not_replace_rows() {
        let state = tempfile::tempdir().unwrap();
        assert_eq!(
            LaunchThread::open(state.path()).unwrap().turn_items.len(),
            2
        );
        let db = Connection::open(state.path().join(DB_NAME)).unwrap();
        let mut body: Value = serde_json::from_str(
            &db.query_row(
                "SELECT body FROM fixture_turn_item WHERE seq = 2",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
        )
        .unwrap();
        body["text"] = json!("Synthetic change persisted");
        db.execute(
            "UPDATE fixture_turn_item SET body = ?1 WHERE seq = 2",
            [body.to_string()],
        )
        .unwrap();
        let data = LaunchThread::open(state.path()).unwrap();
        assert_eq!(data.turn_items.len(), 2);
        assert_eq!(data.turn_items[1]["text"], "Synthetic change persisted");
        db.execute("DELETE FROM fixture_turn_item WHERE seq = 1", [])
            .unwrap();
        assert!(LaunchThread::open(state.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_to_an_unrelated_file() {
        let state = tempfile::tempdir().unwrap();
        let target = state.path().join("untouched");
        std::fs::write(&target, b"not a fixture").unwrap();
        std::os::unix::fs::symlink(&target, state.path().join(DB_NAME)).unwrap();
        assert!(LaunchThread::open(state.path()).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"not a fixture");
    }

    #[test]
    fn refuses_foreign_or_newer_database_without_creating_tables() {
        let state = tempfile::tempdir().unwrap();
        let db = Connection::open(state.path().join(DB_NAME)).unwrap();
        db.execute("CREATE TABLE unrelated (id INTEGER)", [])
            .unwrap();
        assert!(LaunchThread::open(state.path()).is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row
                .get::<_, u32>(0))
                .unwrap(),
            1
        );
        db.pragma_update(None, "application_id", APP_ID).unwrap();
        db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(LaunchThread::open(state.path()).is_err());
    }
}
