//! An opt-in, read-only thread used by compatibility and desktop tests.
//! It never reads real data, runs a provider, or writes a transcript.
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Value, json};

const THREAD: &str = "launch-check-thread";
const DATA: &str = include_str!("../../fixtures/launch-thread.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchThread {
    thread: Value,
    turn_items: Vec<Value>,
}

static LAUNCH_THREAD: LazyLock<LaunchThread> = LazyLock::new(|| {
    serde_json::from_str(DATA).expect("checked-in launch fixture must be valid JSON")
});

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
    pub(super) fn initial_items(self) -> Result<Vec<Value>, Value> {
        if self.thread_id != THREAD {
            return Err(json!({
                "_tag": "OrchestrationV2GetThreadProjectionError",
                "threadId": self.thread_id,
                "message": "The requested thread is not in the Rust fixture.",
            }));
        }
        let sequence = LAUNCH_THREAD.turn_items.len() as u64;
        let mut items = match self.after_sequence {
            Some(cursor) if cursor <= sequence => LAUNCH_THREAD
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
            _ => vec![snapshot(sequence)],
        };
        if self.request_completion_marker == Some(true) {
            items.push(json!({"kind": "synchronized"}));
        }
        Ok(items)
    }
}

fn snapshot(sequence: u64) -> Value {
    let thread = &LAUNCH_THREAD.thread;
    let items = &LAUNCH_THREAD.turn_items;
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
