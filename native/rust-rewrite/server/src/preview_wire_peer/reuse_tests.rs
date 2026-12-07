//! Exercise the exact bounded preview peer through the production adapter.
//! These tests observe wire reuse, not SQLite settlement or process recovery.

use serde_json::{Value, json};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

use crate::services::orch_engine::{
    ids::{ProviderSessionId, ProviderTurnId, ThreadId},
    provider::{
        AdapterEvent, EnsureThreadInput, InterruptInput, OpenSessionInput, ProviderAdapter,
        TurnInput,
    },
};

use super::*;

const SESSION: &str = "test-preview:one-live-session";
const MODEL: &str = "test-model";

async fn event(frames: &mut Receiver<AdapterEvent>, expected: &str) -> AdapterEvent {
    let frame = frames.recv().await.expect("expected adapter frame");
    assert_eq!(frame.kind.as_str(), expected);
    frame
}

fn assert_turn(
    frame: &AdapterEvent,
    provider: &Value,
    ordinal: i64,
    status: &str,
) -> ProviderTurnId {
    let turn = frame.field("providerTurn").unwrap();
    assert_eq!(turn["providerThreadId"], provider["id"]);
    assert_eq!(turn["nativeThreadRef"], provider["nativeThreadRef"]);
    assert_eq!(turn.get("nativeTurnRef"), Some(&Value::Null));
    assert_eq!(turn["ordinal"], ordinal);
    assert_eq!(turn["status"], status);
    let expected_id = format!("acp-text-turn:reuse-attempt-{ordinal}:{ordinal}");
    assert_eq!(turn["id"], expected_id);
    ProviderTurnId::new(expected_id)
}

fn assert_terminal(
    frame: &AdapterEvent,
    provider: &Value,
    turn: &ProviderTurnId,
    ordinal: i64,
    status: &str,
    disposition: &str,
) {
    assert_eq!(frame.field("providerThreadId"), provider.get("id"));
    assert_eq!(frame.str_field("providerTurnId"), Some(turn.as_str()));
    assert_eq!(frame.field("runOrdinal"), Some(&json!(ordinal)));
    assert_eq!(frame.str_field("status"), Some(status));
    assert_eq!(frame.str_field("threadDisposition"), Some(disposition));
}

async fn verify_reuse(generation: ProtocolGeneration, stop_first: bool, staged: bool) {
    let instance = ProviderInstanceId::new("test-preview-instance");
    let thread = ThreadId::new("test-preview-thread");
    let app_session = ProviderSessionId::new("test-preview-app-session");
    let model = json!({"instanceId":instance,"model":MODEL})
        .as_object()
        .unwrap()
        .clone();
    let open_peer = if staged {
        open_preview_peer_with_staged_limit
    } else {
        open_preview_peer_with_limit
    };
    let adapter = open_peer(
        instance.clone(),
        MODEL,
        generation,
        SESSION,
        PreviewPromptLimit::Two,
    )
    .expect("construct preview adapter");
    let open = || OpenSessionInput {
        thread_id: thread.clone(),
        provider_session_id: app_session.clone(),
        model_selection: model.clone(),
        runtime_policy: Default::default(),
        rest: Default::default(),
    };
    let session = adapter.open_session(open()).await.unwrap();
    assert!(!session.can_resume_after_restart());
    assert_eq!(session.provider_session()["id"], app_session.as_str());
    let provider = session
        .ensure_thread(EnsureThreadInput {
            thread_id: thread.clone(),
            model_selection: model.clone(),
            runtime_policy: Default::default(),
            rest: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(provider["providerSessionId"], app_session.as_str());
    assert_eq!(
        provider["nativeThreadRef"],
        json!({"driver":"acp","nativeId":SESSION,"strength":"strong"})
    );

    let build_turn = |ordinal| {
        let mut active = provider.clone();
        active["status"] = json!("active");
        active["firstRunOrdinal"] = json!(1);
        active["lastRunOrdinal"] = json!(ordinal);
        TurnInput {
            thread_id: thread.clone(),
            run_id: format!("reuse-run-{ordinal}").into(),
            run_ordinal: ordinal,
            provider_turn_ordinal: ordinal,
            attempt_id: format!("reuse-attempt-{ordinal}").into(),
            root_node_id: format!("reuse-root-{ordinal}").into(),
            app_thread: json!({"id":thread,"providerInstanceId":instance,"activeProviderThreadId":provider["id"]}),
            provider_thread: active,
            message: json!({"messageId":format!("reuse-prompt-{ordinal}"),"text":format!("fixture input {ordinal}"),"attachments":[],"createdBy":"user","creationSource":"web"}),
            model_selection: model.clone(),
            runtime_policy: Default::default(),
            rest: Default::default(),
        }
    };

    let mut frames = session.subscribe();
    let mut prior_turn = None;
    let mut prior_reply: Option<String> = None;
    for ordinal in [1, 2] {
        let input = build_turn(ordinal);
        let active_provider = input.provider_thread.clone();
        session.start_turn(input).await.unwrap();
        let running = event(&mut frames, "provider_turn.updated").await;
        let turn = assert_turn(&running, &provider, ordinal, "running");

        if let Some(old_turn) = prior_turn {
            assert_ne!(turn, old_turn);
            let obsolete_stop = InterruptInput {
                provider_thread: active_provider.clone(),
                provider_turn_id: old_turn,
                rest: Default::default(),
            };
            assert!(session.interrupt_turn(obsolete_stop).await.is_err());
        }

        let status = if ordinal == 1 && stop_first {
            let stop = InterruptInput {
                provider_thread: active_provider,
                provider_turn_id: turn.clone(),
                rest: Default::default(),
            };
            session
                .interrupt_turn(stop)
                .await
                .expect("wire-confirmed Stop");
            "interrupted"
        } else {
            let message = event(&mut frames, "message.updated").await;
            let reply = message.field("message").unwrap();
            let expected_id = format!("acp-text-reply:{turn}");
            assert_ne!(prior_reply.as_deref(), Some(expected_id.as_str()));
            assert_eq!(reply["id"], expected_id);
            assert_eq!(reply["runId"], format!("reuse-run-{ordinal}"));
            assert_eq!(reply["threadId"], thread.as_str());
            assert_eq!(reply["text"], WIRE_PREVIEW_REPLY);
            assert_eq!(reply["streaming"], false);
            prior_reply = Some(expected_id);
            "completed"
        };

        let settled = event(&mut frames, "provider_turn.updated").await;
        assert_eq!(assert_turn(&settled, &provider, ordinal, status), turn);
        assert_eq!(
            settled.body["providerTurn"]["startedAt"],
            running.body["providerTurn"]["startedAt"]
        );
        let terminal = event(&mut frames, "turn.terminal").await;
        assert_terminal(&terminal, &provider, &turn, ordinal, status, "reusable");
        assert!(matches!(frames.try_recv(), Err(TryRecvError::Empty)));
        prior_turn = Some(turn);
    }

    // The owner can locally admit a third Running frame, but the peer
    // must never turn it into a reply, reusable outcome, or false Stop.
    session.start_turn(build_turn(3)).await.unwrap();
    let running = event(&mut frames, "provider_turn.updated").await;
    let third = assert_turn(&running, &provider, 3, "running");
    let rejected = event(&mut frames, "turn.terminal").await;
    assert_terminal(&rejected, &provider, &third, 3, "failed", "broken");
    assert!(session.start_turn(build_turn(4)).await.is_err());
}

#[tokio::test]
async fn preview_peer_reuses_exact_session_after_completion() {
    timeout(
        Duration::from_secs(12),
        verify_reuse(ProtocolGeneration::V2, false, false),
    )
    .await
    .expect("bounded reuse after completion");
}

#[tokio::test]
async fn preview_peer_reuses_exact_session_after_confirmed_stop() {
    timeout(
        Duration::from_secs(12),
        verify_reuse(ProtocolGeneration::V2, true, false),
    )
    .await
    .expect("bounded reuse after confirmed Stop");
}

#[tokio::test]
async fn preview_peer_reuses_a_v1_session_after_confirmed_stop() {
    timeout(
        Duration::from_secs(12),
        verify_reuse(ProtocolGeneration::V1, true, false),
    )
    .await
    .expect("bounded v1 reuse after confirmed Stop");
}

#[tokio::test]
async fn staged_preview_cancel_then_natural_completion_keeps_exact_terminal_reply() {
    timeout(
        Duration::from_secs(12),
        verify_reuse(ProtocolGeneration::V2, true, true),
    )
    .await
    .expect("bounded staged reuse");
}

async fn staged_plan_wire_update(peer: &mut Peer) -> Value {
    let Some(Frame::Notification {
        method,
        params: Some(value),
    }) = peer.read.read_frame().await.unwrap()
    else {
        panic!("expected fixture update");
    };
    assert_eq!(method, "session/update");
    assert_eq!(value["sessionId"], SESSION);
    value["update"].clone()
}

async fn staged_plan_wire_request(
    peer: &mut Peer,
    id: &str,
    method: &str,
    params: Value,
    result: Value,
) {
    let id = RequestId::String(id.to_owned());
    peer.write
        .write_frame(&Frame::Request {
            id: id.clone(),
            method: method.to_owned(),
            params: Some(params),
        })
        .await
        .unwrap();
    let Some(Frame::Success {
        id: actual,
        result: value,
    }) = peer.read.read_frame().await.unwrap()
    else {
        panic!("expected exact fixture request acknowledgment");
    };
    assert_eq!(actual, id);
    assert_eq!(value, result);
}

#[tokio::test(flavor = "current_thread")]
async fn staged_plan_uses_exact_turn_identity_and_omits_completion_on_early_stop() {
    timeout(Duration::from_secs(8), async {
        let (client, endpoint) = duplex(4096);
        let task = tokio::spawn(serve(
            endpoint,
            ProtocolGeneration::V2,
            SESSION.to_owned(),
            PeerScript::with_plan(PreviewPromptLimit::Two),
        ));
        let (read, write) = split(client);
        let mut peer = Peer {
            read: AcpTransport::new(BufReader::new(read), sink()),
            write: AcpTransport::new(BufReader::new(empty()), write),
        };
        staged_plan_wire_request(
            &mut peer,
            "init",
            "initialize",
            json!({"protocolVersion":2}),
            json!({"protocolVersion":2,"info":{"name":"t3-wire-preview","version":"1"},"capabilities":{"session":{}}}),
        ).await;
        staged_plan_wire_request(
            &mut peer,
            "new",
            "session/new",
            json!({"cwd":FIXTURE_CWD,"mcpServers":[]}),
            json!({"sessionId":SESSION}),
        ).await;
        for (ordinal, plan_id, message_id) in [
            (1, "t3-wire-preview-plan", "t3-wire-preview-reply"),
            (2, "t3-wire-preview-plan-2", "t3-wire-preview-reply-2"),
        ] {
            staged_plan_wire_request(
                &mut peer,
                &format!("prompt-{ordinal}"),
                "session/prompt",
                json!({"sessionId":SESSION,"prompt":[{"type":"text","text":"not in fixture output"}]}),
                json!({}),
            ).await;
            assert_eq!(
                staged_plan_wire_update(&mut peer).await,
                json!({"sessionUpdate":"agent_message_chunk","messageId":message_id,
                       "content":{"type":"text","text":WIRE_PREVIEW_STAGED_PREFIX}})
            );
            let first = staged_plan_wire_update(&mut peer).await;
            assert_eq!(first, json!({"sessionUpdate":"plan_update","plan":{
                "type":"items","planId":plan_id,"entries":[
                    {"content":"Read synthetic preview context","priority":"medium","status":"in_progress"},
                    {"content":"Prepare the generated reply","priority":"medium","status":"pending"}
                ]
            }}));
            let reason = if ordinal == 1 {
                peer.write
                    .write_frame(&Frame::Notification {
                        method: "session/cancel".into(),
                        params: Some(json!({"sessionId":SESSION})),
                    })
                    .await
                    .unwrap();
                "cancelled"
            } else {
                let mut final_plan = first;
                final_plan["plan"]["entries"][0]["status"] = json!("completed");
                final_plan["plan"]["entries"][1]["status"] = json!("completed");
                assert_eq!(staged_plan_wire_update(&mut peer).await, final_plan);
                assert_eq!(
                    staged_plan_wire_update(&mut peer).await,
                    json!({"sessionUpdate":"agent_message_chunk","messageId":message_id,
                           "content":{"type":"text","text":" No live provider was contacted."}})
                );
                "end_turn"
            };
            assert_eq!(
                staged_plan_wire_update(&mut peer).await,
                json!({"sessionUpdate":"state_update","state":"idle","stopReason":reason})
            );
        }
        staged_plan_wire_request(
            &mut peer,
            "close",
            "session/close",
            json!({"sessionId":SESSION}),
            json!({}),
        )
        .await;
        task.await.unwrap();
        assert!(peer.read.read_frame().await.unwrap().is_none());
    })
    .await
    .expect("bounded synthetic plan peer");
}

async fn verify_v1_close(after_stop: bool, id: &str, params: Value, expect_success: bool) {
    let (client, endpoint) = duplex(4096);
    let task = tokio::spawn(serve(
        endpoint,
        ProtocolGeneration::V1,
        SESSION.to_owned(),
        PeerScript::stock(PreviewPromptLimit::Two),
    ));
    let (read, write) = split(client);
    let mut peer = Peer {
        read: AcpTransport::new(BufReader::new(read), sink()),
        write: AcpTransport::new(BufReader::new(empty()), write),
    };
    staged_plan_wire_request(
        &mut peer,
        "init",
        "initialize",
        json!({"protocolVersion":2}),
        json!({"protocolVersion":1,"agentCapabilities":{"sessionCapabilities":{"close":{}}}}),
    )
    .await;
    staged_plan_wire_request(
        &mut peer,
        "new",
        "session/new",
        json!({"cwd":FIXTURE_CWD,"mcpServers":[]}),
        json!({"sessionId":SESSION}),
    )
    .await;
    peer.write
        .write_frame(&Frame::Request {
            id: RequestId::String("one".into()),
            method: "session/prompt".into(),
            params: Some(json!({"sessionId":SESSION,"prompt":[{"type":"text","text":"test"}]})),
        })
        .await
        .unwrap();
    if after_stop {
        peer.write
            .write_frame(&Frame::Notification {
                method: "session/cancel".into(),
                params: Some(json!({"sessionId":SESSION})),
            })
            .await
            .unwrap();
        assert!(matches!(
            peer.read.read_frame().await.unwrap(),
            Some(Frame::Success { id: RequestId::String(id), result })
                if id == "one" && result == json!({"stopReason":"cancelled"})
        ));
    }
    let id = RequestId::String(id.to_owned());
    peer.write
        .write_frame(&Frame::Request {
            id: id.clone(),
            method: "session/close".into(),
            params: Some(params),
        })
        .await
        .unwrap();
    if expect_success {
        assert!(matches!(
            peer.read.read_frame().await.unwrap(),
            Some(Frame::Success { id: matched, result }) if matched == id && result == json!({})
        ));
    }
    assert!(peer.read.read_frame().await.unwrap().is_none());
    task.await.unwrap();
}

#[tokio::test]
async fn v1_peer_close_requires_exact_idle_session_and_a_fresh_request() {
    timeout(Duration::from_secs(8), async {
        verify_v1_close(true, "close", json!({"sessionId":SESSION}), true).await;
        verify_v1_close(false, "close", json!({"sessionId":SESSION}), false).await;
        verify_v1_close(true, "one", json!({"sessionId":SESSION}), false).await;
        verify_v1_close(true, "close", json!({"sessionId":"foreign"}), false).await;
        verify_v1_close(
            true,
            "close",
            json!({"sessionId":SESSION,"extra":true}),
            false,
        )
        .await;
    })
    .await
    .expect("bounded synthetic close peer");
}
