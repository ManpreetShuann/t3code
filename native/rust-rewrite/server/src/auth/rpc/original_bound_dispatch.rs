//! Explicit signed socket for exactly one preissued original message command.
//! The same signed scope can read that thread's verified completed projection,
//! and may accept one independently preissued bare Stop when explicitly enabled.
//! This module neither mints authorization nor registers a route.

use std::time::Instant;

use axum::extract::ws::{Message, WebSocket};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout_at;

use super::{failure, success};
use crate::services::orch_engine::{
    bound_acp_actor::BoundAcpOwner,
    bound_acp_original_bounded::BoundAcpOriginalBounded,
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
    stop_command: Option<CommandId>,
}

impl Lane {
    pub(in crate::auth) fn new(owner: BoundAcpOwner, thread: ThreadId, command: CommandId) -> Self {
        Self {
            owner,
            thread,
            command,
            stop_command: None,
        }
    }

    /// Only trusted provisioning can bind a Stop to the exact scope. The
    /// default constructor continues to serve Send and projection only.
    pub(in crate::auth) fn with_stop_command(mut self, stop: CommandId) -> Self {
        if self.command != stop && self.thread.as_str() != stop.as_str() {
            self.stop_command = Some(stop);
        }
        self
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
                Frame::Stop(id, command) => {
                    let submitted = command.command_id().clone();
                    let permitted = exact_stop(&command, &self.thread, self.stop_command.as_ref());
                    if !active() {
                        return None;
                    }
                    let sequence = if permitted {
                        self.owner.stop_original_thread(command).await.ok()
                    } else {
                        None
                    };
                    command_reply(&id, &submitted, sequence, "thread.stop")
                }
                Frame::Projection(id, requested) => {
                    if !active() {
                        return None;
                    }
                    let snapshot = if requested == self.thread {
                        self.owner.original_bounded().await.ok()
                    } else {
                        None
                    };
                    projection_reply(&id, &requested, snapshot)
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
    Stop(Value, ServerCommand),
    Projection(Value, ThreadId),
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

#[derive(Deserialize)]
enum RequestKind {
    Request,
}

#[derive(Deserialize)]
enum ProjectionMethod {
    #[serde(rename = "orchestration.getThreadProjection")]
    GetThreadProjection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectionPayload {
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestFrame<T, M> {
    #[serde(rename = "_tag")]
    _kind: RequestKind,
    #[serde(rename = "tag")]
    _method: M,
    id: Value,
    payload: T,
    #[serde(default, rename = "headers")]
    _headers: Vec<(String, String)>,
    #[serde(rename = "traceId")]
    _trace_id: Option<String>,
    #[serde(rename = "spanId")]
    _span_id: Option<String>,
    #[serde(rename = "sampled")]
    _sampled: Option<bool>,
}

#[derive(Deserialize)]
enum StopMethod {
    #[serde(rename = "orchestration.dispatchCommand")]
    Dispatch,
}

#[derive(Deserialize)]
enum StopKind {
    #[serde(rename = "thread.stop")]
    Stop,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StopPayload {
    #[serde(rename = "type")]
    _kind: StopKind,
    command_id: String,
    thread_id: String,
}

fn valid_scope_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.chars().any(char::is_control)
        && value.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}') == value
}

fn valid_request_id(id: &Value) -> bool {
    id.as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
    }) || id
        .as_i64()
        .is_some_and(|number| number.unsigned_abs() <= MAX_SEQUENCE)
}

fn decode(raw: &str) -> Result<Frame, ()> {
    if raw.len() > MAX_FRAME_BYTES || !raw.trim_start().starts_with('{') {
        return Err(());
    }
    if serde_json::from_str::<Ping>(raw).is_ok() {
        return Ok(Frame::Ping);
    }
    if let Ok(frame) =
        serde_json::from_str::<RequestFrame<ProjectionPayload, ProjectionMethod>>(raw)
    {
        let thread = frame.payload.thread_id;
        if !valid_request_id(&frame.id) || !valid_scope_id(&thread) {
            return Err(());
        }
        return Ok(Frame::Projection(frame.id, ThreadId::new(thread)));
    }
    if let Ok(frame) = serde_json::from_str::<RequestFrame<StopPayload, StopMethod>>(raw) {
        let input = frame.payload;
        if !valid_request_id(&frame.id)
            || !valid_scope_id(&input.command_id)
            || !valid_scope_id(&input.thread_id)
            || input.command_id == input.thread_id
        {
            return Err(());
        }
        let command = ServerCommand::decode_client(&json!({
            "type":"thread.stop", "commandId":input.command_id, "threadId":input.thread_id,
        }))
        .map_err(|_| ())?;
        return Ok(Frame::Stop(frame.id, command));
    }
    let (id, command) = decode_original_message_request(raw).map_err(|_| ())?;
    if !valid_request_id(&id) {
        return Err(());
    }
    if !valid_scope_id(command.command_id().as_str()) {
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

fn exact_stop(command: &ServerCommand, thread: &ThreadId, expected: Option<&CommandId>) -> bool {
    command.type_tag() == "thread.stop"
        && expected == Some(command.command_id())
        && command.thread_id() == thread
}

fn dispatch_reply(id: &Value, submitted: &CommandId, sequence: Option<u64>) -> Value {
    command_reply(id, submitted, sequence, "message.dispatch")
}

fn command_reply(
    id: &Value,
    submitted: &CommandId,
    sequence: Option<u64>,
    kind: &'static str,
) -> Value {
    match sequence.filter(|sequence| (1..=MAX_SEQUENCE).contains(sequence)) {
        Some(sequence) => success(id, json!({"sequence":sequence})),
        None => failure(
            id,
            json!({
                "_tag":"OrchestrationV2DispatchCommandError",
                "commandId":submitted.as_str(),
                "commandType":kind,
                "message":if kind == "thread.stop" {
                    "The original Stop could not be confirmed."
                } else {
                    "The original dispatch could not be confirmed."
                },
            }),
        ),
    }
}

fn projection_reply(
    id: &Value,
    thread: &ThreadId,
    snapshot: Option<BoundAcpOriginalBounded>,
) -> Value {
    if let Some(BoundAcpOriginalBounded::Completed(mut snapshot)) = snapshot
        && let Some(projection) = snapshot.get_mut("projection")
        && projection["thread"]["id"].as_str() == Some(thread.as_str())
    {
        // Pinned getThreadProjection returns the bounded projection itself,
        // not snapshotSequence, historyCursor, or a stream envelope.
        return success(id, projection.take());
    }
    failure(
        id,
        json!({
            "_tag":"OrchestrationV2GetThreadProjectionError",
            "threadId":thread.as_str(),
            "message":"The original thread projection is unavailable.",
        }),
    )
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
    fn stop_is_bare_and_correlates_only_the_preissued_command_and_thread() {
        let raw = json!({"_tag":"Request","id":"stop-1","tag":"orchestration.dispatchCommand",
            "payload":{"type":"thread.stop","commandId":CMD,"threadId":THREAD}})
        .to_string();
        let Frame::Stop(id, command) = decode(&raw).unwrap() else {
            panic!("expected the bare Stop RPC");
        };
        let thread = ThreadId::new(THREAD);
        let expected = CommandId::new(CMD);
        assert!(exact_stop(&command, &thread, Some(&expected)));
        assert!(!exact_stop(&command, &thread, None));
        assert!(!exact_stop(
            &command,
            &thread,
            Some(&CommandId::new("unissued"))
        ));
        assert!(!exact_stop(
            &command,
            &ThreadId::new("foreign"),
            Some(&expected)
        ));
        assert_eq!(
            command_reply(&id, &expected, Some(19), "thread.stop"),
            success(&id, json!({"sequence":19}))
        );
        let error = command_reply(&id, &expected, None, "thread.stop");
        let payload = &error["exit"]["cause"][0]["error"];
        assert_eq!(payload["_tag"], "OrchestrationV2DispatchCommandError");
        assert_eq!(payload["commandType"], "thread.stop");
        assert_eq!(payload["commandId"], CMD);
        for extra in [
            r#""reason":"not admitted","#,
            r#""stopDelegatedTasks":false,"#,
            r#""expectedTurnId":null,"#,
            r#""commandId":"duplicate","#,
            r#""type":"thread.stop","#,
        ] {
            assert!(
                decode(&raw.replace(r#""threadId":"#, &format!("{extra}\"threadId\":"))).is_err()
            );
        }
        for bad in [
            raw.replace(THREAD, CMD),
            raw.replace(THREAD, " space"),
            raw.replace("thread.stop", "run.interrupt"),
            raw.replace(r#""id":"stop-1""#, r#""id":"first","id":"stop-1""#),
            raw.replace(r#""id":"stop-1""#, r#""id":9007199254740992"#),
        ] {
            assert!(decode(&bad).is_err());
        }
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
    fn completed_thread_projection_uses_only_the_exact_pinned_unary_payload() {
        let req = json!({"_tag":"Request","id":"opened",
            "tag":"orchestration.getThreadProjection","headers":[],
            "payload":{"threadId":THREAD}
        });
        let raw = req.to_string();
        let Frame::Projection(id, thread) = decode(&raw).unwrap() else {
            panic!("expected original projection");
        };
        assert_eq!(thread.as_str(), THREAD);
        for bad in [
            raw.replace(r#""threadId":"#, r#""afterSequence":1,"threadId":"#),
            raw.replace(r#""threadId":"#, r#""threadId":"another","threadId":"#),
            raw.replace("getThreadProjection", "subscribeThread"),
            raw.replace(r#""id":"opened""#, r#""id":9007199254740992"#),
        ] {
            assert!(decode(&bad).is_err());
        }
        let projection = json!({"thread":{"id":THREAD}});
        let snapshot = || {
            BoundAcpOriginalBounded::Completed(Box::new(json!({
                "snapshotSequence":17,"historyCursor":null,"projection":projection
            })))
        };
        assert_eq!(
            projection_reply(&id, &thread, Some(snapshot())),
            success(&id, projection.clone())
        );
        let unavailable = json!({"_tag":"OrchestrationV2GetThreadProjectionError",
            "threadId":THREAD, "message":"The original thread projection is unavailable."});
        for state in [
            None,
            Some(BoundAcpOriginalBounded::Absent),
            Some(BoundAcpOriginalBounded::Pending),
            Some(BoundAcpOriginalBounded::Interrupted),
        ] {
            assert_eq!(
                projection_reply(&id, &thread, state),
                failure(&id, unavailable.clone())
            );
        }
        let mut foreign = unavailable;
        foreign["threadId"] = json!("other");
        assert_eq!(
            projection_reply(&id, &ThreadId::new("other"), Some(snapshot())),
            failure(&id, foreign)
        );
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
