//! Correlated Stop on the signed original dispatch socket, confined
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
        bound_acp_app_handoff::provision_generated_original_stopped_reopen_dispatch,
        bound_acp_native_history::BoundAcpNativeHistory,
        bound_acp_route_status::BoundAcpRouteStatus,
    },
};

const TICKET: &str = "/api/auth/websocket-ticket/rpc";
const HTTP_LIMIT: u64 = 16 * 1024;
const MODEL: &str = "inert-dormant-model";
const NATIVE_SESSION: &str = "signed-original-stop-peer";
const PROMPT: &str = "Run until the original Stop.";
const REPLY: &str = "Visible only while active, never part of the saved assistant history.";

#[tokio::test]
async fn signed_original_stop_records_exact_intent_cancels_once_and_refuses_completed_history() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise()),
    )
    .await
    .expect("bounded signed original Stop");
}

async fn exercise() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (stream, synthetic) = duplex(4096);
    let (eof, closed) = oneshot::channel();
    let peer = tokio::spawn(run_peer(synthetic, eof));
    let (owner, scope, actor) =
        provision_generated_original_stopped_reopen_dispatch(address, stream, closed)
            .await
            .unwrap();
    let project = scope.project().clone();
    let thread = scope.thread().as_str().to_owned();
    let command = scope.command().clone();
    let stop = scope.stop_command().unwrap().as_str().to_owned();
    let observer = owner.clone();
    let actor = spawn_local(actor);
    let auth = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce))
        .unwrap()
        .with_private_original_bound_dispatch(owner, scope)
        .unwrap();
    let router = routes(auth);
    let cookie = sign_in(&router, address, &origin, &nonce).await;
    let ticket = mint(&router, address, &origin, &cookie).await;
    let malformed_ticket = mint(&router, address, &origin, &cookie).await;
    let (shutdown, server) = serve(listener, router);
    let (status, mut socket) = upgrade(address, &origin, Some(&ticket), None).await;
    assert_eq!(status, 101);

    let message = Uuid::new_v4().to_string();
    send_json(
        &mut socket,
        dispatch("send", &thread, command.as_str(), &message, PROMPT),
    )
    .await;
    let actual = frame_json(&mut socket).await;
    let send_sequence = actual["exit"]["value"]["sequence"].as_u64().unwrap();
    assert_eq!(actual, ack("send", send_sequence));
    assert!(send_sequence > 2);
    timeout(Duration::from_secs(3), async {
        loop {
            match observer.status(&command).await.unwrap() {
                BoundAcpRouteStatus::Running {
                    prefix: Some(prefix),
                } if prefix == REPLY => break,
                BoundAcpRouteStatus::Running { .. } | BoundAcpRouteStatus::Unconfirmed => {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                other => panic!("expected exact active prefix; got {other:?}"),
            }
        }
    })
    .await
    .expect("synthetic active turn");

    let wrong = Uuid::new_v4().to_string();
    send_json(&mut socket, bare_stop("crossed", &thread, &wrong)).await;
    let rejected = frame_json(&mut socket).await;
    assert_eq!(rejected["requestId"], "crossed");
    assert_eq!(rejected["exit"]["_tag"], "Failure");
    assert_eq!(
        rejected["exit"]["cause"][0]["error"]["_tag"],
        "OrchestrationV2DispatchCommandError"
    );
    assert!(matches!(
        observer.status(&command).await.unwrap(),
        BoundAcpRouteStatus::Running { .. }
    ));

    // Structurally invalid Stop must not consume the authorized one-shot
    // operation or turn a caller-selected run into cancellation authority.
    let (status, mut malformed) = upgrade(address, &origin, Some(&malformed_ticket), None).await;
    assert_eq!(status, 101);
    let mut extra = bare_stop("extra", &thread, &stop);
    extra["payload"]["runId"] = json!(wrong);
    send_json(&mut malformed, extra).await;
    let (opcode, close) = read_frame(&mut malformed).await;
    assert_eq!(opcode, 8);
    assert_eq!(close.get(..2), Some(1008_u16.to_be_bytes().as_slice()));
    drop(malformed);
    assert!(matches!(
        observer.status(&command).await.unwrap(),
        BoundAcpRouteStatus::Running { .. }
    ));

    send_json(&mut socket, bare_stop("stop", &thread, &stop)).await;
    let actual = frame_json(&mut socket).await;
    let stop_sequence = actual["exit"]["value"]["sequence"].as_u64().unwrap();
    assert_eq!(actual, ack("stop", stop_sequence));
    assert!((send_sequence + 1..=9_007_199_254_740_991).contains(&stop_sequence));
    timeout(Duration::from_secs(3), async {
        loop {
            match observer.history(&command).await.unwrap() {
                BoundAcpNativeHistory::Interrupted => break,
                BoundAcpNativeHistory::Pending => {
                    tokio::time::sleep(Duration::from_millis(15)).await
                }
                other => panic!("expected durable interrupted one-turn history; got {other:?}"),
            }
        }
    })
    .await
    .expect("persisted provider interruption");

    send_json(&mut socket, bare_stop("replay-stop", &thread, &stop)).await;
    assert_eq!(
        frame_json(&mut socket).await,
        ack("replay-stop", stop_sequence)
    );
    send_json(&mut socket, open_thread("no-completed-projection", &thread)).await;
    assert_eq!(
        frame_json(&mut socket).await,
        unavailable_projection("no-completed-projection", &thread)
    );

    drop(observer);
    drop(socket);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    peer.await.unwrap();
    let proof = actor
        .await
        .unwrap()
        .expect("verified interrupted reopen after peer EOF");
    assert_eq!(proof.project(), &project);
    assert_eq!(proof.thread().as_str(), thread);
    assert_eq!(proof.commands().0, &command);
    assert_eq!(proof.commands().1.as_str(), stop);
    let (saved_stop, terminal) = proof.sequences();
    assert_eq!(saved_stop, stop_sequence);
    assert!(terminal > saved_stop);
}

fn bare_stop(id: &str, thread: &str, command: &str) -> Value {
    json!({"_tag":"Request","id":id,"tag":"orchestration.dispatchCommand","headers":[],
        "payload":{"type":"thread.stop","commandId":command,"threadId":thread}})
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

async fn run_peer(stream: DuplexStream, eof: oneshot::Sender<()>) {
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
    peer.write_frame(&Frame::Notification {
        method: "session/update".into(),
        params: Some(json!({"sessionId":NATIVE_SESSION,"update":{
            "sessionUpdate":"agent_message_chunk","messageId":"interrupted-fixture-prefix",
            "content":{"type":"text","text":REPLY}
        }})),
    })
    .await
    .unwrap();
    let Some(Frame::Notification { method, params }) = peer.read_frame().await.unwrap() else {
        panic!("expected exactly one synthetic session cancellation");
    };
    assert_eq!(method, "session/cancel");
    assert_eq!(params, Some(json!({"sessionId":NATIVE_SESSION})));
    peer.write_frame(&Frame::Notification {
        method: "session/update".into(),
        params: Some(json!({"sessionId":NATIVE_SESSION,"update":{
            "sessionUpdate":"state_update","state":"idle","stopReason":"cancelled"
        }})),
    })
    .await
    .unwrap();
    assert!(
        peer.read_frame().await.unwrap().is_none(),
        "Stop replay must not cause another prompt or cancellation"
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
        "GET /ws?orchestrationProtocol=2{suffix} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{cookie}\r\n"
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
