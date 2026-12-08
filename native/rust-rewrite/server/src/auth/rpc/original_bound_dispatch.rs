//! Explicit signed socket for exactly one preissued original message command.
//! This module neither mints authorization nor registers a route.

use std::time::Instant;

use axum::extract::ws::{Message, WebSocket};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout_at;

use super::{failure, success};
use crate::services::orch_engine::{
    bound_acp_actor::BoundAcpOwner,
    command::ServerCommand,
    ids::{CommandId, MessageId, ThreadId},
    ordinary_text_dispatch::{
        MAX_SIGNED_DISPATCH_WIRE_FRAME_BYTES, bind_ordinary_text_dispatch,
        decode_original_message_request,
    },
};

pub(in crate::auth) const MAX_FRAME_BYTES: usize = MAX_SIGNED_DISPATCH_WIRE_FRAME_BYTES;
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;
const MALFORMED: &str = "Unsupported or malformed original dispatch RPC frame";

pub(in crate::auth) struct Lane {
    owner: BoundAcpOwner,
    thread: ThreadId,
    command: CommandId,
}

impl Lane {
    pub(in crate::auth) fn new(owner: BoundAcpOwner, thread: ThreadId, command: CommandId) -> Self {
        Self {
            owner,
            thread,
            command,
        }
    }

    /// A dedicated ticket upgrade supplies expiry and a callback proving the
    /// exact currently live read+operate session. No claims come from frames.
    pub(in crate::auth) async fn serve(
        &self,
        socket: &mut WebSocket,
        expiry: Instant,
        is_live: impl Fn() -> bool,
    ) -> Option<&'static str> {
        let active = || Instant::now() < expiry && is_live();
        timeout_at(expiry.into(), self.run(socket, &active))
            .await
            .ok()
            .flatten()
    }

    async fn run(
        &self,
        socket: &mut WebSocket,
        active: &impl Fn() -> bool,
    ) -> Option<&'static str> {
        while active() {
            let Some(Ok(message)) = socket.recv().await else {
                return None;
            };
            if !active() {
                return None;
            }
            let frame = match message {
                Message::Text(raw) => match decode(raw.as_str()) {
                    Ok(frame) => frame,
                    Err(()) => return Some(MALFORMED),
                },
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => return None,
                Message::Binary(_) => return Some(MALFORMED),
            };
            let reply = match frame {
                Frame::Ping => json!({"_tag":"Pong"}),
                Frame::Dispatch(id, command) => {
                    let submitted = command.command_id().clone();
                    let permitted = exact_command(&command, &self.thread, &self.command);
                    if !active() {
                        return None;
                    }
                    let sequence = if permitted {
                        self.owner.dispatch_original_message(command).await.ok()
                    } else {
                        None
                    };
                    dispatch_reply(&id, &submitted, sequence)
                }
            };
            if !active() {
                return None;
            }
            socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .ok()?;
        }
        None
    }
}

enum Frame {
    Ping,
    Dispatch(Value, ServerCommand),
}

#[derive(Deserialize)]
enum PingKind {
    Ping,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ping {
    #[serde(rename = "_tag")]
    _kind: PingKind,
}

fn decode(raw: &str) -> Result<Frame, ()> {
    if raw.len() > MAX_FRAME_BYTES || !raw.trim_start().starts_with('{') {
        return Err(());
    }
    if serde_json::from_str::<Ping>(raw).is_ok() {
        return Ok(Frame::Ping);
    }
    let (id, command) = decode_original_message_request(raw).map_err(|_| ())?;
    // The rest of the original runtime uses JSON-safe whole-number IDs.
    if id.is_number()
        && !id
            .as_i64()
            .is_some_and(|number| number.unsigned_abs() <= MAX_SEQUENCE)
    {
        return Err(());
    }
    let submitted = command.command_id().as_str();
    if submitted.len() > 128
        || submitted.chars().any(char::is_control)
        || submitted.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}') != submitted
    {
        return Err(());
    }
    Ok(Frame::Dispatch(id, command))
}

fn exact_command(command: &ServerCommand, thread: &ThreadId, expected: &CommandId) -> bool {
    command.command_id() == expected
        && command.thread_id() == thread
        && command.str_field("messageId").is_ok_and(|message| {
            bind_ordinary_text_dispatch(command, thread, &MessageId::new(message)).is_ok()
        })
}

fn dispatch_reply(id: &Value, submitted: &CommandId, sequence: Option<u64>) -> Value {
    match sequence.filter(|sequence| (1..=MAX_SEQUENCE).contains(sequence)) {
        Some(sequence) => success(id, json!({"sequence":sequence})),
        None => failure(
            id,
            json!({
                "_tag":"OrchestrationV2DispatchCommandError",
                "commandId":submitted.as_str(),
                "commandType":"message.dispatch",
                "message":"The original dispatch could not be confirmed.",
            }),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CMD: &str = "90091bde-d616-4bd7-90cc-be6e9fb52599";
    const THREAD: &str = "dbe0b3cd-be6c-4dfb-a438-389e722de8b1";
    fn request() -> String {
        json!({
            "_tag":"Request", "id":"original-send", "tag":"orchestration.dispatchCommand",
            "headers":[], "payload":{
                "type":"message.dispatch", "commandId":CMD, "threadId":THREAD,
                "messageId":"4c83e3cf-9fcc-4d27-8aca-58ba1481d9fe", "createdBy":"user",
                "creationSource":"web", "text":"Exact synthetic prompt.", "attachments":[],
                "dispatchMode":{"type":"start_immediately"},
            },
        })
        .to_string()
    }

    #[test]
    fn accepts_only_exact_original_request_and_ping_with_bounded_framing() {
        let raw = request();
        let Frame::Dispatch(id, command) = decode(&raw).unwrap() else {
            panic!("expected original dispatch");
        };
        assert_eq!(id, "original-send");
        let expected = CommandId::new(CMD);
        assert!(exact_command(&command, &ThreadId::new(THREAD), &expected));
        assert!(!exact_command(&command, &ThreadId::new("other"), &expected));
        assert!(!exact_command(
            &command,
            &ThreadId::new(THREAD),
            &CommandId::new("other")
        ));
        assert!(matches!(decode(r#"{"_tag":"Ping"}"#), Ok(Frame::Ping)));

        for bad in [
            raw.replace(
                r#""id":"original-send""#,
                r#""id":"first","id":"original-send""#,
            ),
            raw.replace(r#""id":"original-send""#, r#""id":9007199254740992"#),
            raw.replace(r#""text":"Exact"#, r#""text":"first","text":"Exact"#),
            raw.replace(
                r#""type":"start_immediately""#,
                r#""type":"defer_start","type":"start_immediately""#,
            ),
            raw.replace(r#""headers":[]"#, r#""headers":[],"token":"unexpected""#),
            raw.replace(r#""attachments":[]"#, r#""attachments":[],"other":null"#),
            raw.replace(
                "orchestration.dispatchCommand",
                "orchestration.getThreadProjection",
            ),
            raw.replace("message.dispatch", "thread.create"),
            format!("{}{raw}", " ".repeat(MAX_FRAME_BYTES)),
            r#"{"_tag":"Ping","extra":true}"#.into(),
            r#"{"_tag":"Ping","_tag":"Ping"}"#.into(),
            r#"{"_tag":"Ack","requestId":"original-send"}"#.into(),
        ] {
            assert!(decode(&bad).is_err());
        }
    }

    #[test]
    fn exact_intake_refuses_other_valid_original_shapes_and_typed_errors_leak_nothing() {
        let expected = CommandId::new(CMD);
        let thread = ThreadId::new(THREAD);
        let raw = request();
        for changed in [
            raw.replace("start_immediately", "queue_after_active"),
            raw.replace("Exact synthetic prompt.", "/logout"),
            raw.replace("Exact synthetic prompt.", "   "),
            raw.replace(r#""attachments":[]"#, r#""attachments":[{}]"#),
        ] {
            let Frame::Dispatch(_, command) = decode(&changed).unwrap() else {
                panic!("expected a well-framed but unsupported command");
            };
            assert!(!exact_command(&command, &thread, &expected));
        }
        let request_id = json!("req");
        let expected_error = json!({
            "_tag":"OrchestrationV2DispatchCommandError",
            "commandId":CMD,"commandType":"message.dispatch",
            "message":"The original dispatch could not be confirmed.",
        });
        for invalid in [None, Some(0), Some(MAX_SEQUENCE + 1)] {
            assert_eq!(
                dispatch_reply(&request_id, &expected, invalid),
                failure(&request_id, expected_error.clone())
            );
        }
        assert_eq!(
            dispatch_reply(&request_id, &expected, Some(17)),
            success(&request_id, json!({"sequence":17}))
        );
    }
}
