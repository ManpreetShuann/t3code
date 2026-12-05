//! An opt-in synthetic thread used by compatibility and desktop tests.
//! Storage is isolated from real T3 state and no provider runs.
use std::{
    error::Error,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::watch;

const THREAD: &str = "launch-check-thread";
const DATA: &str = include_str!("../../fixtures/launch-thread.json");
const DB_NAME: &str = "native-fixture.sqlite";
const APP_ID: i64 = 0x5433_4658; // T3FX
const SCHEMA_VERSION: i64 = 2;
const MAX_ITEMS: usize = 128;
const MAX_RECORD_BYTES: usize = 8192;
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;
// Original compatibility projection policy. Fixture metadata plus the complete
// fixture transcript are already bounded well below its one MiB byte budget.
const PROJECTION_MAX_USER_TURNS: usize = 10;
const PROJECTION_MAX_WITHOUT_USER_TURNS: usize = 75;

type StoreResult<T> = Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LaunchThread {
    thread: Value,
    turn_items: Vec<Value>,
}

pub(super) struct FixtureStore {
    path: PathBuf,
    pub(super) writable: bool,
    updates: watch::Sender<()>,
}

impl FixtureStore {
    pub(super) fn open(state_dir: &Path, writable: bool) -> StoreResult<Self> {
        let store = Self {
            path: state_dir.join(DB_NAME),
            writable,
            updates: watch::channel(()).0,
        };
        let mut db =
            store.connect(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application: i64 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match (application, version) {
            (0, 0)
                if tx.query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
                    row.get::<_, i64>(0)
                })? == 0 =>
            {
                seed(&tx)?;
                migrate_receipts(&tx)?;
            }
            (APP_ID, 1) => migrate_receipts(&tx)?,
            (APP_ID, SCHEMA_VERSION) => {}
            _ => {
                return Err(invalid(
                    "Refusing a foreign or unsupported test transcript database.",
                ));
            }
        }
        load(&tx)?;
        tx.commit()?;
        Ok(store)
    }

    fn connect(&self, flags: OpenFlags) -> StoreResult<Connection> {
        let db = Connection::open_with_flags(&self.path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.pragma_update(None, "trusted_schema", false)?;
        Ok(db)
    }

    fn read(&self) -> StoreResult<LaunchThread> {
        let mut db = self.connect(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let tx = db.transaction()?;
        verify_schema(&tx)?;
        let launch = load(&tx)?;
        tx.commit()?;
        Ok(launch)
    }

    pub(super) fn watch_updates(&self) -> watch::Receiver<()> {
        self.updates.subscribe()
    }

    pub(super) fn live_items(&self, cursor: u64) -> Result<(u64, Vec<Value>), Value> {
        let launch = self.read().map_err(|_| projection_read_error())?;
        let sequence = launch.turn_items.len() as u64;
        if cursor > sequence {
            // The fixture is append-only. Require a new snapshot rather than
            // sending duplicates if someone replaces the database underneath us.
            return Err(projection_read_error());
        }
        Ok((sequence, events_after(&launch, cursor)))
    }

    fn append(&self, command: &TestCommand) -> StoreResult<u64> {
        if !self.writable {
            return Err(invalid("The test transcript is read-only."));
        }
        let mut db = self.connect(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_schema(&tx)?;
        if let Some((message_id, text, seq)) = tx
            .query_row(
                "SELECT message_id, text, seq FROM fixture_receipt WHERE id = ?1",
                [&command.command_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, u64>(2)?,
                    ))
                },
            )
            .optional()?
        {
            if message_id != command.message_id || text != command.text {
                return Err(invalid(
                    "Command ID already used for a different test message.",
                ));
            }
            return Ok(seq);
        }
        let mut launch = load(&tx)?;
        if launch
            .turn_items
            .iter()
            .any(|item| item["messageId"] == command.message_id)
        {
            return Err(invalid("Message ID already exists in the test transcript."));
        }
        let time = OffsetDateTime::now_utc().format(&Rfc3339)?;
        let seq = launch.turn_items.len() + 1;
        let user = test_message(&command.message_id, seq, &command.text, &time, false);
        let reply = test_message(
            &format!("fixture-reply:{}", command.command_id),
            seq + 1,
            &format!("Fixture reply: {}", command.text),
            &time,
            true,
        );
        for (index, item) in [user, reply].into_iter().enumerate() {
            tx.execute(
                "INSERT INTO fixture_turn_item (seq, body) VALUES (?1, ?2)",
                params![seq + index, item.to_string()],
            )?;
        }
        launch.thread["updatedAt"] = json!(time);
        tx.execute(
            "UPDATE fixture_thread SET body = ?1 WHERE id = ?2",
            params![launch.thread.to_string(), THREAD],
        )?;
        tx.execute(
            "INSERT INTO fixture_receipt (id, message_id, text, seq) VALUES (?1, ?2, ?3, ?4)",
            params![command.command_id, command.message_id, command.text, seq],
        )?;
        // Among other things, this rejects an overfull transcript atomically.
        load(&tx)?;
        tx.commit()?;
        // A wakeup is just a hint. Receipt retries do not publish, and if
        // concurrent commits race to notify, SQLite still orders the events.
        self.updates.send_modify(|_| {});
        Ok(seq as u64)
    }
}

fn verify_schema(tx: &Transaction<'_>) -> StoreResult<()> {
    let application: i64 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if (application, version) != (APP_ID, SCHEMA_VERSION) {
        return Err(invalid(
            "Refusing a foreign or unsupported test transcript database.",
        ));
    }
    Ok(())
}

fn migrate_receipts(tx: &Transaction<'_>) -> StoreResult<()> {
    tx.execute_batch(
        "CREATE TABLE fixture_receipt (
            id TEXT PRIMARY KEY NOT NULL,
            message_id TEXT NOT NULL UNIQUE,
            text TEXT NOT NULL,
            seq INTEGER NOT NULL CHECK (seq > 0)
         ) STRICT;",
    )?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TestCommand {
    #[serde(rename = "type")]
    kind: String,
    thread_id: String,
    command_id: String,
    message_id: String,
    text: String,
    created_by: String,
    creation_source: String,
    attachments: Vec<Value>,
    dispatch_mode: DispatchMode,
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum DispatchMode {
    #[serde(rename = "start_immediately")]
    StartImmediately,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"-_".contains(&ch))
}

impl TestCommand {
    pub(super) fn submit(self, store: &FixtureStore) -> Result<u64, Value> {
        let error = |message: &str| {
            json!({
                "_tag": "OrchestrationV2DispatchCommandError",
                "commandId": self.command_id, "commandType": self.kind, "message": message,
            })
        };
        if self.kind != "message.dispatch"
            || self.thread_id != THREAD
            || self.created_by != "user"
            || self.creation_source != "web"
            || !valid_id(&self.command_id)
            || !valid_id(&self.message_id)
            || self.text.trim().is_empty()
            || self.text.len() > 512
            || !self.attachments.is_empty()
            || !matches!(self.dispatch_mode, DispatchMode::StartImmediately)
        {
            return Err(error(
                "Only a short plain-text message to the local test thread is supported.",
            ));
        }
        store.append(&self).map_err(|_| {
            error("Could not save the test turn (duplicate conflict, capacity, or storage error).")
        })
    }
}

fn test_message(id: &str, seq: usize, text: &str, time: &str, assistant: bool) -> Value {
    let mut message = json!({
        "id": format!("fixture-item:{id}"), "threadId": THREAD, "messageId": id,
        "runId": null, "nodeId": null, "providerThreadId": null, "providerTurnId": null,
        "nativeItemRef": null, "parentItemId": null, "ordinal": seq, "status": "completed",
        "title": null, "startedAt": time, "completedAt": time, "updatedAt": time, "text": text,
    });
    if assistant {
        message["type"] = json!("assistant_message");
        message["streaming"] = json!(false);
    } else {
        message["type"] = json!("user_message");
        message["createdBy"] = json!("user");
        message["creationSource"] = json!("web");
        message["inputIntent"] = json!("turn_start");
        message["attachments"] = json!([]);
    }
    message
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
pub(super) struct GetProjection {
    #[serde(deserialize_with = "thread_id")]
    thread_id: String,
}

impl GetProjection {
    pub(super) fn read(self, store: &FixtureStore) -> Result<Value, Value> {
        if self.thread_id != THREAD {
            return Err(projection_not_found(&self.thread_id));
        }
        let launch = store.read().map_err(|_| projection_read_error())?;
        let items = &launch.turn_items;
        let start = recent_projection_start(items);
        Ok(projection(&launch, &items[start..]))
    }
}

fn thread_id<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<String, D::Error> {
    let value = String::deserialize(decoder)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(serde::de::Error::custom("threadId is empty"));
    }
    Ok(trimmed.to_owned())
}

fn user_turn(item: &Value) -> bool {
    item["type"] == "user_message"
        && item["createdBy"] == "user"
        && matches!(
            item["inputIntent"].as_str(),
            Some("turn_start" | "queued_turn")
        )
}

fn projection_start(items: &[Value], max_user_turns: usize) -> usize {
    let mut user_turns = 0;
    for (pos, item) in items.iter().enumerate().rev() {
        if user_turn(item) {
            user_turns += 1;
            if user_turns == max_user_turns {
                return pos;
            }
        }
    }
    if user_turns == 0 {
        items
            .len()
            .saturating_sub(PROJECTION_MAX_WITHOUT_USER_TURNS)
    } else {
        0
    }
}

fn recent_projection_start(items: &[Value]) -> usize {
    projection_start(items, PROJECTION_MAX_USER_TURNS)
}

#[derive(Debug)]
pub(super) enum HistoryError {
    InvalidCursor,
    MissingThread,
    Storage,
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    v: u8,
    seq: u64,
    st: String,
    si: String,
    p: usize,
    #[serde(
        default,
        deserialize_with = "optional_value",
        skip_serializing_if = "Option::is_none"
    )]
    o: Option<u64>,
    #[serde(
        default,
        deserialize_with = "optional_value",
        skip_serializing_if = "Option::is_none"
    )]
    inclusive: Option<bool>,
}

impl Cursor {
    fn decode(encoded: &str) -> Result<Self, HistoryError> {
        let encoded = encoded.trim();
        if encoded.is_empty() || encoded.len() > 4096 {
            return Err(HistoryError::InvalidCursor);
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| HistoryError::InvalidCursor)?;
        let cursor: Self =
            serde_json::from_slice(&bytes).map_err(|_| HistoryError::InvalidCursor)?;
        if cursor.v != 1 || cursor.st.is_empty() || cursor.si.is_empty() {
            return Err(HistoryError::InvalidCursor);
        }
        Ok(cursor)
    }

    fn end(&self, items: &[Value]) -> usize {
        if self.st == THREAD {
            if let Some(pos) = items.iter().position(|item| item["id"] == self.si) {
                return pos + usize::from(self.inclusive == Some(true));
            }
            if let Some(ordinal) = self.o {
                return items
                    .iter()
                    .position(|item| {
                        item["ordinal"].as_u64().is_some_and(|o| {
                            o > ordinal
                                || (o == ordinal
                                    && item["id"].as_str().is_some_and(|id| id >= self.si.as_str()))
                        })
                    })
                    .unwrap_or(items.len());
            }
            if self.inclusive == Some(true) {
                return items
                    .iter()
                    .position(|item| item["ordinal"].as_u64().is_some_and(|o| o > self.p as u64))
                    .unwrap_or(items.len());
            }
        } else if self.o.is_some() || self.inclusive == Some(true) {
            return items.len();
        }
        self.p.min(items.len())
    }
}

fn page_cursor(launch: &LaunchThread, start: usize) -> Option<String> {
    if start == 0 {
        return None;
    }
    let oldest = &launch.turn_items[start];
    let cursor = Cursor {
        v: 1,
        seq: launch.turn_items.len() as u64,
        st: THREAD.into(),
        si: oldest["id"].as_str()?.to_owned(),
        p: start,
        o: oldest["ordinal"].as_u64(),
        inclusive: None,
    };
    Some(
        URL_SAFE_NO_PAD
            .encode(serde_json::to_vec(&cursor).expect("cursor fields are serializable")),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BoundedQuery {
    compact_turn_items: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HistoryQuery {
    cursor: String,
    through_entry_id: Option<String>,
    view: Option<HistoryView>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum HistoryView {
    Activity,
    Conversation,
    Work,
}

impl FixtureStore {
    pub(super) fn shell_snapshot(&self, omit_older_settled: bool) -> Result<Value, HistoryError> {
        let launch = self.read().map_err(|_| HistoryError::Storage)?;
        let sequence = launch.turn_items.len();
        // Values come from the original launch-check fixture. The workspace path is
        // only an inert display field; it is never opened, probed, or resolved.
        let project = json!({
            "id": "launch-check-project",
            "title": "Launch Check",
            "workspaceRoot": "/tmp/t3-launch-check-workspace",
            "repositoryIdentity": null,
            "defaultModelSelection": {"instanceId": "codex", "model": "gpt-5.4"},
            "scripts": [],
            "createdAt": "2026-10-27T10:00:00.000Z",
            "updatedAt": "2026-10-27T10:01:00.000Z",
        });
        let project_identities = URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(
            serde_json::to_vec(&json!([project["id"], null])).map_err(|_| HistoryError::Storage)?,
        ));
        let thread = shell_thread(&launch);
        let (active, archived) = if !launch.thread["deletedAt"].is_null() {
            (Vec::new(), Vec::new())
        } else if launch.thread["archivedAt"].is_null() {
            (vec![thread], Vec::new())
        } else {
            (Vec::new(), vec![thread])
        };
        let mut snapshot = json!({
            "schemaVersion": 2, "snapshotSequence": sequence,
            "projects": [project], "projectIdentities": project_identities,
            "threads": active, "archivedThreads": archived,
        });
        if omit_older_settled {
            // The sole fixture thread is neither settled nor a subagent.
            let now = OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .map_err(|_| HistoryError::Storage)?;
            snapshot["olderSettled"] = json!({
                "before": now, "asOfSequence": sequence, "counts": [],
            });
        }
        Ok(snapshot)
    }

    pub(super) fn live_shell(&self, cursor: u64) -> Result<(u64, Vec<Value>), Value> {
        let launch = self.read().map_err(|_| shell_read_error())?;
        let sequence = launch.turn_items.len() as u64;
        if sequence < cursor {
            return Err(shell_read_error());
        }
        if sequence == cursor {
            return Ok((sequence, Vec::new()));
        }
        // This fixture only appends turns. Coalesce durable changes to the newest
        // thread summary instead of inventing intermediate shell state or leaking work.
        let location = if launch.thread["archivedAt"].is_null() {
            "active"
        } else {
            "archive"
        };
        let item = if launch.thread["deletedAt"].is_null() {
            json!({"kind":"thread.updated", "sequence":sequence, "location":location,
                   "thread":shell_thread(&launch)})
        } else {
            json!({"kind":"thread.removed", "sequence":sequence, "location":location,
                   "threadId":THREAD})
        };
        Ok((sequence, vec![item]))
    }

    pub(super) fn bounded_snapshot(
        &self,
        thread: &str,
        query: BoundedQuery,
    ) -> Result<Value, HistoryError> {
        if thread.trim() != THREAD {
            return Err(HistoryError::MissingThread);
        }
        let launch = self.read().map_err(|_| HistoryError::Storage)?;
        Ok(bounded_snapshot(
            &launch,
            query.compact_turn_items.as_deref() == Some("1"),
        ))
    }

    pub(super) fn history(&self, thread: &str, query: HistoryQuery) -> Result<Value, HistoryError> {
        let cursor = Cursor::decode(&query.cursor)?;
        if thread.trim() != THREAD {
            return Err(HistoryError::MissingThread);
        }
        let launch = self.read().map_err(|_| HistoryError::Storage)?;
        let before = &launch.turn_items[..cursor.end(&launch.turn_items)];
        let target = query.through_entry_id.as_deref().map(str::trim);
        // Only conversation items exist. The fixture cap is also below the detached-jump threshold.
        if matches!(query.view, Some(HistoryView::Work)) {
            if !before.iter().any(|item| item["id"].as_str() == target) {
                return Err(HistoryError::Storage);
            }
            return Ok(json!({
                "snapshotSequence": launch.turn_items.len(), "items": [],
                "nextCursor": null, "hasMoreHistory": false,
            }));
        }
        let requested_turns = target
            .and_then(|target| {
                let pos = before.iter().position(|item| {
                    item["messageId"].as_str().or_else(|| item["id"].as_str()) == Some(target)
                })?;
                let turns = before[pos..].iter().filter(|item| user_turn(item)).count();
                Some((turns + usize::from(!user_turn(&before[pos]))).max(1))
            })
            .unwrap_or(20);
        let start = projection_start(before, requested_turns);
        Ok(json!({
            "snapshotSequence": launch.turn_items.len(), "items": projected_items(&before[start..]),
            "nextCursor": page_cursor(&launch, start), "hasMoreHistory": start > 0,
        }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ShellSubscribe {
    #[serde(default, deserialize_with = "optional_value")]
    after_sequence: Option<u64>,
    #[serde(default, deserialize_with = "optional_value")]
    http_snapshot_fallback: Option<bool>,
    #[serde(default, deserialize_with = "optional_value")]
    known_project_identities: Option<String>,
    #[serde(default, deserialize_with = "optional_value")]
    request_completion_marker: Option<bool>,
    #[serde(
        default,
        rename = "omitIdleSubagents",
        deserialize_with = "optional_value"
    )]
    _omit_idle_subagents: Option<bool>,
    #[serde(default, deserialize_with = "optional_value")]
    omit_older_settled: Option<bool>,
}

impl ShellSubscribe {
    pub(super) fn valid(&self) -> bool {
        self.http_snapshot_fallback != Some(false)
    }

    pub(super) fn initial_items(
        self,
        store: &FixtureStore,
    ) -> Result<(u64, Vec<Value>, bool), Value> {
        let mut snapshot = store
            .shell_snapshot(self.omit_older_settled == Some(true))
            .map_err(|_| shell_read_error())?;
        let sequence = snapshot["snapshotSequence"]
            .as_u64()
            .ok_or_else(shell_read_error)?;
        let digest = snapshot
            .as_object_mut()
            .and_then(|obj| obj.remove("projectIdentities"));
        let known = self
            .known_project_identities
            .as_deref()
            .is_some_and(|known| digest.as_ref().and_then(Value::as_str) == Some(known));
        let exact_head = self.after_sequence == Some(sequence);
        if self.after_sequence.is_some() && !exact_head && self.http_snapshot_fallback == Some(true)
        {
            return Ok((sequence, vec![json!({"kind":"snapshot-required"})], true));
        }
        // Older shell projections aren't stored. For an exact-head resume with the
        // same project identities, no replay is needed; otherwise send full state.
        let mut values = if exact_head && known {
            Vec::new()
        } else {
            vec![json!({"kind":"snapshot", "snapshot":snapshot})]
        };
        if self.request_completion_marker == Some(true) {
            values.push(json!({"kind":"synchronized"}));
        }
        Ok((sequence, values, false))
    }
}

fn shell_read_error() -> Value {
    json!({"_tag":"OrchestrationV2GetShellSnapshotError", "message":"Could not load the test workspace shell."})
}

fn shell_thread(launch: &LaunchThread) -> Value {
    let latest_user = launch
        .turn_items
        .iter()
        .rev()
        .find(|item| item["type"] == "user_message");
    let latest_message = launch.turn_items.last().map(|item| {
        json!({
            "id": item["messageId"], "text": item["text"], "updatedAt": item["updatedAt"],
            "role": if item["type"] == "user_message" { "user" } else { "assistant" },
        })
    });
    let mut shell = json!({
        "latestRunId": null, "activeRunId": null, "status": "idle",
        "pendingRuntimeRequest": null, "latestVisibleMessage": latest_message,
        "latestUserMessageAt": latest_user.map(|item| &item["updatedAt"]),
        "latestUserAuthoredMessageAt": latest_user
            .filter(|item| item["createdBy"] == "user").map(|item| &item["updatedAt"]),
        "hasActionableProposedPlan": false,
        "itemCount": launch.turn_items.len(), "visibleItemCount": launch.turn_items.len(),
    });
    for key in [
        "createdBy",
        "creationSource",
        "id",
        "projectId",
        "title",
        "providerInstanceId",
        "modelSelection",
        "runtimeMode",
        "interactionMode",
        "branch",
        "worktreePath",
        "lineage",
        "forkedFrom",
        "activeProviderThreadId",
        "createdAt",
        "updatedAt",
        "archivedAt",
        "settledOverride",
        "settledAt",
        "deletedAt",
    ] {
        shell[key] = launch.thread[key].clone();
    }
    shell
}

fn bounded_snapshot(launch: &LaunchThread, compact: bool) -> Value {
    let start = recent_projection_start(&launch.turn_items);
    let mut result = json!({
        "snapshotSequence": launch.turn_items.len(),
        "projection": projection(launch, &launch.turn_items[start..]),
        "historyCursor": page_cursor(launch, start), "hasMoreHistory": start > 0,
        "latestLocalTurnOrdinal": launch.turn_items.iter().filter_map(|item| item["ordinal"].as_u64()).max(),
    });
    if compact {
        result["projection"]["turnItems"] = json!([]);
        result["turnItemsOmitLocalVisible"] = json!(true);
    }
    result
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
    accept_bounded_snapshot: Option<bool>,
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
    accept_compact_turn_items: Option<bool>,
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
    pub(super) fn initial_items(self, store: &FixtureStore) -> Result<(u64, Vec<Value>), Value> {
        if self.thread_id != THREAD {
            return Err(projection_not_found(&self.thread_id));
        }
        let launch = store.read().map_err(|_| projection_read_error())?;
        let sequence = launch.turn_items.len() as u64;
        let mut items = match self.after_sequence {
            Some(cursor) if cursor <= sequence => events_after(&launch, cursor),
            _ if self.accept_bounded_snapshot == Some(true) => {
                let mut item =
                    bounded_snapshot(&launch, self.accept_compact_turn_items == Some(true));
                item["kind"] = json!("snapshot");
                vec![item]
            }
            _ => vec![snapshot(&launch, sequence)],
        };
        if self.request_completion_marker == Some(true) {
            items.push(json!({"kind": "synchronized"}));
        }
        Ok((sequence, items))
    }
}

fn projection_not_found(thread_id: &str) -> Value {
    json!({
        "_tag": "OrchestrationV2GetThreadProjectionError",
        "threadId": thread_id, "message": "The requested thread is not in the Rust fixture.",
    })
}

fn projection_read_error() -> Value {
    json!({
        "_tag": "OrchestrationV2GetThreadProjectionError", "threadId": THREAD,
        "message": "The stored test transcript could not be read.",
    })
}

fn events_after(launch: &LaunchThread, cursor: u64) -> Vec<Value> {
    launch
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
        .collect()
}

fn snapshot(launch: &LaunchThread, sequence: u64) -> Value {
    json!({
        "kind": "snapshot", "snapshotSequence": sequence,
        "projection": projection(launch, &launch.turn_items),
    })
}

fn projected_items(items: &[Value]) -> Vec<Value> {
    items
        .iter()
        .enumerate()
        .map(|(position, item)| {
            json!({
                "position": position, "visibility": "local", "sourceThreadId": THREAD,
                "sourceItemId": item["id"], "item": item,
            })
        })
        .collect()
}

fn projection(launch: &LaunchThread, items: &[Value]) -> Value {
    let thread = &launch.thread;
    json!({
        "thread": thread,
        "runs": [], "attempts": [], "nodes": [], "subagents": [], "providerSessions": [],
        "providerThreads": [], "providerTurns": [], "runtimeRequests": [], "messages": [],
        "plans": [], "turnItems": items, "visibleTurnItems": projected_items(items),
        "checkpointScopes": [], "checkpoints": [], "contextHandoffs": [],
        "contextTransfers": [], "updatedAt": thread["updatedAt"],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatibility_projection_keeps_ten_recent_user_turns_and_their_replies() {
        let mut items = Vec::new();
        for _ in 0..11 {
            items
                .push(json!({"type":"user_message","createdBy":"user","inputIntent":"turn_start"}));
            items.push(json!({"type":"assistant_message"}));
        }
        assert_eq!(recent_projection_start(&items), 2);
        assert_eq!(recent_projection_start(&items[2..]), 0);
        assert_eq!(
            recent_projection_start(&vec![json!({"type":"assistant_message"}); 80]),
            5
        );
    }

    #[test]
    fn seed_is_transactional_and_reopening_does_not_replace_rows() {
        let state = tempfile::tempdir().unwrap();
        assert_eq!(
            FixtureStore::open(state.path(), false)
                .unwrap()
                .read()
                .unwrap()
                .turn_items
                .len(),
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
        let data = FixtureStore::open(state.path(), false)
            .unwrap()
            .read()
            .unwrap();
        assert_eq!(data.turn_items.len(), 2);
        assert_eq!(data.turn_items[1]["text"], "Synthetic change persisted");
        db.execute("DELETE FROM fixture_turn_item WHERE seq = 1", [])
            .unwrap();
        assert!(FixtureStore::open(state.path(), false).is_err());
    }

    #[test]
    fn upgrades_v1_fixture_without_reseeding() {
        let state = tempfile::tempdir().unwrap();
        let mut db = Connection::open(state.path().join(DB_NAME)).unwrap();
        let tx = db.transaction().unwrap();
        seed(&tx).unwrap();
        tx.pragma_update(None, "user_version", 1).unwrap();
        let before = load(&tx).unwrap().turn_items;
        tx.commit().unwrap();
        let store = FixtureStore::open(state.path(), true).unwrap();
        assert_eq!(store.read().unwrap().turn_items, before);
        assert_eq!(
            db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_to_an_unrelated_file() {
        let state = tempfile::tempdir().unwrap();
        let target = state.path().join("untouched");
        std::fs::write(&target, b"not a fixture").unwrap();
        std::os::unix::fs::symlink(&target, state.path().join(DB_NAME)).unwrap();
        assert!(FixtureStore::open(state.path(), false).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"not a fixture");
    }

    #[test]
    fn refuses_foreign_or_newer_database_without_creating_tables() {
        let state = tempfile::tempdir().unwrap();
        let db = Connection::open(state.path().join(DB_NAME)).unwrap();
        db.execute("CREATE TABLE unrelated (id INTEGER)", [])
            .unwrap();
        assert!(FixtureStore::open(state.path(), false).is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row
                .get::<_, u32>(0))
                .unwrap(),
            1
        );
        db.pragma_update(None, "application_id", APP_ID).unwrap();
        db.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        assert!(FixtureStore::open(state.path(), false).is_err());
    }
}
