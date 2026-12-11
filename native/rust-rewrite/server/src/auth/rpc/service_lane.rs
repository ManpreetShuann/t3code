//! Routes RPC frames on a `--workspace-services` connection to the service
//! families. Each request runs on its own task, like the original server, so
//! a slow Git command does not hold up a terminal write on the same socket.

mod live_config;

use std::{collections::HashMap, sync::Arc};

use serde_json::{Value, json};
use tokio::{
    sync::{Notify, mpsc},
    task::JoinHandle,
};
use uuid::Uuid;

use super::{chunk, failure, success};
use crate::services::{
    Dispatch, ServiceContext, route,
    server_misc::access::{self, AccessFeed},
    settings::ScratchStore,
};

/// Methods the existing connection code answers on every lane.
fn answered_elsewhere(tag: &str) -> bool {
    matches!(
        tag,
        "server.probe"
            | "server.getConfig"
            | "server.searchAcpRegistry"
            | "subscribeServerConfig"
            | "subscribeServerLifecycle"
    ) || (tag.starts_with("orchestration.")
        && !crate::services::orchestration::owns(tag)
        && !crate::services::orch_engine::owns(tag))
}

pub(super) enum Handled {
    Reply(Value),
    Pending,
    NotMine,
}

struct Active {
    ack: Arc<Notify>,
    task: JoinHandle<()>,
}

pub(super) struct Calls {
    pub(super) configuration: Option<Arc<Value>>,
    ctx: Option<Arc<ServiceContext>>,
    native_keybindings_scratch: Option<Arc<ScratchStore>>,
    access: Option<Arc<dyn AccessFeed>>,
    viewer: String,
    replies_tx: mpsc::UnboundedSender<Value>,
    replies_rx: mpsc::UnboundedReceiver<Value>,
    active: HashMap<String, Active>,
}

impl Calls {
    pub(super) fn new(
        ctx: Option<Arc<ServiceContext>>,
        native_keybindings_scratch: Option<Arc<ScratchStore>>,
    ) -> Self {
        let (replies_tx, replies_rx) = mpsc::unbounded_channel();
        Self {
            ctx,
            native_keybindings_scratch,
            access: None,
            configuration: None,
            viewer: Uuid::new_v4().to_string(),
            replies_tx,
            replies_rx,
            active: HashMap::new(),
        }
    }

    /// The access store `subscribeAuthAccess` reads, when this connection has one.
    pub(super) fn with_access(mut self, access: Option<Arc<dyn AccessFeed>>) -> Self {
        self.access = access;
        self
    }

    pub(super) async fn next_reply(&mut self) -> Option<Value> {
        if self.ctx.is_none() {
            return std::future::pending().await;
        }
        self.replies_rx.recv().await
    }

    pub(super) fn handle(&mut self, text: &str) -> Handled {
        let Some(ctx) = self.ctx.clone() else {
            return Handled::NotMine;
        };
        let Ok(frame) = serde_json::from_str::<Value>(text) else {
            return Handled::NotMine;
        };
        self.active.retain(|_, call| !call.task.is_finished());
        match frame.get("_tag").and_then(Value::as_str) {
            Some("Request") => self.start(ctx, &frame),
            Some("Ack") => match request_key(&frame, "requestId") {
                Some((_, key)) if self.active.contains_key(&key) => {
                    self.active[&key].ack.notify_one();
                    Handled::Pending
                }
                _ => Handled::NotMine,
            },
            Some("Interrupt") => match request_key(&frame, "requestId") {
                Some((id, key)) => match self.active.remove(&key) {
                    Some(call) => {
                        call.task.abort();
                        Handled::Reply(json!({
                            "_tag": "Exit", "requestId": id,
                            "exit": {"_tag": "Failure", "cause": [{"_tag": "Interrupt", "fiberId": null}]},
                        }))
                    }
                    None => Handled::NotMine,
                },
                None => Handled::NotMine,
            },
            _ => Handled::NotMine,
        }
    }

    fn start(&mut self, ctx: Arc<ServiceContext>, frame: &Value) -> Handled {
        let Some(tag) = frame.get("tag").and_then(Value::as_str) else {
            return Handled::NotMine;
        };
        let config = self.configuration.as_ref()
            .filter(|_| matches!(tag, "server.getConfig" | "subscribeServerConfig"))
            .cloned();
        if config.is_none() && answered_elsewhere(tag) {
            return Handled::NotMine;
        }
        let Some((id, key)) = request_key(frame, "id") else {
            return Handled::NotMine;
        };
        if self.active.contains_key(&key) {
            return Handled::NotMine;
        }
        let tag = tag.to_owned();
        let payload = frame.get("payload").cloned().unwrap_or(Value::Null);
        let ack = Arc::new(Notify::new());
        let replies = self.replies_tx.clone();
        let viewer = self.viewer.clone();
        let native_keybindings_scratch = self.native_keybindings_scratch.clone();
        let access = self.access.clone();
        let task = tokio::spawn({
            let ack = ack.clone();
            async move {
                use crate::services::settings::{
                    owns_scratch_keybindings, scratch_keybindings_dispatch,
                };
                let reply = if let Some(base) = config {
                    Some(live_config::dispatch(ctx, base, &tag, &payload).await)
                } else if owns_scratch_keybindings(&tag) {
                    if let Some(store) = native_keybindings_scratch {
                        Some(scratch_keybindings_dispatch(&ctx, &store, &tag, &payload).await)
                    } else {
                        None
                    }
                } else if let (access::TAG, Some(feed)) = (tag.as_str(), access) {
                    Some(access::subscribe(&ctx, feed, &payload))
                } else {
                    route(&ctx, &viewer, &tag, &payload).await
                };
                deliver(&id, &tag, reply, &replies, &ack).await;
            }
        });
        self.active.insert(key, Active { ack, task });
        Handled::Pending
    }
}

impl Drop for Calls {
    fn drop(&mut self) {
        // Dropping each stream's receiver stops its family's background task.
        for call in self.active.values() {
            call.task.abort();
        }
    }
}

async fn deliver(
    id: &Value,
    tag: &str,
    reply: Option<Dispatch>,
    replies: &mpsc::UnboundedSender<Value>,
    ack: &Notify,
) {
    let frame = match reply {
        None => defect(id, &format!("Unsupported RPC method: {tag}")),
        Some(Dispatch::Success(value)) => success(id, value),
        Some(Dispatch::Failure(error)) => match invalid_payload_message(&error) {
            Some(message) => defect(id, &message),
            None => failure(id, error),
        },
        Some(Dispatch::Stream {
            initial,
            mut updates,
        }) => {
            // The client acknowledges each chunk before the next one is sent.
            if !initial.is_empty() {
                if replies.send(chunk(id, initial)).is_err() {
                    return;
                }
                ack.notified().await;
            }
            while let Some(batch) = updates.recv().await {
                if batch.is_empty() {
                    continue;
                }
                if let Some(error) = crate::services::as_stream_failure(&batch) {
                    let _ = replies.send(failure(id, error.clone()));
                    return;
                }
                if replies.send(chunk(id, batch)).is_err() {
                    return;
                }
                ack.notified().await;
            }
            success(id, Value::Null)
        }
    };
    let _ = replies.send(frame);
}

/// The original rejects a payload that fails its schema in the RPC layer, as a
/// defect, before any handler runs. Families report it as a tagged error.
fn invalid_payload_message(error: &Value) -> Option<String> {
    let tag = error.get("_tag").and_then(Value::as_str)?;
    if !tag.ends_with("InvalidPayload") {
        return None;
    }
    Some(
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Invalid RPC payload")
            .to_owned(),
    )
}

fn defect(id: &Value, message: &str) -> Value {
    json!({
        "_tag": "Exit", "requestId": id,
        "exit": {"_tag": "Failure", "cause": [{"_tag": "Die", "defect": message}]},
    })
}

fn request_key(frame: &Value, key: &str) -> Option<(Value, String)> {
    let id = frame
        .get(key)
        .filter(|id| id.is_string() || id.is_i64() || id.is_u64())?;
    Some((id.clone(), id.to_string()))
}
