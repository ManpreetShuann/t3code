//! `orchestration.subscribeThread` on the services lane: the original's
//! `subscribeOrchestrationV2Thread` (`ws.ts`), `ThreadStream.ts` and
//! `ThreadLiveEventCoalescer.ts`.
//!
//! The planning types decide whether a cursor replays or snapshots; [`handle`]
//! reads the projection and event log of `statev2.sqlite` through the shared
//! engine store and keeps the stream live from the engine's commit broadcast.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use super::super::orchestration::{
    db::StoreError as DbError,
    decode::{self, Invalid},
    events::{EventStore, ReadQuery, StoredEvent as LoggedEvent},
    projection::{self, Projected},
};
use super::super::{Dispatch, ServiceContext, missing_scope, stream_failure};
use super::event::StoredEvent;
use super::sqlite_store::{self, SqliteEngineStore};
use super::store::Store as _;

pub const THREAD_RESUME_MAX_REPLAY_EVENTS: usize = 128;
pub const THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES: usize = 1_048_576;
pub const THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES: usize = 1_048_576;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadResumePlan {
    /// The caller must load a real snapshot and use its own sequence for live continuation.
    Snapshot,
    /// Replay the exclusive/inclusive range, then continue live from the store high-water.
    Replay {
        after_sequence: u64,
        through_sequence: u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReplayStats {
    pub event_count: usize,
    pub raw_payload_bytes: usize,
    /// True only for retained creation with a currently present thread shell.
    pub has_create_with_current_shell: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReplayWindow {
    pub after_sequence: u64,
    pub high_water: u64,
}

impl ReplayWindow {
    /// Check before loading replay. A thread already at its own high-water
    /// must not be forced to snapshot by pruning elsewhere in the stream.
    pub fn is_available(self, pruned_through: u64) -> bool {
        self.after_sequence <= self.high_water
            && (self.after_sequence == self.high_water || self.after_sequence >= pruned_through)
    }

    /// Check stored stats before decoding/projecting replay rows.
    pub fn admits_stored(self, pruned_through: u64, stats: ReplayStats) -> bool {
        self.is_available(pruned_through)
            && stats.event_count <= THREAD_RESUME_MAX_REPLAY_EVENTS
            && stats.raw_payload_bytes <= THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES
            && !stats.has_create_with_current_shell
    }

    /// Final check with the latest pruning watermark *after* loading replay.
    /// Input must be final projected wire items, after deletion truncation and
    /// update coalescing; no store row or cursor is invented by this helper.
    pub fn finish(
        self,
        pruned_through: u64,
        stats: ReplayStats,
        projected_items: &[Value],
    ) -> ThreadResumePlan {
        if !self.admits_stored(pruned_through, stats)
            || projected_items.len() > THREAD_RESUME_MAX_REPLAY_EVENTS
            || !wire_fits(projected_items)
        {
            return ThreadResumePlan::Snapshot;
        }
        ThreadResumePlan::Replay {
            after_sequence: self.after_sequence,
            through_sequence: self.high_water,
        }
    }
}

/// The wire counts each JSON item in UTF-8, not array brackets or separators.
/// Stream serialization into a bounded counter rather than collecting strings.
fn wire_fits(items: &[Value]) -> bool {
    struct Budget(usize);

    impl Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or_else(|| io::Error::other("thread replay exceeds encoded byte budget"))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut budget = Budget(THREAD_RESUME_MAX_REPLAY_ENCODED_BYTES);
    items
        .iter()
        .all(|item| serde_json::to_writer(&mut budget, item).is_ok())
}

/// No cursor means a fresh subscription needs a snapshot, not replay from zero.
pub fn replay_window(after_sequence: Option<u64>, high_water: u64) -> Option<ReplayWindow> {
    after_sequence.map(|after_sequence| ReplayWindow {
        after_sequence,
        high_water,
    })
}

/// Append this only *after* a successfully emitted snapshot or replay and
/// before live events; never include it in the replay count or byte budget.
pub fn completion_marker(requested: bool) -> Option<Value> {
    requested.then(|| json!({"kind": "synchronized"}))
}

pub const SUBSCRIBE_THREAD: &str = "orchestration.subscribeThread";

pub const OWNED_TAGS: &[&str] = &[SUBSCRIBE_THREAD];

const READ: &str = "orchestration:read";
/// How many events one live read takes.
const LIVE_READ_LIMIT: i64 = 512;
/// `COALESCE_WINDOW`: how long a live update waits for a newer one to replace it.
const COALESCE_WINDOW: Duration = Duration::from_millis(50);
/// How often a subscriber re-reads the log when no commit was announced.
const LIVE_POLL: Duration = Duration::from_millis(500);

/// `OrchestrationV2SubscribeThreadInput`. The opt-in encodings the original
/// applies for `accept*` flags (compact turn items, deduplicated and compact
/// bodies, text deltas, deferred work) are validated and answered with the
/// full encoding, which every client accepts.
struct ThreadInput {
    thread_id: String,
    after_sequence: Option<i64>,
    completion_marker: bool,
    bounded: bool,
}

fn decode_input(payload: &Value) -> Result<ThreadInput, Invalid> {
    let map = decode::object(payload, "")?;
    let thread_id = decode::required(map, "", "threadId", decode::trimmed)?;
    let after_sequence = decode::optional(map, "", "afterSequence", decode::non_negative_int)?;
    let flag = |key: &str| decode::optional(map, "", key, decode::boolean);
    let completion_marker = flag("requestCompletionMarker")?.unwrap_or(false);
    let bounded = flag("acceptBoundedSnapshot")?.unwrap_or(false);
    for key in [
        "acceptDeferredWork",
        "acceptDeferredTurns",
        "acceptCompactTurnItems",
        "acceptDedupedBodies",
        "acceptCompactIds",
        "acceptTextDeltas",
        "acceptCompactItemBodies",
        "acceptPrunedOffWindowMessages",
    ] {
        flag(key)?;
    }
    Ok(ThreadInput {
        thread_id,
        after_sequence,
        completion_marker,
        bounded,
    })
}

/// `OrchestrationV2GetThreadProjectionError`.
fn thread_error(thread_id: &str, message: &str) -> Value {
    json!({
        "_tag": "OrchestrationV2GetThreadProjectionError",
        "threadId": thread_id,
        "message": message,
    })
}

pub async fn handle(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if tag != SUBSCRIBE_THREAD {
        return None;
    }
    let input = match decode_input(payload) {
        Ok(input) => input,
        Err(Invalid(message)) => {
            return Some(super::super::server_misc::invalid_payload(tag, message));
        }
    };
    if !ctx.has_scope(READ) {
        return Some(missing_scope(READ));
    }
    Some(open(ctx, input).await)
}

struct Opened {
    /// The first chunk: the snapshot or replay, then the completion marker.
    initial: Vec<Value>,
    /// The live tail reads this thread's events after this sequence.
    live_after: i64,
}

async fn open(ctx: &ServiceContext, input: ThreadInput) -> Dispatch {
    let thread_id = input.thread_id.clone();
    let Ok(store) = sqlite_store::shared(&ctx.state_dir) else {
        return Dispatch::Failure(thread_error(
            &thread_id,
            &format!("Failed to load orchestration V2 thread {thread_id}"),
        ));
    };
    // Subscribe before reading, so a commit during the snapshot still wakes the tail.
    let wake = store.subscribe_committed();
    let opened = match store.read(|sql| Ok(prepare(sql, &input))) {
        Ok(Ok(opened)) => opened,
        Ok(Err(error)) => return Dispatch::Failure(error),
        Err(_) => {
            return Dispatch::Failure(thread_error(
                &thread_id,
                &format!("Failed to load orchestration V2 thread {thread_id}"),
            ));
        }
    };
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(tail(store, wake, thread_id, opened.live_after, tx));
    Dispatch::Stream {
        initial: opened.initial,
        updates: rx,
    }
}

/// The choice `subscribeOrchestrationV2Thread` makes between a replay of the
/// thread's events from the cursor and a fresh snapshot.
fn prepare(sql: &rusqlite::Connection, input: &ThreadInput) -> Result<Opened, Value> {
    let id = input.thread_id.as_str();
    let events = EventStore::on_connection(sql);
    let marker = completion_marker(input.completion_marker);
    let load_failed =
        |_: DbError| thread_error(id, &format!("Failed to load orchestration V2 thread {id}"));
    let prepare_failed = |_: DbError| {
        thread_error(
            id,
            &format!("Failed to prepare orchestration V2 thread {id} replay"),
        )
    };
    let snapshot_then_live = || -> Result<Opened, Value> {
        let projected = projection::full_thread_projection(sql, id).map_err(load_failed)?;
        let Projected::Found(projection) = projected else {
            return Err(thread_error(
                id,
                &format!("Failed to load orchestration V2 thread {id}"),
            ));
        };
        let sequence = events
            .latest_agent_sequence(Some(id))
            .map_err(load_failed)?;
        let mut snapshot = json!({
            "kind": "snapshot",
            "snapshotSequence": sequence,
            "projection": projection,
        });
        if input.bounded {
            let latest_local_turn_ordinal = snapshot["projection"]["turnItems"]
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .filter_map(|item| item["ordinal"].as_i64())
                        .max()
                });
            snapshot["historyCursor"] = Value::Null;
            snapshot["hasMoreHistory"] = json!(false);
            snapshot["latestLocalTurnOrdinal"] = json!(latest_local_turn_ordinal);
        }
        let mut initial = vec![snapshot];
        initial.extend(marker.clone());
        Ok(Opened {
            initial,
            live_after: sequence,
        })
    };

    let Some(after) = input.after_sequence else {
        return snapshot_then_live();
    };
    let high_water = events
        .latest_agent_sequence(Some(id))
        .map_err(prepare_failed)?;
    let pruned = |events: &EventStore| -> Result<u64, Value> {
        Ok(u64::try_from(
            events
                .pruned_through_sequence()
                .map_err(prepare_failed)?
                .unwrap_or(0),
        )
        .unwrap_or(0))
    };
    let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);
    let Some(window) = replay_window(Some(unsigned(after)), unsigned(high_water)) else {
        return snapshot_then_live();
    };
    if !window.is_available(pruned(&events)?) {
        return snapshot_then_live();
    }
    let (event_count, raw_bytes, has_create) = events
        .agent_replay_stats(
            id,
            after,
            high_water,
            i64::try_from(THREAD_RESUME_MAX_REPLAY_EVENTS).unwrap_or(128),
        )
        .map_err(|_| {
            thread_error(
                id,
                &format!("Failed to measure orchestration V2 thread {id} replay"),
            )
        })?;
    // Retained creation events may describe a thread that is gone; replace the
    // replay with a snapshot only when the thread still exists.
    let current_shell = has_create
        && sql
            .query_row(
                "SELECT 1 FROM orchestration_v2_projection_threads
                 WHERE thread_id = ?1 AND deleted_at IS NULL",
                [id],
                |_| Ok(()),
            )
            .is_ok();
    let stats = ReplayStats {
        event_count: usize::try_from(event_count).unwrap_or(usize::MAX),
        raw_payload_bytes: usize::try_from(raw_bytes).unwrap_or(usize::MAX),
        has_create_with_current_shell: current_shell,
    };
    if !window.admits_stored(pruned(&events)?, stats) {
        return snapshot_then_live();
    }
    let rows = events
        .read_agent_events(&ReadQuery {
            after_sequence: after,
            through_sequence: Some(high_water),
            thread_id: Some(id.to_owned()),
            limit: Some(i64::try_from(THREAD_RESUME_MAX_REPLAY_EVENTS).unwrap_or(128) + 1),
            ..ReadQuery::default()
        })
        .map_err(|_| {
            thread_error(
                id,
                &format!("Failed while replaying orchestration V2 thread {id}"),
            )
        })?;
    let items: Vec<Value> = rows.into_iter().map(event_item).collect();
    // A deleted thread reads as gone: its replay starts at the deletion.
    let deletion = items
        .iter()
        .rposition(|item| item["event"]["type"] == "thread.deleted");
    let kept = match deletion {
        Some(index) => &items[index..],
        None => &items[..],
    };
    let replay = coalesce_live_updated_events(kept);
    match window.finish(pruned(&events)?, stats, &replay) {
        ThreadResumePlan::Snapshot => snapshot_then_live(),
        ThreadResumePlan::Replay {
            through_sequence, ..
        } => {
            let mut initial = replay;
            initial.extend(marker);
            Ok(Opened {
                initial,
                live_after: i64::try_from(through_sequence).unwrap_or(high_water),
            })
        }
    }
}

/// `threadStreamEventItem`.
fn event_item(stored: LoggedEvent) -> Value {
    json!({"kind": "event", "sequence": stored.sequence, "event": stored.event})
}

/// `coalescibleUpdateKey`: updates that replace a whole entity, keyed by it.
fn coalescible_update_key(item: &Value) -> Option<String> {
    let event = &item["event"];
    let kind = event["type"].as_str()?;
    let prefix = format!(
        "{}\0{}\0{}",
        event["threadId"].as_str().unwrap_or_default(),
        event["runId"].as_str().unwrap_or_default(),
        kind
    );
    let payload = &event["payload"];
    if kind == "message.updated" {
        return (payload["role"] == "assistant" && payload["streaming"] == true)
            .then(|| format!("{prefix}\0{}", payload["id"].as_str().unwrap_or_default()));
    }
    if kind != "turn-item.updated" || payload["status"] != "running" {
        return None;
    }
    let item_type = payload["type"].as_str()?;
    match item_type {
        "assistant_message" | "reasoning" => {
            if payload["streaming"] != true {
                return None;
            }
        }
        "command_execution" | "file_change" | "file_search" | "web_search" | "dynamic_tool" => {}
        _ => return None,
    }
    Some(format!(
        "{prefix}\0{item_type}\0{}",
        payload["id"].as_str().unwrap_or_default()
    ))
}

/// `coalesceLiveUpdatedEvents`: each survivor keeps its own position and
/// sequence, so a resume cursor cannot skip an unrelated earlier update.
fn coalesce_live_updated_events(events: &[Value]) -> Vec<Value> {
    let mut latest_updates: HashMap<String, usize> = HashMap::new();
    let mut superseded: HashSet<usize> = HashSet::new();
    let mut pending_keys: HashMap<String, String> = HashMap::new();
    for (index, item) in events.iter().enumerate() {
        let Some(key) = coalescible_update_key(item) else {
            latest_updates.clear();
            pending_keys.clear();
            continue;
        };
        let kind = item["event"]["type"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if pending_keys
            .get(&kind)
            .is_some_and(|pending| *pending != key)
        {
            latest_updates.clear();
        }
        pending_keys.insert(kind, key.clone());
        if let Some(previous) = latest_updates.insert(key, index) {
            superseded.insert(previous);
        }
    }
    events
        .iter()
        .enumerate()
        .filter(|(index, _)| !superseded.contains(index))
        .map(|(_, item)| item.clone())
        .collect()
}

/// `eventStreamFrom`: wake on a commit (or the poll), wait the coalescing
/// window, then send this thread's events after the cursor.
async fn tail(
    store: Arc<SqliteEngineStore>,
    mut wake: broadcast::Receiver<Arc<StoredEvent>>,
    thread_id: String,
    mut cursor: i64,
    tx: mpsc::Sender<Vec<Value>>,
) {
    loop {
        tokio::select! {
            _ = tx.closed() => return,
            woke = wake.recv() => {
                if matches!(woke, Err(broadcast::error::RecvError::Closed)) {
                    tokio::time::sleep(LIVE_POLL).await;
                }
            }
            _ = tokio::time::sleep(LIVE_POLL) => {}
        }
        tokio::select! {
            _ = tx.closed() => return,
            _ = tokio::time::sleep(COALESCE_WINDOW) => {}
        }
        loop {
            let read = store.read(|sql| {
                EventStore::on_connection(sql).read_agent_events(&ReadQuery {
                    after_sequence: cursor,
                    thread_id: Some(thread_id.clone()),
                    limit: Some(LIVE_READ_LIMIT),
                    ..ReadQuery::default()
                })
            });
            let rows = match read {
                Ok(rows) if rows.is_empty() => break,
                Ok(rows) => rows,
                Err(_) => {
                    let message =
                        format!("Failed while streaming orchestration V2 thread {thread_id}");
                    let _ = tx
                        .send(stream_failure(thread_error(&thread_id, &message)))
                        .await;
                    return;
                }
            };
            let full_page = i64::try_from(rows.len()).unwrap_or(0) >= LIVE_READ_LIMIT;
            cursor = rows.last().map_or(cursor, |row| row.sequence);
            let items: Vec<Value> = rows.into_iter().map(event_item).collect();
            let items = coalesce_live_updated_events(&items);
            if tx.send(items).await.is_err() {
                return;
            }
            if !full_page {
                break;
            }
        }
    }
}
