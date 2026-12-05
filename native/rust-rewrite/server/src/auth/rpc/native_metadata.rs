//! Narrow bridge for the original RPC framing, not full orchestration.

use std::{sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::{failure, rpc_id, success};
use crate::native_project_store::{CompatThreadRename, ProjectStore, StoreError};

const METHOD: &str = "orchestration.dispatchCommand";
const COMMAND: &str = "thread.metadata.update";
const WRITE_LIMIT: usize = 4;

pub(crate) struct Lane {
    store: Arc<ProjectStore>,
    writes: Arc<Semaphore>,
}

#[derive(Deserialize)]
enum RequestKind {
    Request,
}

#[derive(Deserialize)]
enum Method {
    #[serde(rename = "orchestration.dispatchCommand")]
    Dispatch,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictFrame {
    #[serde(rename = "_tag")]
    _kind: RequestKind,
    #[serde(rename = "id")]
    _id: Value,
    #[serde(rename = "tag")]
    _method: Method,
    payload: CompatThreadRename,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    // The original Effect RPC client may send tracing attributes. None
    // provides authority, is recorded, or will be copied into a receipt.
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

impl Lane {
    pub(crate) fn new(store: Arc<ProjectStore>) -> Self {
        Self {
            store,
            writes: Arc::new(Semaphore::new(WRITE_LIMIT)),
        }
    }

    pub(super) async fn handle(&self, raw: &str, expiry: Instant) -> Option<Result<Value, ()>> {
        // Use this untyped view only to route/correlate the response. The
        // mutation is decoded from original bytes via the strict typed frame.
        let frame: Value = serde_json::from_str(raw).ok()?;
        if frame["_tag"] != "Request" || frame["tag"] != METHOD {
            return None;
        }
        Some(self.dispatch(raw, &frame, expiry).await)
    }

    async fn dispatch(&self, raw: &str, frame: &Value, expiry: Instant) -> Result<Value, ()> {
        if frame["payload"]["type"] != COMMAND {
            return Err(());
        }
        let id = rpc_id(frame, "id")?;
        if id.as_str().is_some_and(|value| {
            value.is_empty() || value.len() > 128 || value.chars().any(char::is_control)
        }) {
            return Err(());
        }
        let command = frame["payload"]["commandId"].as_str().ok_or(())?;
        if !canonical_uuid(command) {
            return Err(());
        }
        let Ok(StrictFrame { payload, .. }) = serde_json::from_str::<StrictFrame>(raw) else {
            return Ok(command_error(
                id,
                command,
                "This native preview accepts only a thread title update.",
            ));
        };
        let Ok(permit) = self.writes.clone().try_acquire_owned() else {
            return Ok(command_error(
                id,
                command,
                "The native metadata store is busy.",
            ));
        };
        let store = self.store.clone();
        let result = tokio::task::spawn_blocking(move || {
            // Even if the socket goes away, keep the slot until the atomic
            // mutation finishes. An expired queued task cannot begin writing.
            let _permit = permit;
            if Instant::now() >= expiry {
                return Err(StoreError::Storage);
            }
            payload.dispatch(&store)
        })
        .await;
        Ok(match result {
            Ok(Ok(receipt)) => success(id, json!({"sequence":receipt.sequence})),
            Ok(Err(error)) => command_error(
                id,
                command,
                match error {
                    StoreError::Invalid => "The thread or title is not valid for native metadata.",
                    StoreError::NotFound => "The native project thread was not found.",
                    StoreError::Conflict => {
                        "The native metadata update conflicts with an existing command or thread state."
                    }
                    StoreError::Limit => "The native metadata command limit was reached.",
                    StoreError::Storage => "The native metadata store is unavailable.",
                },
            ),
            Err(_) => command_error(id, command, "The native metadata store is unavailable."),
        })
    }
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::try_parse(value).is_ok_and(|id| {
            id.get_variant() == Variant::RFC4122
                && id.get_version() == Some(Version::Random)
                && id.hyphenated().to_string() == value
        })
}

fn command_error(id: &Value, command: &str, message: &'static str) -> Value {
    // The pinned error requires commandId. Only echo the verified canonical
    // identifier and trusted constant command type/message, never raw input.
    failure(
        id,
        json!({
            "_tag": "OrchestrationV2DispatchCommandError",
            "commandId": command,
            "commandType": COMMAND,
            "message": message,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_exact_original_rpc_shape_before_mutation() {
        let raw = r#"{"_tag":"Request","id":42,"tag":"orchestration.dispatchCommand","traceId":"00000000000000000000000000000000","spanId":"0000000000000000","sampled":true,"headers":[],"payload":{"type":"thread.metadata.update","commandId":"089b3477-88fc-4a46-bb6d-d7b662ab2a3e","threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e","title":"Updated"}}"#;
        assert!(serde_json::from_str::<StrictFrame>(raw).is_ok());
        for altered in [
            raw.replace(
                "\"title\":\"Updated\"",
                "\"title\":\"Updated\",\"title\":\"other\"",
            ),
            raw.replace(
                "\"title\":\"Updated\"",
                "\"title\":\"Updated\",\"branch\":null",
            ),
            raw.replace("\"title\":\"Updated\"", "\"worktreePath\":\"Updated\""),
            raw.replace("\"id\":42", "\"id\":42,\"id\":43"),
            raw.replace("\"sampled\":true", "\"sampled\":\"yes\""),
            raw.replace("thread.metadata.update", "thread.archive"),
        ] {
            assert!(serde_json::from_str::<StrictFrame>(&altered).is_err());
        }
    }
}
