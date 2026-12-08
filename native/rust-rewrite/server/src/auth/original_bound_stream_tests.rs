//! Actual signed thread snapshot stream with staged synthetic provider output, confined
//! to an ephemeral event store and one synthetic in-process ACP peer.
use std::{net::SocketAddr, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, Response, StatusCode, header},
};
use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, split},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::{LocalSet, spawn_local},
    time::timeout,
};
use tower::ServiceExt;
use uuid::Uuid;

use super::{BrowserAuth, routes};
use crate::{
    acp_transport::{AcpTransport, Frame},
    services::orch_engine::{
        bound_acp_actor::BoundAcpOwner,
        bound_acp_app_handoff::provision_generated_original_dispatch, ids::ThreadId,
    },
};

const TICKET: &str = "/api/auth/websocket-ticket/rpc";
const HTTP_LIMIT: u64 = 16 * 1024;
const MODEL: &str = "inert-dormant-model";
const NATIVE_SESSION: &str = "signed-original-stream-peer";
const PROMPT: &str = "Watch the signed original thread.";
const FIRST: &str = "First observed stage";
const SECOND: &str = ", then a second stage long enough to reveal the coalesced prefix.";
const REPLY: &str =
    "First observed stage, then a second stage long enough to reveal the coalesced prefix.";

#[tokio::test]
async fn signed_pending_thread_stream_never_labels_partial_text_committed() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise()),
    )
    .await
    .expect("bounded signed original thread stream");
}

async fn exercise() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (stream, synthetic) = duplex(4096);
    let (first, first_gate) = oneshot::channel();
    let (second, second_gate) = oneshot::channel();
    let (finish, terminal_gate) = oneshot::channel();
    let (eof, closed) = oneshot::channel();
    let peer = tokio::spawn(run_peer(
        synthetic,
        first_gate,
        second_gate,
        terminal_gate,
        eof,
    ));
    let (owner, scope, actor) = provision_generated_original_dispatch(address, stream, closed)
        .await
        .unwrap();
    let thread = scope.thread().clone();
    let project = scope.project().clone();
    let command = scope.command().as_str().to_owned();
    let observer = owner.clone();
    let actor = spawn_local(actor);
    let environment_id = Uuid::new_v4();
    let environment = t3_native_protocol::EnvironmentDescriptor {
        environment_id: environment_id.to_string(),
        label: "Generated server startup".to_owned(),
        platform: t3_native_protocol::Platform::current(),
        server_version: "0-rust-preview".to_owned(),
        capabilities: t3_native_protocol::Capabilities::default(),
        orchestration_protocol_version: Some(2),
    };
    let auth = BrowserAuth::new(address, environment_id, Some(&nonce))
        .unwrap()
        .with_private_original_bound_dispatch_configured(owner, scope, environment.clone())
        .unwrap();
    let router = routes(auth);
    let discovery = router
        .clone()
        .oneshot(
            Request::get(t3_native_protocol::ENVIRONMENT_PATH)
                .header(header::HOST, address.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(discovery.status(), StatusCode::OK);
    let discovery = axum::body::to_bytes(discovery.into_body(), 16 * 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&discovery).unwrap(),
        serde_json::to_value(&environment).unwrap()
    );

    let cookie = sign_in(&router, address, &origin, &nonce).await;
    let original = "/api/auth/websocket-ticket";
    let base = browser_post(&router, address, &origin, original, Some(&cookie), None).await;
    assert_eq!(base.status(), StatusCode::OK);
    let raw = axum::body::to_bytes(base.into_body(), 4096).await.unwrap();
    let ticket_result: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(ticket_result["ticket"].as_str().unwrap().len(), 64);
    assert!(ticket_result["expiresAt"].as_str().is_some());
    assert_eq!(
        browser_post(&router, address, &origin, original, None, None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        browser_post(
            &router,
            address,
            &origin,
            "/api/auth/websocket-ticket/media",
            Some(&cookie),
            None
        )
        .await
        .status(),
        StatusCode::NOT_IMPLEMENTED
    );
    let ticket = mint(&router, address, &origin, &cookie).await;
    let startup = |cookie: Option<&str>| {
        let mut req = Request::get("/api/orchestration/shell")
            .header(header::HOST, address.to_string())
            .header(header::ORIGIN, &origin)
            .header("x-t3-orchestration-protocol", "2");
        if let Some(cookie) = cookie {
            req = req.header(header::COOKIE, cookie);
        }
        router.clone().oneshot(req.body(Body::empty()).unwrap())
    };
    assert_eq!(
        startup(None).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let snapshot = startup(Some(&cookie)).await.unwrap();
    assert_eq!(snapshot.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(snapshot.into_body(), 128 * 1024)
        .await
        .unwrap();
    let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(snapshot["projects"][0]["id"], project.as_str());
    assert_eq!(snapshot["threads"][0]["id"], thread.as_str());
    assert!(
        snapshot["snapshotSequence"]
            .as_u64()
            .is_some_and(|n| n >= 2)
    );
    let (shutdown, server) = serve(listener, router.clone());
    let (status, mut socket) = upgrade(address, &origin, Some(&ticket), None).await;
    assert_eq!(status, 101);

    send_json(
        &mut socket,
        json!({
            "_tag":"Request","id":"config","tag":"subscribeServerConfig",
            "headers":[],"payload":{"workspaceSnapshotsOnDemand":true}
        }),
    )
    .await;
    let config_chunk = frame_json(&mut socket).await;
    assert_eq!(config_chunk["_tag"], "Chunk");
    assert_eq!(config_chunk["requestId"], "config");
    let config = &config_chunk["values"][0]["config"];
    assert_eq!(config_chunk["values"][0]["type"], "snapshot");
    assert_eq!(
        config["environment"],
        serde_json::to_value(environment).unwrap()
    );
    assert_eq!(
        config["auth"]["sessionCookieName"],
        cookie.split_once('=').unwrap().0
    );
    assert_eq!(config["providers"], json!([]));
    send_json(&mut socket, json!({"_tag":"Ack","requestId":"config"})).await;
    ping_barrier(&mut socket).await;

    let message = Uuid::new_v4().to_string();
    send_json(
        &mut socket,
        dispatch("send", thread.as_str(), &command, &message, PROMPT),
    )
    .await;
    let accepted = frame_json(&mut socket).await;
    let send_seq = accepted["exit"]["value"]["sequence"].as_u64().unwrap();
    assert_eq!(accepted, ack("send", send_seq));
    assert_eq!(
        startup(Some(&cookie)).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    drop(router);
    send_json(
        &mut socket,
        json!({
            "_tag":"Request","id":"thread-stream","tag":"orchestration.subscribeThread",
            "headers":[],"payload":{"threadId":thread.as_str(),"requestCompletionMarker":true}
        }),
    )
    .await;
    ping_barrier(&mut socket).await;

    first.send(()).unwrap();
    assert_pending(&mut socket, thread.as_str(), "first-pending").await;
    second.send(()).unwrap();
    wait_preview(&observer, &thread, REPLY).await;
    assert_pending(&mut socket, thread.as_str(), "second-pending").await;

    finish.send(()).unwrap();
    let chunk = frame_json(&mut socket).await;
    assert_eq!(chunk["_tag"], "Chunk");
    assert_eq!(chunk["requestId"], "thread-stream");
    let [snapshot, marker] = chunk["values"].as_array().unwrap().as_slice() else {
        panic!("expected one genuine snapshot and synchronization marker");
    };
    assert_eq!(*marker, json!({"kind":"synchronized"}));
    assert_eq!(snapshot["kind"], "snapshot");
    assert!(snapshot["snapshotSequence"].as_u64().unwrap() > send_seq);
    let projection = &snapshot["projection"];
    assert_eq!(projection["thread"]["id"], thread.as_str());
    let [user_item, assistant_item] = projection["turnItems"].as_array().unwrap().as_slice() else {
        panic!("expected exactly two original local turn items");
    };
    assert_eq!(user_item["type"], "user_message");
    assert_eq!(user_item["ordinal"], 1);
    assert_eq!(assistant_item["type"], "assistant_message");
    assert_eq!(assistant_item["ordinal"], 2);
    assert_eq!(
        snapshot["latestLocalTurnOrdinal"],
        assistant_item["ordinal"]
    );
    let [user, assistant] = projection["messages"].as_array().unwrap().as_slice() else {
        panic!("expected exactly one committed user/assistant pair");
    };
    assert_eq!(user["id"], message);
    assert_eq!(user["text"], PROMPT);
    assert_eq!(assistant["text"], REPLY);
    send_json(&mut socket, json!({"_tag":"Ack","requestId":"wrong-ack"})).await;
    ping_barrier(&mut socket).await;
    send_json(
        &mut socket,
        json!({"_tag":"Ack","requestId":"thread-stream"}),
    )
    .await;
    assert_eq!(
        frame_json(&mut socket).await,
        json!({"_tag":"Exit","requestId":"thread-stream","exit":{"_tag":"Success","value":null}})
    );

    send_json(&mut socket, open_thread("committed", thread.as_str())).await;
    let read = frame_json(&mut socket).await;
    assert_eq!(
        read,
        json!({"_tag":"Exit","requestId":"committed","exit":{"_tag":"Success","value":projection}})
    );
    assert!(
        observer
            .original_active_preview(&thread)
            .await
            .unwrap()
            .is_none()
    );
    drop(observer);
    drop(socket);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    peer.await.unwrap();
    assert_eq!(actor.await.unwrap().unwrap().turn().reply, REPLY);
}

async fn wait_preview(observer: &BoundAcpOwner, thread: &ThreadId, expected: &str) {
    timeout(Duration::from_secs(3), async {
        loop {
            if observer
                .original_active_preview(thread)
                .await
                .unwrap()
                .as_deref()
                == Some(expected)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("active owner saw the exact staged provisional text");
}

async fn ping_barrier(socket: &mut BufReader<TcpStream>) {
    send_json(socket, json!({"_tag":"Ping"})).await;
    assert_eq!(frame_json(socket).await, json!({"_tag":"Pong"}));
}

async fn assert_pending(socket: &mut BufReader<TcpStream>, thread: &str, id: &str) {
    send_json(socket, open_thread(id, thread)).await;
    assert_eq!(frame_json(socket).await, unavailable_projection(id, thread));
    ping_barrier(socket).await;
}

fn dispatch(id: &str, thread: &str, command: &str, message: &str, text: &str) -> Value {
    json!({
        "_tag":"Request","id":id,"tag":"orchestration.dispatchCommand","headers":[],
        "payload":{"type":"message.dispatch","commandId":command,
            "threadId":thread,"messageId":message,"createdBy":"user","creationSource":"web",
            "text":text,"attachments":[],"dispatchMode":{"type":"start_immediately"}}
    })
}

fn open_thread(id: &str, thread: &str) -> Value {
    json!({"_tag":"Request","id":id,"tag":"orchestration.getThreadProjection",
        "headers":[],"payload":{"threadId":thread}})
}

fn unavailable_projection(id: &str, thread: &str) -> Value {
    json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Failure","cause":[{
        "_tag":"Fail","error":{"_tag":"OrchestrationV2GetThreadProjectionError",
            "threadId":thread,"message":"The original thread projection is unavailable."}
    }]}})
}

fn ack(id: &str, sequence: u64) -> Value {
    json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":{"sequence":sequence}}})
}

async fn run_peer(
    stream: DuplexStream,
    first: oneshot::Receiver<()>,
    second: oneshot::Receiver<()>,
    terminal: oneshot::Receiver<()>,
    eof: oneshot::Sender<()>,
) {
    let (reader, writer) = split(stream);
    let mut peer = AcpTransport::new(BufReader::new(reader), writer);
    for (method, result) in [
        (
            "initialize",
            json!({"protocolVersion":2,"info":{"name":"authored-fixture","version":"1"}}),
        ),
        (
            "session/new",
            json!({"sessionId":NATIVE_SESSION,"configOptions":[{
                "configId":"model","name":"Fixture model","category":"model",
                "type":"select","currentValue":MODEL,
                "options":[{"value":MODEL,"name":"Fixture model"}]
            }]}),
        ),
        ("session/prompt", json!({})),
    ] {
        let Some(Frame::Request {
            id,
            method: actual,
            params: Some(params),
        }) = peer.read_frame().await.unwrap()
        else {
            panic!("missing expected synthetic ACP operation");
        };
        assert_eq!(actual, method);
        if method == "session/prompt" {
            assert_eq!(
                params,
                json!({"sessionId":NATIVE_SESSION,"prompt":[{"type":"text","text":PROMPT}]})
            );
        }
        peer.write_frame(&Frame::Success { id, result })
            .await
            .unwrap();
    }
    for (gate, text) in [(first, FIRST), (second, SECOND)] {
        gate.await.unwrap();
        peer.write_frame(&Frame::Notification {
            method: "session/update".to_owned(),
            params: Some(json!({"sessionId":NATIVE_SESSION,"update":{
                "sessionUpdate":"agent_message_chunk","messageId":"staged-fixture-reply",
                "content":{"type":"text","text":text}
            }})),
        })
        .await
        .unwrap();
    }
    terminal.await.unwrap();
    peer.write_frame(&Frame::Notification {
        method: "session/update".to_owned(),
        params: Some(json!({"sessionId":NATIVE_SESSION,"update":{
            "sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"
        }})),
    })
    .await
    .unwrap();
    assert!(
        peer.read_frame().await.unwrap().is_none(),
        "the signed replay must not cause another ACP request"
    );
    eof.send(()).unwrap();
}

async fn browser_post(
    router: &Router,
    address: SocketAddr,
    origin: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> Response<Body> {
    let mut request = Request::post(path)
        .header(header::HOST, address.to_string())
        .header(header::ORIGIN, origin);
    if let Some(cookie) = cookie {
        request = request.header(header::COOKIE, cookie);
    }
    let body = if let Some(body) = body {
        request = request.header(header::CONTENT_TYPE, "application/json");
        Body::from(body.to_string())
    } else {
        Body::empty()
    };
    router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap()
}

async fn sign_in(router: &Router, address: SocketAddr, origin: &str, nonce: &str) -> String {
    let session = browser_post(
        router,
        address,
        origin,
        AUTH_BROWSER_SESSION_PATH,
        None,
        Some(json!({"credential":nonce})),
    )
    .await;
    assert_eq!(session.status(), StatusCode::OK);
    let cookie = session
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    cookie.split(';').next().unwrap().to_owned()
}

async fn mint(router: &Router, address: SocketAddr, origin: &str, cookie: &str) -> String {
    let response = browser_post(router, address, origin, TICKET, Some(cookie), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    let expires = payload["expiresAt"]
        .as_str()
        .unwrap()
        .parse::<jiff::Timestamp>()
        .unwrap();
    let seconds = expires.as_second() - jiff::Timestamp::now().as_second();
    assert!((1..=31).contains(&seconds));
    let ticket = payload["ticket"].as_str().unwrap();
    assert!(ticket.len() == 64 && ticket.bytes().all(|byte| byte.is_ascii_hexdigit()));
    ticket.to_owned()
}

fn serve(
    listener: TcpListener,
    router: Router,
) -> (
    oneshot::Sender<()>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let (shutdown, stop) = oneshot::channel::<()>();
    let job = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stop.await;
            })
            .await
    });
    (shutdown, job)
}

async fn upgrade(
    address: SocketAddr,
    origin: &str,
    ticket: Option<&str>,
    cookie: Option<&str>,
) -> (u16, BufReader<TcpStream>) {
    let mut tcp = TcpStream::connect(address).await.unwrap();
    let suffix = ticket.map_or_else(String::new, |ticket| format!("&wsTicket={ticket}"));
    let cookie = cookie.map_or_else(String::new, |cookie| format!("Cookie: {cookie}\r\n"));
    let request = format!(
        "GET /ws?orchestrationProtocol=2&frameParts=1&clientCapabilities=settings-secret-references%2Chttp-usage-limit-sources{suffix} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{cookie}\r\n"
    );
    tcp.write_all(request.as_bytes()).await.unwrap();
    let mut socket = BufReader::new(tcp);
    let mut headers = Vec::new();
    {
        let mut limited = (&mut socket).take(HTTP_LIMIT);
        loop {
            assert!(limited.read_until(b'\n', &mut headers).await.unwrap() > 0);
            if headers.ends_with(b"\r\n\r\n") {
                break;
            }
        }
    }
    let headers = std::str::from_utf8(&headers).unwrap();
    let status = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    if status == 101 {
        assert!(headers.lines().any(|line| {
            line.eq_ignore_ascii_case("sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
        }));
    }
    (status, socket)
}

async fn send_json(socket: &mut BufReader<TcpStream>, value: Value) {
    let data = value.to_string();
    assert!(data.len() <= 1024);
    let mut frame = vec![0x81];
    if data.len() < 126 {
        frame.push(0x80 | data.len() as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
    }
    let mask = Uuid::new_v4().into_bytes();
    frame.extend_from_slice(&mask[..4]);
    frame.extend(
        data.bytes()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4]),
    );
    socket.get_mut().write_all(&frame).await.unwrap();
}

async fn read_frame(socket: &mut BufReader<TcpStream>) -> (u8, Vec<u8>) {
    let mut header = [0_u8; 2];
    socket.read_exact(&mut header).await.unwrap();
    assert_eq!(header[0] & 0xf0, 0x80);
    assert_eq!(header[1] & 0x80, 0);
    let length = match header[1] {
        126 => {
            let mut raw = [0_u8; 2];
            socket.read_exact(&mut raw).await.unwrap();
            usize::from(u16::from_be_bytes(raw))
        }
        127 => panic!("unexpected large fixture frame"),
        length => usize::from(length),
    };
    assert!(length <= HTTP_LIMIT as usize);
    let mut body = vec![0; length];
    socket.read_exact(&mut body).await.unwrap();
    (header[0] & 0x0f, body)
}

async fn frame_json(socket: &mut BufReader<TcpStream>) -> Value {
    let (opcode, frame) = read_frame(socket).await;
    assert_eq!(opcode, 1);
    serde_json::from_slice(&frame).unwrap()
}
