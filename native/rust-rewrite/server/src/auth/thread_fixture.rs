//! An opt-in, read-only thread used by compatibility and desktop tests.
//! It never reads real data, runs a provider, or writes a transcript.
use serde::Deserialize;
use serde_json::{Value, json};

const THREAD: &str = "rust-fixture-thread";
const TIME: &str = "2026-01-01T00:00:00.000Z";
const HIGH_WATER: u64 = 1;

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
        let mut items = match self.after_sequence {
            Some(cursor) if cursor == HIGH_WATER => Vec::new(),
            Some(cursor) if cursor < HIGH_WATER => vec![json!({
                "kind": "event", "sequence": HIGH_WATER,
                "event": {
                    "id": "rust-fixture-event", "threadId": THREAD, "occurredAt": TIME,
                    "type": "turn-item.updated", "payload": assistant_item(),
                },
            })],
            _ => vec![snapshot()],
        };
        if self.request_completion_marker == Some(true) {
            items.push(json!({"kind": "synchronized"}));
        }
        Ok(items)
    }
}

fn assistant_item() -> Value {
    json!({
        "id": "rust-fixture-item", "type": "assistant_message", "threadId": THREAD,
        "runId": null, "nodeId": null, "providerThreadId": null, "providerTurnId": null,
        "nativeItemRef": null, "parentItemId": null, "ordinal": 1, "status": "completed",
        "title": null, "startedAt": null, "completedAt": TIME, "updatedAt": TIME,
        "messageId": "rust-fixture-message", "text": "This is a deterministic Rust test transcript.",
        "streaming": false,
    })
}

fn snapshot() -> Value {
    let item = assistant_item();
    json!({
        "kind": "snapshot", "snapshotSequence": HIGH_WATER,
        "projection": {
            "thread": {
                "createdBy": "user", "creationSource": "web", "id": THREAD,
                "projectId": "rust-fixture-project", "title": "Rust test transcript",
                "providerInstanceId": "codex",
                "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
                "runtimeMode": "approval-required", "interactionMode": "default",
                "branch": null, "worktreePath": null, "activeProviderThreadId": null,
                "lineage": {
                    "parentThreadId": null, "relationshipToParent": null, "rootThreadId": THREAD,
                },
                "forkedFrom": null, "createdAt": TIME, "updatedAt": TIME,
                "archivedAt": null, "deletedAt": null,
            },
            "runs": [], "attempts": [], "nodes": [], "subagents": [], "providerSessions": [],
            "providerThreads": [], "providerTurns": [], "runtimeRequests": [], "messages": [],
            "plans": [], "turnItems": [item],
            "visibleTurnItems": [{
                "position": 0, "visibility": "local", "sourceThreadId": THREAD,
                "sourceItemId": item["id"], "item": item,
            }],
            "checkpointScopes": [], "checkpoints": [], "contextHandoffs": [],
            "contextTransfers": [], "updatedAt": TIME,
        },
    })
}
