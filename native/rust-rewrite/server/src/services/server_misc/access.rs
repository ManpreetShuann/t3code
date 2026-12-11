//! `subscribeAuthAccess` (apps/server/src/ws.ts): a snapshot of the pairing
//! links, client sessions and trusted devices, then one event per change.
//!
//! The auth store lives on the connection, not in a service family, so the
//! connection hands in an [`AccessFeed`]. Every change the feed announces is
//! diffed against the last snapshot sent, which yields the original's
//! `pairingLinkUpserted`, `pairingLinkRemoved`, `clientUpserted` and
//! `clientRemoved` events; a change to the trusted devices sends a fresh
//! snapshot, as `connectDevicesChanged` does there.

use std::{collections::HashMap, sync::Arc};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::{invalid_payload, require, wire};
use crate::services::{Dispatch, ServiceContext};

pub const TAG: &str = "subscribeAuthAccess";

/// What the connection knows about the access store.
pub trait AccessFeed: Send + Sync {
    /// `loadAuthAccessSnapshot`: `{pairingLinks, clientSessions, connectDevices}`.
    fn snapshot(&self) -> Result<Value, String>;
    /// Ticks after any change to a pairing link, client session or device.
    fn changes(&self) -> watch::Receiver<u64>;
}

fn event(revision: u64, kind: &str, payload: Value) -> Value {
    json!({"version": 1, "revision": revision, "type": kind, "payload": payload})
}

fn keyed<'a>(items: &'a Value, key: &str) -> HashMap<&'a str, &'a Value> {
    items
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| Some((item.get(key)?.as_str()?, item)))
        .collect()
}

/// One list of the snapshot and the events that report its changes.
struct Collection {
    field: &'static str,
    key: &'static str,
    upserted: &'static str,
    removed: &'static str,
}

fn diff(
    collection: &Collection,
    before: &Value,
    after: &Value,
    revision: &mut u64,
    out: &mut Vec<Value>,
) {
    let Collection {
        field,
        key,
        upserted,
        removed,
    } = collection;
    let (before, after_items) = (keyed(&before[*field], key), &after[*field]);
    let current = keyed(after_items, key);
    let mut ids: Vec<&str> = before
        .keys()
        .filter(|id| !current.contains_key(*id))
        .copied()
        .collect();
    ids.sort_unstable();
    for id in ids {
        *revision += 1;
        let mut payload = serde_json::Map::new();
        payload.insert((*key).to_owned(), json!(id));
        out.push(event(*revision, removed, Value::Object(payload)));
    }
    for item in after_items.as_array().into_iter().flatten() {
        let Some(id) = item.get(key).and_then(Value::as_str) else {
            continue;
        };
        if before.get(id) != Some(&item) {
            *revision += 1;
            out.push(event(*revision, upserted, item.clone()));
        }
    }
}

/// Events that turn `before` into `after`, numbered from `revision + 1`.
fn changes_between(before: &Value, after: &Value, revision: &mut u64) -> Vec<Value> {
    if before["connectDevices"] != after["connectDevices"] {
        *revision += 1;
        return vec![event(*revision, "snapshot", after.clone())];
    }
    let mut out = Vec::new();
    let links = Collection {
        field: "pairingLinks",
        key: "id",
        upserted: "pairingLinkUpserted",
        removed: "pairingLinkRemoved",
    };
    let clients = Collection {
        field: "clientSessions",
        key: "sessionId",
        upserted: "clientUpserted",
        removed: "clientRemoved",
    };
    diff(&links, before, after, revision, &mut out);
    diff(&clients, before, after, revision, &mut out);
    out
}

fn stream_error(message: impl Into<String>) -> Value {
    json!({"_tag": "AuthAccessStreamError", "message": message.into()})
}

/// The handler for `subscribeAuthAccess`; `access:read` is checked before the
/// payload is decoded.
pub fn subscribe(ctx: &ServiceContext, feed: Arc<dyn AccessFeed>, payload: &Value) -> Dispatch {
    if let Err(denied) = require(ctx, &["access:read"]) {
        return denied;
    }
    if let Err(message) = wire::empty_struct(payload) {
        return invalid_payload(TAG, message);
    }
    // Listen before reading, so a change during the read is not missed.
    let mut changes = feed.changes();
    changes.mark_unchanged();
    let initial = match feed.snapshot() {
        Ok(snapshot) => snapshot,
        Err(message) => return Dispatch::Failure(stream_error(message)),
    };
    let (sender, updates) = mpsc::channel(16);
    let first = event(1, "snapshot", initial.clone());
    tokio::spawn(async move {
        let (mut last, mut revision) = (initial, 1_u64);
        loop {
            tokio::select! {
                () = sender.closed() => return,
                changed = changes.changed() => if changed.is_err() { return },
            }
            let next = match feed.snapshot() {
                Ok(next) => next,
                Err(message) => {
                    let _ = sender
                        .send(crate::services::stream_failure(stream_error(message)))
                        .await;
                    return;
                }
            };
            let batch = changes_between(&last, &next, &mut revision);
            last = next;
            if !batch.is_empty() && sender.send(batch).await.is_err() {
                return;
            }
        }
    });
    Dispatch::Stream {
        initial: vec![first],
        updates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(id: &str, label: &str) -> Value {
        json!({"id": id, "label": label})
    }

    fn client(id: &str, connected: bool) -> Value {
        json!({"sessionId": id, "connected": connected})
    }

    fn snapshot(links: Vec<Value>, clients: Vec<Value>) -> Value {
        json!({"pairingLinks": links, "clientSessions": clients, "connectDevices": []})
    }

    #[test]
    fn each_change_becomes_its_event_with_a_rising_revision() {
        let before = snapshot(
            vec![link("a", "x"), link("b", "y")],
            vec![client("s", false)],
        );
        let after = snapshot(
            vec![link("b", "y"), link("c", "z")],
            vec![client("s", true), client("t", false)],
        );
        let mut revision = 1;
        let events = changes_between(&before, &after, &mut revision);
        let kinds: Vec<_> = events
            .iter()
            .map(|e| (e["revision"].as_u64().unwrap(), e["type"].as_str().unwrap()))
            .collect();
        assert_eq!(
            kinds,
            [
                (2, "pairingLinkRemoved"),
                (3, "pairingLinkUpserted"),
                (4, "clientUpserted"),
                (5, "clientUpserted"),
            ]
        );
        assert_eq!(events[0]["payload"], json!({"id": "a"}));
        assert_eq!(events[1]["payload"]["id"], "c");
        assert_eq!(revision, 5);
    }

    #[test]
    fn a_removed_client_names_only_its_session() {
        let before = snapshot(vec![], vec![client("s", true)]);
        let after = snapshot(vec![], vec![]);
        let mut revision = 1;
        let events = changes_between(&before, &after, &mut revision);
        assert_eq!(
            events,
            [event(2, "clientRemoved", json!({"sessionId": "s"}))]
        );
    }

    #[test]
    fn a_device_change_sends_a_whole_snapshot() {
        let before = snapshot(vec![], vec![]);
        let mut after = snapshot(vec![link("a", "x")], vec![]);
        after["connectDevices"] = json!([{"proofKeyThumbprint": "t"}]);
        let mut revision = 4;
        let events = changes_between(&before, &after, &mut revision);
        assert_eq!(events, [event(5, "snapshot", after)]);
    }

    #[test]
    fn nothing_changed_sends_nothing() {
        let same = snapshot(vec![link("a", "x")], vec![client("s", true)]);
        let mut revision = 1;
        assert!(changes_between(&same, &same.clone(), &mut revision).is_empty());
        assert_eq!(revision, 1);
    }
}
