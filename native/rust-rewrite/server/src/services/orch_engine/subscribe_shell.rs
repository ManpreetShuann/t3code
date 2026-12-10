//! `orchestration.subscribeShell` on the services lane: the original's
//! `subscribeOrchestrationV2Shell` (`ws.ts`) and `ShellStream.ts`.
//!
//! The planning types decide what a resume reads; [`handle`] reads the
//! projection and event log of `statev2.sqlite` through the shared engine
//! store and keeps the stream live from the engine's commit broadcast.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, mpsc};

use super::super::orchestration::{
    db::Stored as DbStored,
    decode::{self, Invalid},
    events::{EventStore, ShellEvent},
    reads,
    shell::{PROJECTION_SCHEMA_VERSION, ShellQuery, read_shell_snapshot},
};
use super::super::{Dispatch, ServiceContext, missing_scope, stream_failure};
use super::event::StoredEvent;
use super::sqlite_store::{self, SqliteEngineStore};
use super::store::Store as _;

pub const SHELL_RESUME_MAX_GAP: u64 = 1_000;
pub const SHELL_REPLAY_PAYLOAD_BUDGET_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellResumePlan {
    /// Load a socket snapshot and continue live from its actual sequence.
    Snapshot,
    /// Emit only the resync marker and end the stream; the client fetches HTTP.
    SnapshotRequired,
    /// Replay the validated source range, then continue live from its upper bound.
    Replay {
        after_sequence: u64,
        through_sequence: u64,
    },
}

impl ShellResumePlan {
    pub fn resync_item(self) -> Option<Value> {
        (self == Self::SnapshotRequired).then(|| json!({"kind": "snapshot-required"}))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellResumeStart {
    Ready(ShellResumePlan),
    /// Read stats for this range before loading any replay events.
    CheckReplay(ShellReplayWindow),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellReplayWindow {
    after_sequence: u64,
    through_sequence: u64,
    fallback: ShellResumePlan,
}

impl ShellReplayWindow {
    /// Source range is (after_sequence, through_sequence].
    pub fn bounds(self) -> (u64, u64) {
        (self.after_sequence, self.through_sequence)
    }

    /// Use the total raw stored JSON bytes, not the projected/filtered items.
    pub fn admit_stored(
        self,
        raw_payload_bytes: u64,
    ) -> Result<AdmittedShellReplay, ShellResumePlan> {
        if raw_payload_bytes > SHELL_REPLAY_PAYLOAD_BUDGET_BYTES {
            return Err(self.fallback);
        }
        Ok(AdmittedShellReplay(self))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdmittedShellReplay(ShellReplayWindow);

impl AdmittedShellReplay {
    pub fn bounds(self) -> (u64, u64) {
        self.0.bounds()
    }

    /// Recheck the pruning watermark after reading; a prune racing the fetch
    /// must not allow a partial replay. The caller must discard replay on fallback.
    pub fn finish(self, pruned_through: u64) -> ShellResumePlan {
        let (after_sequence, through_sequence) = self.bounds();
        if after_sequence < pruned_through {
            return self.0.fallback;
        }
        ShellResumePlan::Replay {
            after_sequence,
            through_sequence,
        }
    }
}

/// Pin the source high-water for stats, replay, and live continuation. Match
/// the original ShellStream.ts gap and pruning checks, including at-head resume.
pub fn start_resume(
    after_sequence: Option<u64>,
    high_water: u64,
    pruned_through: u64,
    http_snapshot_fallback: bool,
) -> ShellResumeStart {
    let Some(after_sequence) = after_sequence else {
        return ShellResumeStart::Ready(ShellResumePlan::Snapshot);
    };
    if after_sequence == high_water {
        return ShellResumeStart::Ready(ShellResumePlan::Replay {
            after_sequence,
            through_sequence: high_water,
        });
    }

    let fallback = if http_snapshot_fallback {
        ShellResumePlan::SnapshotRequired
    } else {
        ShellResumePlan::Snapshot
    };
    if !matches!(high_water.checked_sub(after_sequence), Some(gap) if gap <= SHELL_RESUME_MAX_GAP)
        || after_sequence < pruned_through
    {
        return ShellResumeStart::Ready(fallback);
    }

    ShellResumeStart::CheckReplay(ShellReplayWindow {
        after_sequence,
        through_sequence: high_water,
        fallback,
    })
}

pub const SUBSCRIBE_SHELL: &str = "orchestration.subscribeShell";

pub const OWNED_TAGS: &[&str] = &[SUBSCRIBE_SHELL];

/// `SHELL_EVENT_BATCH_SIZE`.
const SHELL_EVENT_BATCH_SIZE: usize = 512;
/// The window `Stream.groupedWithin` waits to batch live events.
const SHELL_BATCH_WINDOW: Duration = Duration::from_millis(50);
/// How often a subscriber re-reads the log when no commit was announced, for
/// events a writer appended without the engine's broadcast.
const SHELL_POLL: Duration = Duration::from_millis(500);
/// `UNCHANGED_THREAD_SHELL_RESEND_MS`.
const UNCHANGED_RESEND: Duration = Duration::from_millis(5_000);
const MAX_TRACKED_SHELL_THREADS: usize = 2_048;
const READ: &str = "orchestration:read";

/// `ACKNOWLEDGED_THREAD_EVENTS`: optimistic client updates wait for these.
const ACKNOWLEDGED_THREAD_EVENTS: &[&str] = &[
    "thread.settled",
    "thread.unsettled",
    "thread.snoozed",
    "thread.unsnoozed",
    "thread.auto-settle-set",
    "thread.pinned",
    "thread.unpinned",
    "thread.pin-reordered",
    "thread.active-reordered",
    "thread.model-selection-updated",
    "thread.provider-switched",
];

/// `OrchestrationV2SubscribeShellInput`. The opt-in encodings (`compactShell`,
/// `compactIds`, `acceptShellDeltas`) and trims (`omitIdleSubagents`,
/// `omitOlderSettled`) are validated and answered with the full, untrimmed
/// shell, which every client accepts.
struct ShellInput {
    after_sequence: Option<i64>,
    http_snapshot_fallback: bool,
    completion_marker: bool,
}

fn decode_input(payload: &Value) -> Result<ShellInput, Invalid> {
    let map = decode::object(payload, "")?;
    let after_sequence = decode::optional(map, "", "afterSequence", decode::non_negative_int)?;
    let http_snapshot_fallback =
        decode::optional(map, "", "httpSnapshotFallback", |value, path| match value {
            Value::Bool(true) => Ok(true),
            _ => Err(Invalid(format!("{path}: expected true"))),
        })?
        .unwrap_or(false);
    decode::optional(map, "", "knownProjectIdentities", decode::string)?;
    let completion_marker =
        decode::optional(map, "", "requestCompletionMarker", decode::boolean)?.unwrap_or(false);
    for key in [
        "omitIdleSubagents",
        "omitOlderSettled",
        "compactShell",
        "compactIds",
        "acceptShellDeltas",
    ] {
        decode::optional(map, "", key, decode::boolean)?;
    }
    Ok(ShellInput {
        after_sequence,
        http_snapshot_fallback,
        completion_marker,
    })
}

fn stream_error(message: &str) -> Value {
    json!({"_tag": "OrchestrationV2GetShellSnapshotError", "message": message})
}

pub async fn handle(ctx: &ServiceContext, tag: &str, payload: &Value) -> Option<Dispatch> {
    if tag != SUBSCRIBE_SHELL {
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

/// What the subscriber has been sent, which decides what the live tail skips.
#[derive(Default)]
struct Sent {
    /// `subagentThreadIds`: threads whose transcript updates the shell skips.
    subagents: HashSet<String>,
    /// `skipUnchangedThreadShells`: each thread's last shell and when it went out.
    threads: HashMap<String, (Value, Instant)>,
}

struct Opened {
    /// The first batch is the initial chunk; later ones follow each Ack.
    batches: Vec<Vec<Value>>,
    /// The live tail reads events after this sequence; `None` ends the stream.
    live_after: Option<i64>,
    sent: Sent,
}

async fn open(ctx: &ServiceContext, input: ShellInput) -> Dispatch {
    let failed = || {
        Dispatch::Failure(stream_error(
            "Failed to prepare the application shell stream",
        ))
    };
    let Ok(store) = sqlite_store::shared(&ctx.state_dir) else {
        return failed();
    };
    // Subscribe before reading, so a commit during the snapshot still wakes the tail.
    let wake = store.subscribe_committed();
    let Ok(opened) = store.read(|sql| prepare(sql, &input)) else {
        return failed();
    };
    let Opened {
        mut batches,
        live_after,
        sent,
    } = opened;
    let initial = if batches.is_empty() {
        Vec::new()
    } else {
        batches.remove(0)
    };
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        for batch in batches {
            if tx.send(batch).await.is_err() {
                return;
            }
        }
        if let Some(cursor) = live_after {
            tail(store, wake, cursor, sent, tx).await;
        }
    });
    Dispatch::Stream {
        initial,
        updates: rx,
    }
}

/// The plan a snapshot-or-resync fallback takes.
fn fallback_plan(http_snapshot_fallback: bool) -> ShellResumePlan {
    if http_snapshot_fallback {
        ShellResumePlan::SnapshotRequired
    } else {
        ShellResumePlan::Snapshot
    }
}

/// The choice `subscribeOrchestrationV2Shell` makes between the snapshot, the
/// `snapshot-required` marker and a replay of the log from the cursor.
fn prepare(sql: &rusqlite::Connection, input: &ShellInput) -> DbStored<Opened> {
    let events = EventStore::on_connection(sql);
    let marker = |through: Option<i64>| -> Vec<Value> {
        if !input.completion_marker {
            return Vec::new();
        }
        let mut item = json!({"kind": "synchronized"});
        if let Some(through) = through {
            item["throughSequence"] = json!(through);
        }
        vec![item]
    };
    let from_plan = |plan: ShellResumePlan| -> DbStored<Opened> {
        if let Some(item) = plan.resync_item() {
            return Ok(Opened {
                batches: vec![vec![item]],
                live_after: None,
                sent: Sent::default(),
            });
        }
        let (snapshot, sequence, subagents) = load_snapshot(sql)?;
        let mut batches = vec![vec![json!({"kind": "snapshot", "snapshot": snapshot})]];
        let marker = marker(None);
        if !marker.is_empty() {
            batches.push(marker);
        }
        Ok(Opened {
            batches,
            live_after: Some(sequence),
            sent: Sent {
                subagents,
                ..Sent::default()
            },
        })
    };
    let Some(after) = input.after_sequence else {
        return from_plan(ShellResumePlan::Snapshot);
    };
    let high_water = events.latest_application_sequence()?;
    let pruned_through = events.pruned_through_sequence()?.unwrap_or(0);
    let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);
    let signed = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    let plan = match start_resume(
        Some(unsigned(after)),
        unsigned(high_water),
        unsigned(pruned_through),
        input.http_snapshot_fallback,
    ) {
        ShellResumeStart::Ready(plan) => plan,
        ShellResumeStart::CheckReplay(window) => {
            let (low, high) = window.bounds();
            let (_, raw_bytes) = events.application_replay_stats(signed(low), signed(high))?;
            match window.admit_stored(unsigned(raw_bytes)) {
                Err(plan) => plan,
                Ok(admitted) => {
                    admitted.finish(unsigned(events.pruned_through_sequence()?.unwrap_or(0)))
                }
            }
        }
    };
    let ShellResumePlan::Replay {
        after_sequence,
        through_sequence,
    } = plan
    else {
        return from_plan(plan);
    };
    let through = signed(through_sequence);
    let mut sent = Sent {
        subagents: active_subagent_ids(sql)?,
        ..Sent::default()
    };
    let replayed = if after_sequence < through_sequence {
        let rows = events.read_shell_events(
            signed(after_sequence),
            through,
            signed(SHELL_RESUME_MAX_GAP) + 1,
        )?;
        // A prune pass during the read publishes its boundary first.
        if after < events.pruned_through_sequence()?.unwrap_or(0) {
            return from_plan(fallback_plan(input.http_snapshot_fallback));
        }
        Some(
            rows.into_iter()
                .filter(|row| should_publish(row, &mut sent.subagents))
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    let marker = marker(replayed.as_ref().map(|_| through));
    let mut batches: Vec<Vec<Value>> = Vec::new();
    match replayed {
        Some(rows) if !rows.is_empty() => {
            let single_chunk = input.completion_marker && rows.len() <= SHELL_EVENT_BATCH_SIZE;
            for group in rows.chunks(SHELL_EVENT_BATCH_SIZE) {
                let items = shell_items(sql, group, &mut sent)?;
                if !items.is_empty() {
                    batches.push(items);
                }
            }
            if single_chunk {
                let mut all: Vec<Value> = batches.drain(..).flatten().collect();
                all.extend(marker);
                batches.push(all);
            } else if !marker.is_empty() {
                batches.push(marker);
            }
        }
        _ => {
            if !marker.is_empty() {
                batches.push(marker);
            }
        }
    }
    Ok(Opened {
        batches,
        live_after: Some(through),
        sent,
    })
}

/// `loadSnapshot`: the active shell, every project and the head sequence, read
/// together so they agree.
fn load_snapshot(sql: &rusqlite::Connection) -> DbStored<(Value, i64, HashSet<String>)> {
    let sequence = EventStore::on_connection(sql).latest_application_sequence()?;
    let threads = read_shell_snapshot(
        sql,
        &ShellQuery {
            location: Some("active"),
            ..ShellQuery::default()
        },
    )?
    .threads;
    let subagents = threads
        .iter()
        .filter(|thread| {
            thread.pointer("/lineage/relationshipToParent") == Some(&json!("subagent"))
        })
        .filter_map(|thread| thread.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let snapshot = json!({
        "schemaVersion": PROJECTION_SCHEMA_VERSION,
        "snapshotSequence": sequence,
        "projects": reads::project_shells(sql)?,
        "threads": threads,
        "archivedThreads": [],
    });
    Ok((snapshot, sequence, subagents))
}

/// `listActiveSubagentThreadIds`.
fn active_subagent_ids(sql: &rusqlite::Connection) -> DbStored<HashSet<String>> {
    let mut statement = sql.prepare(
        "SELECT thread_id FROM orchestration_v2_projection_threads
         WHERE deleted_at IS NULL AND archived_at IS NULL
           AND json_extract(payload_json, '$.lineage.relationshipToParent') = 'subagent'",
    )?;
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<HashSet<_>, _>>()?;
    Ok(ids)
}

/// `isSubagentTranscriptEvent`, where `turnItemCanChangeUserWait` keeps the
/// items that move a parent's "input needed".
fn is_subagent_transcript_event(event_type: &str, payload: Option<&Value>) -> bool {
    match event_type {
        "turn-item.updated" => !payload
            .and_then(|item| item.get("type"))
            .and_then(Value::as_str)
            .is_some_and(|kind| matches!(kind, "secret_request" | "link_request" | "user_message")),
        "node.updated" | "provider-turn.updated" | "message.updated" => true,
        _ => false,
    }
}

/// `shouldPublishShellApplicationEvent`.
fn should_publish(event: &ShellEvent, subagents: &mut HashSet<String>) -> bool {
    if event.aggregate_kind == "project" {
        return true;
    }
    match event.event_type.as_str() {
        "thread.created" => {
            let subagent = event
                .payload
                .as_ref()
                .and_then(|payload| payload.pointer("/lineage/relationshipToParent"))
                == Some(&json!("subagent"));
            if subagent {
                subagents.insert(event.stream_id.clone());
            }
            true
        }
        "thread.deleted" => true,
        other => {
            !(subagents.contains(&event.stream_id)
                && is_subagent_transcript_event(other, event.payload.as_ref()))
        }
    }
}

/// `coalesceShellApplicationEvents` then `projectShellItems`: each aggregate's
/// last event becomes one item, ordered by sequence.
fn shell_items(
    sql: &rusqlite::Connection,
    events: &[ShellEvent],
    sent: &mut Sent,
) -> DbStored<Vec<Value>> {
    let mut latest: HashMap<String, (&ShellEvent, bool)> = HashMap::new();
    for event in events {
        let key = format!("{}:{}", event.aggregate_kind, event.stream_id);
        let acknowledges = event.aggregate_kind == "thread"
            && ACKNOWLEDGED_THREAD_EVENTS.contains(&event.event_type.as_str());
        let previous = latest.get(&key).is_some_and(|(_, ack)| *ack);
        latest.insert(key, (event, previous || acknowledges));
    }
    let mut coalesced: Vec<(&ShellEvent, bool)> = latest.into_values().collect();
    coalesced.sort_by_key(|(event, _)| event.sequence);

    let thread_ids: Vec<String> = coalesced
        .iter()
        .filter(|(event, _)| event.aggregate_kind == "thread")
        .map(|(event, _)| event.stream_id.clone())
        .collect();
    let mut shells: HashMap<String, Value> = HashMap::new();
    if !thread_ids.is_empty() {
        let read = read_shell_snapshot(
            sql,
            &ShellQuery {
                thread_ids: Some(thread_ids),
                ..ShellQuery::default()
            },
        )?;
        for shell in read.threads.into_iter().chain(read.archived_threads) {
            if let Some(id) = shell.get("id").and_then(Value::as_str).map(str::to_owned) {
                shells.insert(id, shell);
            }
        }
    }
    let projects = if coalesced.iter().any(|(event, _)| {
        event.aggregate_kind == "project" && event.event_type != "project.deleted"
    }) {
        reads::project_shells(sql)?
    } else {
        Vec::new()
    };

    let now = Instant::now();
    let mut items = Vec::with_capacity(coalesced.len());
    for (event, acknowledges) in coalesced {
        if event.aggregate_kind == "project" {
            let project = (event.event_type != "project.deleted")
                .then(|| {
                    projects.iter().find(|project| {
                        project.get("id").and_then(Value::as_str) == Some(&event.stream_id)
                    })
                })
                .flatten();
            items.push(match project {
                Some(project) => json!({
                    "kind": "project.updated",
                    "sequence": event.sequence,
                    "project": project,
                }),
                None => json!({
                    "kind": "project.removed",
                    "sequence": event.sequence,
                    "projectId": event.stream_id,
                }),
            });
            continue;
        }
        match shells.remove(&event.stream_id) {
            Some(shell) if shell.get("archivedAt").is_none_or(Value::is_null) => {
                if unchanged_since_last_send(&sent.threads, &shell, acknowledges, now) {
                    continue;
                }
                if sent.threads.len() >= MAX_TRACKED_SHELL_THREADS {
                    sent.threads.clear();
                }
                sent.threads
                    .insert(event.stream_id.clone(), (shell.clone(), now));
                items.push(json!({
                    "kind": "thread.updated",
                    "sequence": event.sequence,
                    "location": "active",
                    "thread": shell,
                }));
            }
            _ => {
                sent.threads.remove(&event.stream_id);
                items.push(json!({
                    "kind": "thread.removed",
                    "sequence": event.sequence,
                    "location": "active",
                    "threadId": event.stream_id,
                }));
            }
        }
    }
    Ok(items)
}

/// `skipUnchangedThreadShells`: a shell equal to the last one sent, apart from
/// `updatedAt`, is dropped for five seconds unless a command awaits its receipt.
fn unchanged_since_last_send(
    sent: &HashMap<String, (Value, Instant)>,
    shell: &Value,
    acknowledges: bool,
    now: Instant,
) -> bool {
    let Some(id) = shell.get("id").and_then(Value::as_str) else {
        return false;
    };
    let Some((previous, at)) = sent.get(id) else {
        return false;
    };
    if acknowledges || now.duration_since(*at) >= UNCHANGED_RESEND {
        return false;
    }
    let without_updated_at = |value: &Value| {
        let mut object: Map<String, Value> = value.as_object().cloned().unwrap_or_default();
        object.remove("updatedAt");
        object
    };
    without_updated_at(previous) == without_updated_at(shell)
}

/// `liveFrom`: wake on a commit (or the poll), wait the batching window, then
/// send every shell change after the cursor.
async fn tail(
    store: Arc<SqliteEngineStore>,
    mut wake: broadcast::Receiver<Arc<StoredEvent>>,
    mut cursor: i64,
    mut sent: Sent,
    tx: mpsc::Sender<Vec<Value>>,
) {
    loop {
        tokio::select! {
            _ = tx.closed() => return,
            woke = wake.recv() => {
                if matches!(woke, Err(broadcast::error::RecvError::Closed)) {
                    tokio::time::sleep(SHELL_POLL).await;
                }
            }
            _ = tokio::time::sleep(SHELL_POLL) => {}
        }
        tokio::select! {
            _ = tx.closed() => return,
            _ = tokio::time::sleep(SHELL_BATCH_WINDOW) => {}
        }
        loop {
            let read = store.read(|sql| {
                let events = EventStore::on_connection(sql).read_shell_events(
                    cursor,
                    i64::MAX,
                    i64::try_from(SHELL_EVENT_BATCH_SIZE).unwrap_or(512),
                )?;
                let Some(last) = events.last().map(|event| event.sequence) else {
                    return Ok(None);
                };
                let kept: Vec<ShellEvent> = events
                    .into_iter()
                    .filter(|event| should_publish(event, &mut sent.subagents))
                    .collect();
                let items = shell_items(sql, &kept, &mut sent)?;
                Ok(Some((last, items)))
            });
            let (last, items) = match read {
                Ok(Some(read)) => read,
                Ok(None) => break,
                Err(_) => {
                    let _ = tx
                        .send(stream_failure(stream_error(
                            "Failed while streaming the application shell",
                        )))
                        .await;
                    return;
                }
            };
            cursor = last;
            if !items.is_empty() && tx.send(items).await.is_err() {
                return;
            }
        }
    }
}
