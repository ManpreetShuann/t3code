//! One first-launch frame through the authenticated, generated fixture lane.
//! The caller must check the exact signed upgrade and supply the active grant.
//! This test helper does not select a mode, register a router, or start a peer.

use super::{failure, first_message_launch::decode_first_message_launch, success};
use crate::services::orch_engine::client_thread_create_intake::first_message_fixture_intake::FirstMessageFixture;
use serde_json::{Value, json};

/// Mounted only inside the test server's explicitly selected signed lane.
#[cfg(unix)]
pub(in crate::auth::rpc) async fn serve(
    fixture: &FirstMessageFixture,
    socket: &mut axum::extract::ws::WebSocket,
    session_active: impl Fn() -> bool,
) -> Option<&'static str> {
    use axum::extract::ws::{Message, close_code};
    let mut prepared_written = false;
    while session_active() && fixture.is_live() {
        let message = socket.recv().await?.ok()?;
        if !session_active() || !fixture.is_live() {
            return None;
        }
        match message {
            Message::Text(text) if text.len() <= super::MAX_FRAME => {
                let reply = reply_for_active_first_message_fixture(fixture, text.as_str()).await?;
                if !session_active() || !fixture.is_live() {
                    return None;
                }
                let prepared = reply["exit"]["_tag"] == "Success";
                socket
                    .send(Message::Text(reply.to_string().into()))
                    .await
                    .ok()?;
                prepared_written |= prepared;
            }
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(frame) => {
                if prepared_written && frame.is_some_and(|frame| frame.code == close_code::NORMAL) {
                    fixture.finish_authenticated_socket();
                }
                return None;
            }
            Message::Text(_) | Message::Binary(_) => return Some("Unsupported first launch frame"),
        }
    }
    None
}

/// Returns no frame for an expired session or a malformed/non-launch request.
/// This must not be a fallback after parsing another registered RPC.
async fn reply_for_active_first_message_fixture(
    fixture: &FirstMessageFixture,
    raw: &str,
) -> Option<Value> {
    if !fixture.is_live() {
        return None;
    }
    let request = match decode_first_message_launch(
        raw,
        fixture.scope(),
        fixture.allows_client_allocated_root_launch(),
    )? {
        Ok(request) => request,
        Err(failure) => return fixture.is_live().then_some(failure),
    };
    let command_id = request.create.command_id().clone();
    let result = if let Some(payload) = request.payload {
        fixture
            .admit_client_allocated_root_launch(
                request.create,
                request.message,
                request.text,
                payload,
            )
            .await
    } else {
        fixture
            .admit(request.create, request.message, request.text)
            .await
    };
    if !fixture.is_live() {
        return None;
    }
    let scope = fixture.scope();
    Some(match result {
        Ok(reply) if serde_json::to_vec(&reply).is_ok_and(|b| b.len() <= super::MAX_SNAPSHOT) => {
            success(&request.request_id, reply)
        }
        _ => failure(
            &request.request_id,
            json!({
                "_tag":"OrchestrationV2ThreadLaunchError",
                "commandId":command_id,
                "projectId":scope.project,
                "message":"The offered first-message launch could not be prepared.",
            }),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };
    use uuid::Uuid;

    #[tokio::test]
    async fn exact_private_first_message_wire_commits_retries_then_moves_same_ledger() {
        let live = Arc::new(AtomicBool::new(true));
        let check_live = live.clone();
        let (fixture, supervisor, actor) = FirstMessageFixture::new(
            Instant::now() + Duration::from_secs(3),
            Arc::new(move || check_live.load(Ordering::SeqCst)),
        )
        .unwrap();
        tokio::join!(actor.run(), async move {
            let scope = fixture.scope();
            let text = "  One prepared sentence.\nExact spacing remains.  ";
            let message = Uuid::new_v4().to_string();
            let original = json!({
                "_tag":"Request", "id":"c1", "tag":"orchestration.launchThread", "headers":[],
                "payload":{
                    "commandId":scope.launch_command, "threadId":scope.thread, "projectId":scope.project,
                    "title":"Private first message", "creationSource":"web",
                    "runtimeMode":"approval-required", "interactionMode":"default",
                    "modelSelection":{"instanceId":scope.instance,"model":scope.model},
                    "workspaceStrategy":{"type":"root"},
                    "initialMessage":{"messageId":message,"text":text,"attachments":[]}
                }
            });
            let mut foreign = original.clone();
            foreign["payload"]["threadId"] = json!(Uuid::new_v4().to_string());
            let rejected = reply_for_active_first_message_fixture(&fixture, &foreign.to_string())
                .await
                .unwrap();
            assert_eq!(
                rejected["exit"]["cause"][0]["error"]["_tag"],
                "OrchestrationV2ThreadLaunchError"
            );
            let first = reply_for_active_first_message_fixture(&fixture, &original.to_string())
                .await
                .unwrap();
            assert_eq!(first["exit"]["_tag"], "Success");
            let value = &first["exit"]["value"];
            assert_eq!(value["resumed"], false);
            assert_eq!(value["projection"]["runs"][0]["status"], "preparing");
            assert_eq!(value["projection"]["messages"][0]["text"], text);
            assert_eq!(value["projection"]["turnItems"][1]["ordinal"], 1_000_002);
            assert_eq!(value["projection"]["providerSessions"], json!([]));
            let mut retry = original.clone();
            retry["id"] = json!("c2");
            let reply = reply_for_active_first_message_fixture(&fixture, &retry.to_string())
                .await
                .unwrap();
            assert_eq!(reply["requestId"], "c2");
            let mut expected = value.clone();
            expected["resumed"] = json!(true);
            assert_eq!(reply["exit"]["value"], expected);
            let mut changed = retry;
            changed["payload"]["initialMessage"]["text"] = json!("Changed but still bounded.");
            let denied = reply_for_active_first_message_fixture(&fixture, &changed.to_string())
                .await
                .unwrap();
            assert_eq!(denied["exit"]["_tag"], "Failure");
            supervisor.handoff().await.unwrap().assert_preparing_owner(
                scope,
                value["sequence"].as_u64().unwrap(),
                &message,
            );
            let stale = reply_for_active_first_message_fixture(&fixture, &original.to_string())
                .await
                .unwrap();
            assert_eq!(stale["exit"]["_tag"], "Failure");
            live.store(false, Ordering::SeqCst);
            assert!(
                reply_for_active_first_message_fixture(&fixture, &original.to_string())
                    .await
                    .is_none()
            );
        });
    }
}
