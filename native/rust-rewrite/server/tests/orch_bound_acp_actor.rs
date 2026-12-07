//! The app-facing owner controls one real ACP wire over a synthetic memory
//! transport and a disposable scope. No provider process or network is used.

#![cfg(unix)]

use std::{sync::Mutex, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Map, Value, json};
use t3_native_server::{
    acp_provider_adapter::AcpProviderAdapter,
    acp_transport::{AcpTransport, Frame, ProtocolGeneration, RequestId},
    services::orch_engine::{
        bound_acp_actor::{BoundAcpOwnerSend, new_bound_acp_owner},
        bound_acp_http::{BoundAcpHttpConfig, bound_acp_http_router},
        bound_acp_http_intake::BoundAcpHttpIntake,
        bound_acp_native_history::BoundAcpNativeHistory,
        bound_acp_owned_store::BoundAcpOwnedStore,
        bound_acp_route_status::BoundAcpRouteStatus,
        bound_acp_start::BoundAcpStart,
        command::ServerCommand,
        ids::{
            CheckpointScopeId, CommandId, MessageId, NodeId, ProviderInstanceId, ProviderSessionId,
            RunAttemptId, RunId, Timestamp,
        },
        provider::{AdapterError, EnsureThreadInput, OpenSessionInput, ProviderAdapter},
    },
};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf, duplex, split},
    task::{LocalSet, spawn_local},
    time::{sleep, timeout},
};
use tower::ServiceExt;

const INSTANCE: &str = "actor-acp-instance";
const SESSION: &str = "actor-app-session";
const PEER_SESSION: &str = "actor-distinct-peer-session";
const MODEL: &str = "actor-fixture-model";
const REPLY: &str = "One verified reply";
const PROMPT: &str = "One actor-owned test prompt";

type Peer = AcpTransport<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

async fn request(peer: &mut Peer, method: &str) -> (RequestId, Value) {
    match peer.read_frame().await.unwrap() {
        Some(Frame::Request {
            id,
            method: actual,
            params: Some(params),
        }) => {
            assert_eq!(actual, method);
            (id, params)
        }
        _ => panic!("expected {method}"),
    }
}

#[tokio::test]
async fn actor_sends_and_stops_once_in_its_private_bound_scope() {
    exercise_actor(true, false).await;
}

#[tokio::test]
async fn actor_records_only_the_verified_native_reply_in_history() {
    exercise_actor(false, false).await;
}

#[tokio::test]
async fn private_http_requires_auth_and_exposes_only_the_exact_completed_history() {
    exercise_actor(false, true).await;
}

async fn exercise_actor(interrupt: bool, via_http: bool) {
    timeout(
        Duration::from_secs(8),
        LocalSet::new().run_until(async {
            let instance = ProviderInstanceId::new(INSTANCE);
            let owned = BoundAcpOwnedStore::new(instance.clone(), Timestamp::now()).unwrap();
            let thread = owned.thread().clone();
            let app_session = ProviderSessionId::new(SESSION);
            let (port, peer) = duplex(4096);
            let port = Mutex::new(Some(port));
            let expected_cwd = owned.cwd().to_str().unwrap().to_owned();

            let (release, wait) = tokio::sync::oneshot::channel();
            let peer =
                tokio::spawn(async move {
                    let (reader, writer) = split(peer);
                    let mut peer = AcpTransport::new(BufReader::new(reader), writer);
                    let (id, init) = request(&mut peer, "initialize").await;
                    assert_eq!(init["protocolVersion"], 2);
                    peer.write_frame(&Frame::Success {
                id,
                result: json!({"protocolVersion": 2, "info": {"name":"fixture","version":"1"}}),
            }).await.unwrap();
                    let (id, open) = request(&mut peer, "session/new").await;
                    assert_eq!(open, json!({"cwd":expected_cwd,"mcpServers":[]}));
                    peer.write_frame(&Frame::Success {
                        id,
                        result: json!({
                            "sessionId":PEER_SESSION,
                            "configOptions":[{
                                "configId":"model","name":"Fixture model","category":"model",
                                "type":"select","currentValue":MODEL,
                                "options":[{"value":MODEL,"name":"Fixture model"}]
                            }]
                        }),
                    })
                    .await
                    .unwrap();
                    let (id, prompt) = request(&mut peer, "session/prompt").await;
                    assert_eq!(prompt["sessionId"], PEER_SESSION);
                    assert_eq!(prompt["prompt"], json!([{"type":"text","text":PROMPT}]));
                    peer.write_frame(&Frame::Success {
                        id,
                        result: json!({}),
                    })
                    .await
                    .unwrap();

                    let reason = if interrupt {
                        let Some(Frame::Notification { method, params }) =
                            peer.read_frame().await.unwrap()
                        else {
                            panic!("expected one scoped cancel")
                        };
                        assert_eq!(method, "session/cancel");
                        assert_eq!(params, Some(json!({"sessionId":PEER_SESSION})));
                        "cancelled"
                    } else {
                        wait.await.unwrap();
                        peer.write_frame(&Frame::Notification {
                    method: "session/update".into(),
                    params: Some(json!({
                        "sessionId":PEER_SESSION,
                        "update":{"sessionUpdate":"agent_message_chunk","messageId":"actor-reply",
                            "content":{"type":"text","text":REPLY}}
                    })),
                }).await.unwrap();
                        "end_turn"
                    };
                    peer.write_frame(&Frame::Notification {
                method: "session/update".into(),
                params: Some(json!({
                    "sessionId":PEER_SESSION,
                    "update":{"sessionUpdate":"state_update","state":"idle","stopReason":reason}
                })),
            }).await.unwrap();
                    assert!(
                        peer.read_frame().await.unwrap().is_none(),
                        "Send or Stop replayed"
                    );
                });

            let model = Map::from_iter([
                ("instanceId".into(), json!(INSTANCE)),
                ("model".into(), json!(MODEL)),
            ]);
            let adapter = AcpProviderAdapter::with_bound_transport(
                instance.clone(),
                MODEL,
                ProtocolGeneration::V2,
                owned.cwd(),
                move || {
                    port.lock().unwrap().take().ok_or_else(|| {
                        AdapterError::new("FixtureTransportUsed", "The fixture wire is one-shot.")
                    })
                },
            )
            .unwrap();
            let session = adapter
                .open_session(OpenSessionInput {
                    thread_id: thread.clone(),
                    provider_session_id: app_session.clone(),
                    model_selection: model.clone(),
                    runtime_policy: Map::new(),
                    rest: Map::new(),
                })
                .await
                .unwrap();
            let idle = session
                .ensure_thread(EnsureThreadInput {
                    thread_id: thread.clone(),
                    model_selection: model.clone(),
                    runtime_policy: Map::new(),
                    rest: Map::new(),
                })
                .await
                .unwrap();
            let binding = BoundAcpStart::capture(
                owned.project(),
                &thread,
                &app_session,
                &instance,
                owned.cwd(),
                session.provider_session(),
                &idle,
            )
            .unwrap();
            assert_eq!(binding.native_session(), PEER_SESSION);
            let (owner, task) = new_bound_acp_owner(owned, binding, adapter, session).unwrap();
            let task = spawn_local(task);

            if via_http {
                let router = bound_acp_http_router(
                    owner,
                    BoundAcpHttpConfig {
                        bind: HTTP_HOST.parse().unwrap(),
                        origin: HTTP_ORIGIN.to_owned(),
                        token: HTTP_TEST_TOKEN.to_owned(),
                        command: CommandId::new(HTTP_COMMAND),
                        stop_command: CommandId::new("3419f386-0a7f-45cc-8b60-35d2934472ef"),
                        intake: BoundAcpHttpIntake::new(thread, model),
                    },
                )
                .unwrap();
                exercise_private_http(&router, release).await;
                drop(router);
                task.await.unwrap();
                peer.await.unwrap();
                return;
            }

            let id = CommandId::new("actor-first-send");
            let send = || BoundAcpOwnerSend {
                command: ServerCommand::decode_client(&json!({
                    "type":"message.dispatch","commandId":id,"threadId":thread,
                    "messageId":"actor-user-message","createdBy":"user","creationSource":"web",
                    "text":PROMPT,"attachments":[],"dispatchMode":{"type":"start_immediately"}
                }))
                .unwrap(),
                message: MessageId::new("actor-user-message"),
                run: RunId::new("actor-run"),
                attempt: RunAttemptId::new("actor-attempt"),
                root: NodeId::new("actor-root"),
                checkpoint_scope: CheckpointScopeId::new("actor-checkpoint"),
                model: model.clone(),
            };
            let stop = |command_id: &str, run: &str| {
                ServerCommand::decode_client(&json!({
                    "type":"run.interrupt","commandId":command_id,"threadId":thread,"runId":run
                }))
                .unwrap()
            };

            assert_eq!(
                owner.status(&id).await.unwrap(),
                BoundAcpRouteStatus::Unknown
            );
            assert_eq!(
                owner.history(&id).await.unwrap(),
                BoundAcpNativeHistory::Absent
            );
            assert_eq!(
                owner.send(send()).await.unwrap(),
                BoundAcpRouteStatus::Running { prefix: None },
            );
            let other = CommandId::new("not-the-actor-send");
            assert_eq!(
                owner.status(&other).await.unwrap(),
                BoundAcpRouteStatus::Unknown
            );
            assert_eq!(
                owner.history(&other).await.unwrap(),
                BoundAcpNativeHistory::Absent
            );
            assert_eq!(
                owner.history(&id).await.unwrap(),
                BoundAcpNativeHistory::Pending
            );
            assert!(owner.stop(stop("wrong-target", "other-run")).await.is_err());
            assert!(owner.send(send()).await.is_err());

            if interrupt {
                assert_eq!(
                    owner.stop(stop("actor-stop", "actor-run")).await.unwrap(),
                    BoundAcpRouteStatus::Stopping,
                );
            } else {
                release.send(()).unwrap();
            }

            let finished = loop {
                match owner.status(&id).await.unwrap() {
                    BoundAcpRouteStatus::Running { .. } if !interrupt => {}
                    BoundAcpRouteStatus::Stopping if interrupt => {}
                    result @ BoundAcpRouteStatus::Interrupted if interrupt => break result,
                    result @ BoundAcpRouteStatus::Completed { .. } if !interrupt => break result,
                    other => panic!("unexpected owned outcome: {other:?}"),
                }
                sleep(Duration::from_millis(15)).await;
            };
            assert_eq!(owner.status(&id).await.unwrap(), finished);
            match finished {
                BoundAcpRouteStatus::Interrupted => {
                    assert_eq!(
                        owner.history(&id).await.unwrap(),
                        BoundAcpNativeHistory::Interrupted
                    );
                }
                BoundAcpRouteStatus::Completed {
                    reply,
                    completed_at,
                } => {
                    assert_eq!(reply, REPLY);
                    let history = owner.history(&id).await.unwrap();
                    let BoundAcpNativeHistory::Completed(turn) = &history else {
                        panic!("expected verified native history")
                    };
                    assert_eq!(turn.ordinal, 1);
                    assert_eq!(turn.command_id, id);
                    assert_eq!(turn.text, PROMPT);
                    assert_eq!(turn.reply, REPLY);
                    assert_eq!(turn.completed_at, completed_at);
                    assert_eq!(owner.history(&id).await.unwrap(), history);
                }
                _ => unreachable!(),
            }
            assert!(owner.send(send()).await.is_err());
            assert!(
                owner
                    .stop(stop("repeated-stop", "actor-run"))
                    .await
                    .is_err()
            );
            drop(owner);
            task.await.unwrap();
            peer.await.unwrap();
        }),
    )
    .await
    .expect("owned in-memory ACP test exceeded its deadline");
}

const HTTP_COMMAND: &str = "16133a96-2bde-4641-89c2-9cf86dcd655e";
const HTTP_HOST: &str = "127.0.0.1:49242";
const HTTP_ORIGIN: &str = "http://127.0.0.1:49242";
const HTTP_TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

async fn call(
    router: &Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
    expected: StatusCode,
) -> Value {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HTTP_HOST)
        .header(header::ORIGIN, HTTP_ORIGIN);
    if let Some(token) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let content = if let Some(body) = body {
        req = req.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    let response = router
        .clone()
        .oneshot(req.body(content).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), expected);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 16 * 1024).await.unwrap();
    if expected.is_success() {
        serde_json::from_slice(&bytes).unwrap()
    } else {
        assert!(!String::from_utf8_lossy(&bytes).contains(PROMPT));
        Value::Null
    }
}

async fn exercise_private_http(router: &Router, release: tokio::sync::oneshot::Sender<()>) {
    let send = "/bound-acp/send";
    let status = format!("/bound-acp/{HTTP_COMMAND}/status");
    let history = format!("/bound-acp/{HTTP_COMMAND}/history");
    let body = json!({"commandId":HTTP_COMMAND,"text":PROMPT});
    let good = Some(HTTP_TEST_TOKEN);
    let wrong = "1123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    for token in [None, Some(wrong)] {
        call(
            router,
            Method::POST,
            send,
            token,
            Some(&body),
            StatusCode::FORBIDDEN,
        )
        .await;
        call(
            router,
            Method::GET,
            &history,
            token,
            None,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    assert_eq!(
        call(router, Method::GET, &status, good, None, StatusCode::OK).await["phase"],
        "unknown",
    );
    assert_eq!(
        call(
            router,
            Method::POST,
            send,
            good,
            Some(&body),
            StatusCode::OK
        )
        .await["phase"],
        "running",
    );
    let pending = call(router, Method::GET, &history, good, None, StatusCode::OK).await;
    assert_eq!(
        pending,
        json!({"phase":"unconfirmed","turns":[],"before":null})
    );
    release.send(()).unwrap();

    let completed = loop {
        let result = call(router, Method::GET, &status, good, None, StatusCode::OK).await;
        match result["phase"].as_str() {
            Some("running") => sleep(Duration::from_millis(15)).await,
            Some("completed") => break result,
            _ => panic!("unexpected route phase: {}", result["phase"]),
        }
    };
    let completed_at = completed["turn"]["completedAt"].as_str().unwrap();
    assert!(completed_at.parse::<jiff::Timestamp>().is_ok());
    let exact = json!({
        "ordinal":1,"commandId":HTTP_COMMAND,"text":PROMPT,"reply":REPLY,
        "completedAt":completed_at
    });
    assert_eq!(
        completed,
        json!({"phase":"completed","text":REPLY,"turn":exact})
    );
    let expected = json!({"phase":"completed","turns":[exact],"before":null});
    assert_eq!(
        call(router, Method::GET, &history, good, None, StatusCode::OK).await,
        expected
    );
    call(
        router,
        Method::POST,
        send,
        good,
        Some(&body),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        call(router, Method::GET, &history, good, None, StatusCode::OK).await,
        expected
    );
}
