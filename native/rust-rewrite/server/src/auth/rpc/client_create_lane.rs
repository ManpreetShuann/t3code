//! Opt-in original thread.create over an already authorized signed socket.
//! No ticket issuance, cookie parsing, network setup, Send, or provider boot.

use std::time::Instant;

use axum::extract::ws::{Message, WebSocket};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout_at;

use super::{chunk, dormant_shell, failure, success};
use crate::services::orch_engine::{
    client_thread_create_intake::{ClientThreadCreateIntake, ClientThreadCreateScope},
    command::ServerCommand,
};

const MAX_FRAME: usize = 4 * 1024;
const MAX_SNAPSHOT: usize = 128 * 1024;
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;

pub(in crate::auth) struct Lane {
    intake: ClientThreadCreateIntake,
}

impl Lane {
    pub(in crate::auth) fn new(intake: ClientThreadCreateIntake) -> Self {
        Self { intake }
    }

    pub(in crate::auth) fn scope(&self) -> &ClientThreadCreateScope {
        self.intake.scope()
    }

    /// Called only after validating the original HTTP protocol and session.
    /// This is the actual HTTP shell shape, including its identity digest.
    pub(in crate::auth) async fn snapshot(
        &self,
        expiry: Instant,
        is_live: impl Fn() -> bool,
    ) -> Option<Value> {
        self.read_snapshot(expiry, &is_live).await
    }

    async fn read_snapshot(&self, expiry: Instant, is_live: &impl Fn() -> bool) -> Option<Value> {
        if !active(expiry, is_live) {
            return None;
        }
        let snapshot = self.intake.snapshot(expiry).await.ok()?;
        if !active(expiry, is_live) {
            return None;
        }
        let scope = self.scope();
        let projects = snapshot["projects"].as_array()?;
        let threads = snapshot["threads"].as_array()?;
        if !(matches!(projects.as_slice(), [project] if project["id"] == scope.project.as_str())
            && (threads.is_empty()
                || matches!(threads.as_slice(), [thread] if thread["id"] == scope.thread.as_str()
                    && thread["projectId"] == scope.project.as_str()))
            && snapshot["archivedThreads"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && valid_sequence(snapshot["snapshotSequence"].as_u64()?)
            && serde_json::to_vec(&snapshot).ok()?.len() <= MAX_SNAPSHOT)
        {
            return None;
        }
        Some(snapshot)
    }

    /// The caller proves exact currently live signed read+operate scope,
    /// both before the upgrade and each time this callback is consulted.
    pub(in crate::auth) async fn serve(
        &self,
        socket: &mut WebSocket,
        expiry: Instant,
        is_live: impl Fn() -> bool,
    ) -> Option<&'static str> {
        timeout_at(expiry.into(), self.run(socket, expiry, &is_live))
            .await
            .ok()
            .flatten()
    }

    async fn run(
        &self,
        socket: &mut WebSocket,
        expiry: Instant,
        is_live: &impl Fn() -> bool,
    ) -> Option<&'static str> {
        let mut pending: Option<Value> = None;
        while active(expiry, is_live) {
            let Some(Ok(message)) = socket.recv().await else {
                return None;
            };
            if !active(expiry, is_live) {
                return None;
            }
            let frame = match message {
                Message::Text(raw) => match decode(raw.as_str()) {
                    Some(frame) => frame,
                    None => return Some("Unsupported or malformed client thread-create frame"),
                },
                Message::Ping(_) | Message::Pong(_) => continue,
                Message::Close(_) => return None,
                Message::Binary(_) => return Some("Expected a JSON RPC text frame"),
            };
            let reply = match frame {
                Frame::Ping => json!({"_tag":"Pong"}),
                Frame::Create(id, command) => {
                    if pending.as_ref() == Some(&id) {
                        return Some("RPC request ID is already active");
                    }
                    self.admit(&id, command, expiry, is_live).await?
                }
                Frame::Snapshot(id, marker) => {
                    if pending.as_ref() == Some(&id) {
                        return Some("RPC request ID is already active");
                    }
                    let snapshot = if pending.is_none() {
                        self.read_snapshot(expiry, is_live).await
                    } else {
                        None
                    };
                    match snapshot.and_then(|snapshot| snapshot_chunk(&id, snapshot, marker)) {
                        Some(reply) => {
                            pending = Some(id);
                            reply
                        }
                        None => snapshot_error(&id),
                    }
                }
                Frame::Ack(id) if pending.as_ref() == Some(&id) => {
                    pending = None;
                    // This lane is one-shot. Do not pretend to supply live
                    // shell deltas on a ledger potentially handed off.
                    success(&id, Value::Null)
                }
                Frame::Interrupt(id) if pending.as_ref() == Some(&id) => {
                    pending = None;
                    json!({"_tag":"Exit","requestId":id,
                        "exit":{"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":null}]}})
                }
                Frame::Ack(_) | Frame::Interrupt(_) => continue,
            };
            if !active(expiry, is_live) {
                return None;
            }
            socket
                .send(Message::Text(reply.to_string().into()))
                .await
                .ok()?;
        }
        None
    }

    async fn admit(
        &self,
        id: &Value,
        command: ServerCommand,
        expiry: Instant,
        is_live: &impl Fn() -> bool,
    ) -> Option<Value> {
        if !active(expiry, is_live) {
            return None;
        }
        let command_id = command.command_id().clone();
        let scope = self.scope();
        let sequence = if command_id == scope.command
            && command.thread_id() == &scope.thread
            && command.field("projectId").and_then(Value::as_str) == Some(scope.project.as_str())
        {
            self.intake.admit(command, expiry).await.ok()
        } else {
            None
        };
        if !active(expiry, is_live) {
            return None;
        }
        Some(
            match sequence.filter(|sequence| valid_sequence(*sequence)) {
                Some(value) => success(id, json!({"sequence":value})),
                None => failure(
                    id,
                    json!({
                        "_tag":"OrchestrationV2DispatchCommandError",
                        "commandId":command_id.as_str(),
                        "commandType":"thread.create",
                        "message":"The thread could not be created in this disposable project.",
                    }),
                ),
            },
        )
    }
}

fn active(expiry: Instant, is_live: &impl Fn() -> bool) -> bool {
    Instant::now() < expiry && is_live()
}

fn snapshot_chunk(id: &Value, mut snapshot: Value, marker: bool) -> Option<Value> {
    // projectIdentities belongs only on the HTTP schema.
    snapshot.as_object_mut()?.remove("projectIdentities");
    let mut items = vec![json!({"kind":"snapshot","snapshot":snapshot})];
    if marker {
        items.push(json!({"kind":"synchronized"}));
    }
    let response = chunk(id, items);
    (serde_json::to_vec(&response).ok()?.len() <= MAX_SNAPSHOT).then_some(response)
}

fn snapshot_error(id: &Value) -> Value {
    failure(
        id,
        json!({
            "_tag":"OrchestrationV2GetShellSnapshotError",
            "message":"The disposable client-create catalog snapshot is unavailable.",
        }),
    )
}

enum Frame {
    Ping,
    Create(Value, ServerCommand),
    Snapshot(Value, bool),
    Ack(Value),
    Interrupt(Value),
}

#[derive(Deserialize)]
#[serde(tag = "_tag", deny_unknown_fields)]
enum Control {
    Ping,
    Ack {
        #[serde(rename = "requestId")]
        id: Value,
    },
    Interrupt {
        #[serde(rename = "requestId")]
        id: Value,
        #[serde(default)]
        interruptors: Vec<()>,
    },
}

#[derive(Deserialize)]
enum RequestTag {
    Request,
}

#[derive(Deserialize)]
enum ShellMethod {
    #[serde(rename = "orchestration.subscribeShell")]
    Subscribe,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShellRequest {
    #[serde(rename = "_tag")]
    _kind: RequestTag,
    id: Value,
    #[serde(rename = "tag")]
    _method: ShellMethod,
    payload: ShellPayload,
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ShellPayload {
    #[serde(default)]
    request_completion_marker: bool,
}

fn valid_id(id: &Value) -> bool {
    id.as_str().is_some_and(|text| {
        !text.is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
    }) || id
        .as_i64()
        .is_some_and(|number| number.unsigned_abs() <= MAX_SEQUENCE)
}

fn valid_sequence(sequence: u64) -> bool {
    (1..=MAX_SEQUENCE).contains(&sequence)
}

fn decode(raw: &str) -> Option<Frame> {
    if raw.len() > MAX_FRAME || !raw.trim_start().starts_with('{') {
        return None;
    }
    if let Ok(control) = serde_json::from_str::<Control>(raw) {
        return match control {
            Control::Ping => Some(Frame::Ping),
            Control::Ack { id } if valid_id(&id) => Some(Frame::Ack(id)),
            Control::Interrupt { id, interruptors } if valid_id(&id) && interruptors.is_empty() => {
                Some(Frame::Interrupt(id))
            }
            _ => None,
        };
    }
    if let Ok(shell) = serde_json::from_str::<ShellRequest>(raw) {
        return valid_id(&shell.id).then_some(Frame::Snapshot(
            shell.id,
            shell.payload.request_completion_marker,
        ));
    }
    let (id, command) = dormant_shell::decode_client_create(raw).ok()?;
    Some(Frame::Create(id, command))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn create(scope: &ClientThreadCreateScope) -> Value {
        json!({
            "_tag":"Request","id":3,"tag":"orchestration.dispatchCommand","headers":[],
            "payload":{"type":"thread.create","commandId":scope.command,"projectId":scope.project,
                "threadId":scope.thread,"title":"Client-created","createdBy":"user",
                "creationSource":"web","runtimeMode":"approval-required",
                "interactionMode":"default","branch":null,"worktreePath":null,
                "modelSelection":{"instanceId":scope.instance,"model":scope.model}}
        })
    }

    #[test]
    fn client_create_wire_refuses_send_launch_duplicate_fields_and_snapshot_resume() {
        let (intake, _actor) = ClientThreadCreateIntake::new().unwrap();
        let good = create(intake.scope());
        let wire = good.to_string();
        assert!(matches!(decode(&wire), Some(Frame::Create(id, _)) if id == 3));
        assert!(decode(&wire.replacen("\"id\":3", "\"id\":3,\"id\":4", 1)).is_none());
        assert!(
            decode(&wire.replacen("\"branch\":null", "\"branch\":null,\"branch\":null", 1))
                .is_none()
        );
        for kind in [
            "message.dispatch",
            "thread.launch",
            "launchThread",
            "thread.metadata.update",
        ] {
            let mut foreign = good.clone();
            foreign["payload"]["type"] = json!(kind);
            assert!(decode(&foreign.to_string()).is_none());
        }
        assert!(decode(r#"{"_tag":"Request","tag":"orchestration.subscribeShell","id":5,"payload":{"afterSequence":1}}"#).is_none());
        assert!(matches!(
            decode(r#"{"_tag":"Request","tag":"orchestration.subscribeShell","id":5,"payload":{"requestCompletionMarker":true}}"#),
            Some(Frame::Snapshot(id, true)) if id == 5
        ));
    }

    #[tokio::test]
    async fn client_create_lane_observes_exact_snapshot_and_original_receipts() {
        let (intake, actor) = ClientThreadCreateIntake::new().unwrap();
        let lane = Lane::new(intake);
        tokio::join!(actor.run(), async move {
            let expiry = Instant::now() + Duration::from_secs(2);
            assert!(lane.snapshot(expiry, || false).await.is_none());
            let before = lane.snapshot(expiry, || true).await.unwrap();
            assert_eq!(before["threads"], json!([]));
            let wire = create(lane.scope()).to_string();
            let request = || match decode(&wire).unwrap() {
                Frame::Create(id, command) => (id, command),
                _ => panic!("required original Create"),
            };
            let (id, command) = request();
            assert!(lane.admit(&id, command, expiry, &|| false).await.is_none());
            assert_eq!(lane.snapshot(expiry, || true).await.unwrap(), before);
            let (id, command) = request();
            let accepted = lane.admit(&id, command, expiry, &|| true).await.unwrap();
            let (id, command) = request();
            assert_eq!(
                accepted,
                lane.admit(&id, command, expiry, &|| true).await.unwrap()
            );
            let snapshot = lane.snapshot(expiry, || true).await.unwrap();
            assert_eq!(snapshot["threads"][0]["id"], lane.scope().thread.as_str());
            assert_eq!(
                snapshot["snapshotSequence"],
                accepted["exit"]["value"]["sequence"]
            );
            let frame = snapshot_chunk(&id, snapshot, true).unwrap();
            assert_eq!(frame["values"][0]["kind"], "snapshot");
            assert!(
                frame["values"][0]["snapshot"]
                    .get("projectIdentities")
                    .is_none()
            );
            assert_eq!(frame["values"][1]["kind"], "synchronized");
            drop(lane);
        });
    }
}
