//! Real signed WebSocket acceptance for durable incremental assistant items.
//! The peer and database are generated and isolated to this test.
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
        bound_acp_app_handoff::provision_generated_original_literal_dispatch, ids::ThreadId,
    },
};

const TICKET: &str = "/api/auth/websocket-ticket/rpc";
const HTTP_LIMIT: u64 = 16 * 1024;
const REPLAY_FRAME_LIMIT: usize = 256 * 1024;
const MODEL: &str = "inert-dormant-model";
const NATIVE_SESSION: &str = "signed-original-stream-peer";
const PROMPT: &str = "Watch the signed original thread.";
// Preserve literal tabs/newlines, Unicode and spaces in the durable text.
const FIRST: &str = "First stage:\tα.\n";
const SECOND: &str = "  Second stage: β.\n";
const REPLY: &str = "First stage:\tα.\n  Second stage: β.\n";

#[tokio::test]
async fn signed_literal_replay_commits_two_live_revisions_then_promotes_the_same_item() {
    timeout(
        Duration::from_secs(15),
        LocalSet::new().run_until(exercise(false)),
    )
    .await
    .expect("bounded signed literal replay");
}

#[tokio::test]
async fn signed_literal_stop_closes_the_exact_committed_prefix_once() {
    timeout(
        Duration::from_secs(15),
        LocalSet::new().run_until(exercise(true)),
    )
    .await
    .expect("bounded signed literal Stop");
}

async fn exercise(stoppable: bool) {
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
        stoppable,
        eof,
    ));
    let (owner, scope, actor) =
        provision_generated_original_literal_dispatch(address, stream, closed, stoppable)
            .await
            .unwrap();
    let thread = scope.thread().clone();
    let command = scope.command().as_str().to_owned();
    let stop = scope.stop_command().map(|id| id.as_str().to_owned());
    assert_eq!(stop.is_some(), stoppable);
    let observer = owner.clone();
    let actor = spawn_local(actor);
    let auth = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce))
        .unwrap()
        .with_private_original_bound_dispatch(owner, scope)
        .unwrap();
    let router = routes(auth);
    let cookie = sign_in(&router, address, &origin, &nonce).await;
    let ticket = mint(&router, address, &origin, &cookie).await;
    let response = router
        .clone()
        .oneshot(
            Request::get("/api/orchestration/shell")
                .header(header::HOST, address.to_string())
                .header(header::ORIGIN, &origin)
                .header(header::COOKIE, &cookie)
                .header("x-t3-orchestration-protocol", "2")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), HTTP_LIMIT as usize)
        .await
        .unwrap();
    let shell: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(shell["threads"][0]["id"], thread.as_str());
    let initial = shell["snapshotSequence"].as_u64().unwrap();
    let (shutdown, server) = serve(listener, router);
    let (status, mut socket) = upgrade(address, &origin, Some(&ticket), None).await;
    assert_eq!(status, 101);
    send_json(
        &mut socket,
        json!({"_tag":"Request","id":"live","tag":"orchestration.subscribeThread","headers":[],
            "payload":{"threadId":thread.as_str(),"afterSequence":initial,"requestCompletionMarker":true}}),
    )
    .await;
    assert_eq!(
        frame_json(&mut socket).await,
        json!({"_tag":"Chunk","requestId":"live","values":[{"kind":"synchronized"}]})
    );
    ack_chunk(&mut socket).await;

    let message = Uuid::new_v4().to_string();
    send_json(
        &mut socket,
        dispatch("send", thread.as_str(), &command, &message, PROMPT),
    )
    .await;
    let receipt = frame_json(&mut socket).await;
    assert_eq!(receipt["_tag"], "Exit");
    assert_eq!(receipt["requestId"], "send");
    assert_eq!(receipt["exit"]["_tag"], "Success");
    let send_sequence = receipt["exit"]["value"]["sequence"].as_u64().unwrap();
    assert!(send_sequence > initial);

    let mut cursor = initial;
    first.send(()).unwrap();
    let (first_seq, first_item) =
        next_assistant(&mut socket, &observer, &thread, &mut cursor, "first").await;
    assert!(first_seq > send_sequence);
    assert_running(&first_item, FIRST);
    let item_id = first_item["id"].as_str().expect("stable assistant item id");
    let message_id = first_item["messageId"].as_str().expect("stable message id");
    assert_eq!(first_item["ordinal"], 2);

    if let Some(stop) = stop {
        // Do not send the natural-completion gate. The peer waits for an
        // actual cancellation only after its prefix is in durable replay.
        let stop_request = |id| {
            json!({
                "_tag":"Request","id":id,"tag":"orchestration.dispatchCommand","headers":[],
                "payload":{"type":"thread.stop","commandId":stop,"threadId":thread.as_str()}
            })
        };
        send_json(&mut socket, stop_request("stop")).await;
        let receipt = frame_json(&mut socket).await;
        let stop_sequence = receipt["exit"]["value"]["sequence"].as_u64().unwrap();
        assert_eq!(receipt, stop_receipt("stop", stop_sequence));
        assert!(stop_sequence > first_seq);
        let mut stopped = None;
        let mut requested = None;
        let mut settled = None;
        for _ in 0..12 {
            let rows = next_committed(&mut socket, &observer, &thread, &mut cursor).await;
            for (seq, event) in rows {
                if event["type"] != "turn-item.updated" {
                    continue;
                }
                let item = &event["payload"];
                match item["type"].as_str() {
                    Some("assistant_message") => {
                        assert!(stopped.replace((seq, item.clone())).is_none())
                    }
                    Some("run_interrupt_request") => {
                        assert!(requested.replace((seq, item.clone())).is_none())
                    }
                    Some("run_interrupt_result") => {
                        assert!(settled.replace((seq, item.clone())).is_none())
                    }
                    _ => (),
                }
            }
            if settled.is_some() {
                break;
            }
        }
        let (closed_seq, closed_item) = stopped.expect("committed interrupted prefix closure");
        let (request_seq, request) = requested.expect("committed interrupt request");
        let (result_seq, result) = settled.expect("committed interrupted result");
        assert!(stop_sequence >= request_seq && request_seq > first_seq);
        assert!(result_seq > closed_seq && closed_seq > stop_sequence);
        assert_eq!(closed_item["id"], item_id);
        assert_eq!(closed_item["messageId"], message_id);
        assert_eq!(closed_item["ordinal"], first_item["ordinal"]);
        assert_eq!(closed_item["startedAt"], first_item["startedAt"]);
        assert_eq!(closed_item["text"], FIRST);
        assert_eq!(closed_item["streaming"], false);
        assert_eq!(closed_item["status"], "completed");
        assert!(
            closed_item.get("phase").is_none(),
            "interrupted text is not a final answer"
        );
        assert!(closed_item["completedAt"].as_str().is_some());
        assert_eq!(result["status"], "interrupted");
        assert_eq!(result["parentItemId"], request["id"]);
        assert_eq!(result["runId"], first_item["runId"]);
        assert_eq!(result["nodeId"], first_item["nodeId"]);
        send_json(&mut socket, stop_request("replayed-stop")).await;
        // Additional real committed tail rows may have been queued between
        // the result and this receipt; accept only independently read rows.
        loop {
            let frame = frame_json(&mut socket).await;
            if frame["_tag"] == "Exit" {
                assert_eq!(frame, stop_receipt("replayed-stop", stop_sequence));
                break;
            }
            verify_committed_frame(frame, &observer, &thread, &mut cursor).await;
            ack_chunk(&mut socket).await;
        }
    } else {
        second.send(()).unwrap();
        let (second_seq, second_item) =
            next_assistant(&mut socket, &observer, &thread, &mut cursor, "second").await;
        assert!(second_seq > first_seq);
        assert_running(&second_item, REPLY);
        assert_eq!(second_item["id"], item_id);
        assert_eq!(second_item["messageId"], message_id);
        assert_eq!(second_item["ordinal"], first_item["ordinal"]);
        assert_eq!(second_item["startedAt"], first_item["startedAt"]);

        // The peer cannot emit its terminal update until both *durable* running
        // revisions above were observed and independently reread from SQLite.
        finish.send(()).unwrap();
        let (final_seq, final_item) =
            next_assistant(&mut socket, &observer, &thread, &mut cursor, "final").await;
        assert!(final_seq > second_seq);
        assert_eq!(final_item["id"], item_id);
        assert_eq!(final_item["messageId"], message_id);
        assert_eq!(final_item["ordinal"], first_item["ordinal"]);
        assert_eq!(final_item["startedAt"], first_item["startedAt"]);
        assert_eq!(final_item["text"], REPLY);
        assert_eq!(final_item["status"], "completed");
        assert_eq!(final_item["streaming"], false);
        assert_eq!(final_item["phase"], "final_answer");
        assert!(final_item["completedAt"].as_str().is_some());
    }

    drop(observer);
    drop(socket);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    peer.await.unwrap();
    let retired = actor.await.unwrap();
    if !stoppable {
        assert_eq!(retired.unwrap().turn().reply, REPLY);
    }
}

fn stop_receipt(id: &str, sequence: u64) -> Value {
    json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":{"sequence":sequence}}})
}

fn assert_running(item: &Value, expected: &str) {
    assert_eq!(item["streaming"], true);
    assert_eq!(item["status"], "running");
    assert_eq!(item["completedAt"], Value::Null);
    assert!(item.get("phase").is_none());
    assert_eq!(item["text"], expected);
}

async fn ack_chunk(socket: &mut BufReader<TcpStream>) {
    send_json(socket, json!({"_tag":"Ack","requestId":"live"})).await;
}

/// Insist every event in each chunk matches an independent committed read
/// starting at the previously observed cursor. Neither an unsupported typed
/// Exit nor silently omitted intermediary rows can satisfy this test.
async fn next_assistant(
    socket: &mut BufReader<TcpStream>,
    owner: &BoundAcpOwner,
    thread: &ThreadId,
    cursor: &mut u64,
    stage: &str,
) -> (u64, Value) {
    timeout(Duration::from_secs(4), async {
        for _ in 0..12 {
            let rows = next_committed(socket, owner, thread, cursor).await;
            let mut item = None;
            for (sequence, row) in rows {
                if row["type"] == "turn-item.updated"
                    && row["payload"]["type"] == "assistant_message"
                {
                    assert!(
                        item.is_none(),
                        "peer gates bound the chunk to at most one assistant revision"
                    );
                    item = Some((sequence, row["payload"].clone()));
                }
            }
            if let Some(item) = item {
                return item;
            }
        }
        panic!("no durable assistant item in signed replay")
    })
    .await
    .unwrap_or_else(|_| {
        panic!("signed replay did not deliver {stage} durable revision at cursor {cursor}")
    })
}

async fn next_committed(
    socket: &mut BufReader<TcpStream>,
    owner: &BoundAcpOwner,
    thread: &ThreadId,
    cursor: &mut u64,
) -> Vec<(u64, Value)> {
    let frame = frame_json(socket).await;
    let rows = verify_committed_frame(frame, owner, thread, cursor).await;
    ack_chunk(socket).await;
    rows
}

async fn verify_committed_frame(
    frame: Value,
    owner: &BoundAcpOwner,
    thread: &ThreadId,
    cursor: &mut u64,
) -> Vec<(u64, Value)> {
    assert_eq!(
        frame["_tag"], "Chunk",
        "replay refused a live committed page: {frame}"
    );
    assert_eq!(frame["requestId"], "live");
    let wire = frame["values"].as_array().unwrap();
    assert!(!wire.is_empty());
    let (stored, _) = owner.original_replay(thread, *cursor).await.unwrap();
    assert!(stored.len() >= wire.len());
    let mut rows = Vec::with_capacity(wire.len());
    for (row, committed) in wire.iter().zip(stored.iter()) {
        assert_eq!(row["kind"], "event");
        let sequence = row["sequence"].as_u64().unwrap();
        assert!(sequence > *cursor);
        assert_eq!(sequence, committed.sequence);
        assert_eq!(row["event"], committed.event.to_wire());
        assert_eq!(row["event"]["threadId"], thread.as_str());
        *cursor = sequence;
        rows.push((sequence, row["event"].clone()));
    }
    rows
}

fn dispatch(id: &str, thread: &str, command: &str, message: &str, text: &str) -> Value {
    json!({
        "_tag":"Request","id":id,"tag":"orchestration.dispatchCommand","headers":[],
        "payload":{"type":"message.dispatch","commandId":command,
            "threadId":thread,"messageId":message,"createdBy":"user","creationSource":"web",
            "text":text,"attachments":[],"dispatchMode":{"type":"start_immediately"}}
    })
}

async fn run_peer(
    stream: DuplexStream,
    first: oneshot::Receiver<()>,
    second: oneshot::Receiver<()>,
    terminal: oneshot::Receiver<()>,
    stoppable: bool,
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
    let chunks = if stoppable {
        vec![(first, FIRST)]
    } else {
        vec![(first, FIRST), (second, SECOND)]
    };
    for (gate, text) in chunks {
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
    let reason = if stoppable {
        let Some(Frame::Notification { method, params }) = peer.read_frame().await.unwrap() else {
            panic!("expected the exact synthetic session cancellation");
        };
        assert_eq!(method, "session/cancel");
        assert_eq!(params, Some(json!({"sessionId":NATIVE_SESSION})));
        "cancelled"
    } else {
        terminal.await.unwrap();
        "end_turn"
    };
    peer.write_frame(&Frame::Notification {
        method: "session/update".to_owned(),
        params: Some(json!({"sessionId":NATIVE_SESSION,"update":{
            "sessionUpdate":"state_update","state":"idle","stopReason":reason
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
        127 => {
            let mut raw = [0_u8; 8];
            socket.read_exact(&mut raw).await.unwrap();
            usize::try_from(u64::from_be_bytes(raw)).expect("bounded WebSocket frame length")
        }
        length => usize::from(length),
    };
    assert!(length <= REPLAY_FRAME_LIMIT);
    let mut body = vec![0; length];
    socket.read_exact(&mut body).await.unwrap();
    (header[0] & 0x0f, body)
}

async fn frame_json(socket: &mut BufReader<TcpStream>) -> Value {
    let (opcode, frame) = read_frame(socket).await;
    assert_eq!(opcode, 1);
    serde_json::from_slice(&frame).unwrap()
}
