//! The Effect RPC wire frames the `--workspace-services` socket speaks.
//!
//! The server side is `server/src/auth/rpc.rs` (`chunk`, `failure`, `success`)
//! and `server/src/auth/rpc/service_lane.rs` (`Interrupt`, `Die`). The original
//! client is `tools/smoke_workspace_services.mjs`. Keeping the encoding here,
//! apart from the socket, lets these tests run without a server.

use serde_json::{Value, json};

/// Why a call did not return a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RpcError {
    /// The socket, the sign-in or the ticket failed. Never a reply from a method.
    Transport(String),
    /// `Exit.Failure` with a `Fail` cause: the method's own typed error JSON.
    Failed(Value),
    /// `Exit.Failure` with a `Die` cause: a defect, such as an unported method.
    Died(String),
    /// `Exit.Failure` with an `Interrupt` cause, usually this client's own.
    Interrupted,
    /// The socket ended before this call got its `Exit`.
    Closed,
    /// The server refused the credential: a wrong or spent pairing code, or a
    /// session that was revoked or expired. Pairing again is the only fix.
    Unauthorized(String),
}

impl RpcError {
    /// The typed error's `_tag`, for a caller that branches on the original's error union.
    pub(crate) fn tag(&self) -> Option<&str> {
        match self {
            Self::Failed(error) => error.get("_tag").and_then(Value::as_str),
            _ => None,
        }
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::Transport(reason) => reason.clone(),
            Self::Failed(error) => error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| self.tag().map(str::to_owned))
                .unwrap_or_else(|| error.to_string()),
            Self::Died(defect) => defect.clone(),
            Self::Interrupted => "The request was interrupted.".into(),
            Self::Closed => "The connection closed before the reply arrived.".into(),
            Self::Unauthorized(reason) => {
                format!("The server refused this session ({reason}).")
            }
        }
    }
}

pub(crate) fn request(id: u64, tag: &str, payload: &Value) -> String {
    json!({"_tag": "Request", "id": id.to_string(), "tag": tag, "payload": payload, "headers": []})
        .to_string()
}

pub(crate) fn ack(id: u64) -> String {
    json!({"_tag": "Ack", "requestId": id.to_string()}).to_string()
}

pub(crate) fn interrupt(id: u64) -> String {
    json!({"_tag": "Interrupt", "requestId": id.to_string()}).to_string()
}

/// A frame the server sent, already matched to the call that asked for it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Incoming {
    Chunk {
        id: u64,
        values: Vec<Value>,
    },
    Success {
        id: u64,
        value: Value,
    },
    Failure {
        id: u64,
        error: RpcError,
    },
    /// A frame for another lane on this socket, or one this client does not read.
    Ignored,
}

fn request_id(frame: &Value, key: &str) -> Option<u64> {
    let id = frame.get(key)?;
    match id {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}

fn cause(exit: &Value) -> RpcError {
    let causes = exit.get("cause").and_then(Value::as_array);
    let first = causes
        .into_iter()
        .flatten()
        .find(|entry| entry.get("_tag").and_then(Value::as_str).is_some());
    match first.and_then(|entry| entry.get("_tag").and_then(Value::as_str)) {
        Some("Fail") => RpcError::Failed(
            first
                .and_then(|entry| entry.get("error"))
                .cloned()
                .unwrap_or(Value::Null),
        ),
        Some("Die") => RpcError::Died(
            first
                .and_then(|entry| entry.get("defect"))
                .and_then(Value::as_str)
                .unwrap_or("The server reported a defect.")
                .to_owned(),
        ),
        Some("Interrupt") => RpcError::Interrupted,
        _ => RpcError::Transport("The server sent a failure with no cause.".into()),
    }
}

pub(crate) fn incoming(text: &str) -> Incoming {
    let Ok(frame) = serde_json::from_str::<Value>(text) else {
        return Incoming::Ignored;
    };
    match frame.get("_tag").and_then(Value::as_str) {
        Some("Chunk") => match request_id(&frame, "requestId") {
            Some(id) => Incoming::Chunk {
                id,
                values: frame
                    .get("values")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            },
            None => Incoming::Ignored,
        },
        Some("Exit") => {
            let Some(id) = request_id(&frame, "requestId") else {
                return Incoming::Ignored;
            };
            let exit = frame.get("exit").unwrap_or(&Value::Null);
            match exit.get("_tag").and_then(Value::as_str) {
                Some("Success") => Incoming::Success {
                    id,
                    value: exit.get("value").cloned().unwrap_or(Value::Null),
                },
                Some("Failure") => Incoming::Failure {
                    id,
                    error: cause(exit),
                },
                _ => Incoming::Ignored,
            }
        }
        _ => Incoming::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_carries_the_tag_payload_and_a_string_id() {
        let frame: Value =
            serde_json::from_str(&request(7, "server.getSettings", &json!({"a": 1}))).unwrap();
        assert_eq!(frame["_tag"], "Request");
        assert_eq!(frame["id"], "7");
        assert_eq!(frame["tag"], "server.getSettings");
        assert_eq!(frame["payload"], json!({"a": 1}));
        assert_eq!(frame["headers"], json!([]));
    }

    #[test]
    fn an_ack_and_an_interrupt_name_the_request_they_answer() {
        assert_eq!(
            serde_json::from_str::<Value>(&ack(3)).unwrap(),
            json!({"_tag": "Ack", "requestId": "3"})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&interrupt(3)).unwrap(),
            json!({"_tag": "Interrupt", "requestId": "3"})
        );
    }

    #[test]
    fn each_exit_cause_decodes_to_its_own_error() {
        let failure = |cause: Value| {
            incoming(
                &json!({"_tag": "Exit", "requestId": "2", "exit": {"_tag": "Failure", "cause": [cause]}})
                    .to_string(),
            )
        };
        assert_eq!(
            failure(json!({"_tag": "Fail", "error": {"_tag": "GitError", "message": "no repo"}})),
            Incoming::Failure {
                id: 2,
                error: RpcError::Failed(json!({"_tag": "GitError", "message": "no repo"})),
            }
        );
        assert_eq!(
            failure(json!({"_tag": "Die", "defect": "Unsupported RPC method: x"})),
            Incoming::Failure {
                id: 2,
                error: RpcError::Died("Unsupported RPC method: x".into()),
            }
        );
        assert_eq!(
            failure(json!({"_tag": "Interrupt", "fiberId": null})),
            Incoming::Failure {
                id: 2,
                error: RpcError::Interrupted,
            }
        );
    }

    #[test]
    fn a_typed_failure_keeps_its_tag_and_message_for_the_caller() {
        let error = RpcError::Failed(json!({"_tag": "GitError", "message": "no repo"}));
        assert_eq!(error.tag(), Some("GitError"));
        assert_eq!(error.message(), "no repo");
        assert_eq!(RpcError::Interrupted.tag(), None);
    }

    #[test]
    fn success_and_chunk_frames_carry_their_values() {
        assert_eq!(
            incoming(&json!({"_tag": "Exit", "requestId": 5, "exit": {"_tag": "Success", "value": {"ok": true}}}).to_string()),
            Incoming::Success { id: 5, value: json!({"ok": true}) }
        );
        assert_eq!(
            incoming(&json!({"_tag": "Chunk", "requestId": "5", "values": [1, 2]}).to_string()),
            Incoming::Chunk {
                id: 5,
                values: vec![json!(1), json!(2)]
            }
        );
    }

    #[test]
    fn frames_this_client_does_not_read_are_ignored_rather_than_failing_a_call() {
        for text in [
            "not json",
            r#"{"_tag":"Pong"}"#,
            r#"{"_tag":"Chunk","values":[]}"#,
            r#"{"_tag":"Exit","requestId":"1","exit":{"_tag":"Pending"}}"#,
        ] {
            assert_eq!(incoming(text), Incoming::Ignored, "{text}");
        }
    }
}
