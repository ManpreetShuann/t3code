//! Narrow bridge for the original RPC framing, not full orchestration.

use std::{sync::Arc, time::Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::{Uuid, Variant, Version};

use super::{failure, rpc_id, success};
use crate::native_project_store::{
    CompatThreadArchive, CompatThreadRename, ProjectStore, Receipt, StoreError, ThreadPinCommand,
};

const METHOD: &str = "orchestration.dispatchCommand";
const TITLE: &str = "thread.metadata.update";
const ARCHIVE: &str = "thread.archive";
const UNARCHIVE: &str = "thread.unarchive";
const PIN: &str = "thread.pin";
const UNPIN: &str = "thread.unpin";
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
struct StrictFrame<T> {
    #[serde(rename = "_tag")]
    _kind: RequestKind,
    #[serde(rename = "id")]
    _id: Value,
    #[serde(rename = "tag")]
    _method: Method,
    payload: T,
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
}

pub(super) struct ConnectionLane {
    lane: Arc<Lane>,
    expiry: Instant,
    title: bool,
    archive: bool,
    pin: bool,
}

enum Mutation {
    Rename(CompatThreadRename),
    Archive(CompatThreadArchive),
    Pin(ThreadPinCommand),
}

impl Mutation {
    fn dispatch(self, store: &ProjectStore) -> Result<Receipt, StoreError> {
        match self {
            Self::Rename(command) => command.dispatch(store),
            Self::Archive(command) => command.dispatch(store),
            Self::Pin(command) => store.dispatch_thread_pin(command),
        }
    }
}

impl ConnectionLane {
    pub(super) fn new(
        lane: Arc<Lane>,
        expiry: Instant,
        title: bool,
        archive: bool,
        pin: bool,
    ) -> Self {
        Self {
            lane,
            expiry,
            title,
            archive,
            pin,
        }
    }

    pub(super) async fn handle(&self, raw: &str) -> Option<Result<Value, ()>> {
        // Use this untyped view only to route/correlate the response. The
        // mutation is decoded from original bytes via the strict typed frame.
        let frame: Value = serde_json::from_str(raw).ok()?;
        if frame["_tag"] != "Request" || frame["tag"] != METHOD {
            return None;
        }
        Some(self.dispatch(raw, &frame).await)
    }

    async fn dispatch(&self, raw: &str, frame: &Value) -> Result<Value, ()> {
        let command_type = match frame["payload"]["type"].as_str() {
            Some(TITLE) if self.title => TITLE,
            Some(ARCHIVE) if self.archive => ARCHIVE,
            Some(UNARCHIVE) if self.archive => UNARCHIVE,
            Some(PIN) if self.pin => PIN,
            Some(UNPIN) if self.pin => UNPIN,
            _ => return Err(()),
        };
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
        let (payload, invalid_shape) = match command_type {
            TITLE => (
                serde_json::from_str::<StrictFrame<CompatThreadRename>>(raw)
                    .map(|frame| Mutation::Rename(frame.payload)),
                "This native preview accepts only a thread title update.",
            ),
            ARCHIVE | UNARCHIVE => (
                serde_json::from_str::<StrictFrame<CompatThreadArchive>>(raw)
                    .map(|frame| Mutation::Archive(frame.payload)),
                "This native preview accepts only thread archive or unarchive metadata.",
            ),
            PIN | UNPIN => (
                serde_json::from_str::<StrictFrame<ThreadPinCommand>>(raw)
                    .map(|frame| Mutation::Pin(frame.payload)),
                "This native preview accepts only thread pin or unpin metadata.",
            ),
            _ => return Err(()),
        };
        let Ok(payload) = payload else {
            return Ok(command_error(id, command, command_type, invalid_shape));
        };
        let Ok(permit) = self.lane.writes.clone().try_acquire_owned() else {
            return Ok(command_error(
                id,
                command,
                command_type,
                "The native metadata store is busy.",
            ));
        };
        let store = self.lane.store.clone();
        let expiry = self.expiry;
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
                command_type,
                match error {
                    StoreError::Invalid if command_type == TITLE => {
                        "The thread or title is not valid for native metadata."
                    }
                    StoreError::Invalid => "The thread is not valid for native metadata.",
                    StoreError::NotFound => "The native project thread was not found.",
                    StoreError::Conflict => {
                        "The native metadata update conflicts with an existing command or thread state."
                    }
                    StoreError::Limit => "The native metadata command limit was reached.",
                    StoreError::Storage => "The native metadata store is unavailable.",
                },
            ),
            Err(_) => command_error(
                id,
                command,
                command_type,
                "The native metadata store is unavailable.",
            ),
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

fn command_error(
    id: &Value,
    command: &str,
    command_type: &'static str,
    message: &'static str,
) -> Value {
    // The pinned error requires commandId. Only echo the verified canonical
    // identifier and trusted constant command type/message, never raw input.
    failure(
        id,
        json!({
            "_tag": "OrchestrationV2DispatchCommandError",
            "commandId": command,
            "commandType": command_type,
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
        assert!(serde_json::from_str::<StrictFrame<CompatThreadRename>>(raw).is_ok());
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
            assert!(serde_json::from_str::<StrictFrame<CompatThreadRename>>(&altered).is_err());
        }
    }
    #[test]
    fn checks_raw_archive_or_unarchive_without_title_or_extra_fields() {
        for command in [ARCHIVE, UNARCHIVE] {
            let raw = format!(
                r#"{{"_tag":"Request","id":"archive","tag":"orchestration.dispatchCommand","headers":[],"payload":{{"type":"{command}","commandId":"089b3477-88fc-4a46-bb6d-d7b662ab2a3e","threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e"}}}}"#
            );
            assert!(serde_json::from_str::<StrictFrame<CompatThreadArchive>>(&raw).is_ok());
            assert!(serde_json::from_str::<StrictFrame<CompatThreadRename>>(&raw).is_err());
            for invalid in [
                raw.replace(r#""type":"#, r#""title":null,"type":"#),
                raw.replace(r#""type":"#, r#""branch":null,"type":"#),
                raw.replace(r#""type":"#, r#""threadId":"duplicate","type":"#),
                raw.replace(r#""id":"archive""#, r#""id":"dup","id":"archive""#),
            ] {
                assert!(
                    serde_json::from_str::<StrictFrame<CompatThreadArchive>>(&invalid).is_err()
                );
            }
        }
    }

    #[test]
    fn pin_rpc_frames_accept_only_the_explicit_pin_or_unpin_shape() {
        let raw = r#"{"_tag":"Request","id":"pin","tag":"orchestration.dispatchCommand","headers":[],"payload":{"type":"thread.pin","commandId":"089b3477-88fc-4a46-bb6d-d7b662ab2a3e","threadId":"8af174af-8f7f-42fa-9fe7-fd369a565b1e","orderKey":"010"}}"#;
        assert!(serde_json::from_str::<StrictFrame<ThreadPinCommand>>(raw).is_ok());
        let minimal = raw.replace(r#","orderKey":"010""#, "");
        let unpin = minimal.replace(PIN, UNPIN);
        for valid in [&minimal, &unpin] {
            assert!(serde_json::from_str::<StrictFrame<ThreadPinCommand>>(valid).is_ok());
        }
        for invalid in [
            raw.replace(PIN, UNPIN),
            raw.replace(PIN, "thread.pin.reorder"),
            raw.replace(r#""010""#, "null"),
            raw.replace(r#""010""#, r#""010","orderKey":"020""#),
            raw.replace(r#""id":"pin""#, r#""id":"pin","id":"duplicate""#),
            unpin.replace(r#""type":"#, r#""branch":null,"type":"#),
        ] {
            assert!(serde_json::from_str::<StrictFrame<ThreadPinCommand>>(&invalid).is_err());
        }
    }
}
