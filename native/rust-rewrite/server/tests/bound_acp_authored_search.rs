//! Real loopback authored Find and item reads over an exact retained ACP artifact.
//! The only ACP peer is injected duplex data; no provider process or credentials.

#![cfg(unix)]

use std::{net::SocketAddr, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, Response, StatusCode, header},
};
use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use t3_native_server::{
    acp_transport::{AcpTransport, Frame},
    auth::{BrowserAuth, routes},
    services::orch_engine::{
        bound_acp_app_handoff::{BoundAcpAppHost, provision_retained_bound_acp_app},
        bound_acp_owned_store::BoundAcpRetainedArtifact,
        bound_acp_retained_http::provision_retained_bound_acp_readonly,
        bound_acp_retained_snapshot::read_retained_bound_acp_completed_snapshot,
        ids::{CommandId, ProviderInstanceId, ThreadId},
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, split},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::LocalSet,
    time::timeout,
};
use tower::ServiceExt;
use uuid::Uuid;

const MODEL: &str = "authored-fixture-model";
const NATIVE_SESSION: &str = "authored-fixture-peer-session";
const PROMPT: &str = "Show the isolated fixture reply.";
const REPLY: &str = "A persisted résumé matches once.";
const QUERY: &str = "résumé";
const GET_ITEM: &str = "orchestration.getTurnItem";
const TICKET: &str = "/api/auth/websocket-ticket/rpc";
const HTTP_LIMIT: u64 = 16 * 1024;

#[tokio::test]
async fn exact_retained_authored_search_uses_one_use_original_transport_ticket() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise()),
    )
    .await
    .expect("retained authored Find deadline");
}

#[tokio::test]
async fn independent_retained_window_reads_the_actual_pair_without_any_writer() {
    timeout(
        Duration::from_secs(12),
        LocalSet::new().run_until(exercise_retained_window()),
    )
    .await
    .expect("retained window handoff deadline");
}

async fn exercise_retained_window() {
    // The active router, writer and ACP peer are all closed before returning.
    let (artifact, command, thread) = retain_fixture().await;
    let original = read_retained_bound_acp_completed_snapshot(&artifact, &command).unwrap();
    let items = original["projection"]["visibleTurnItems"]
        .as_array()
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["item"]["text"], PROMPT);
    assert_eq!(items[1]["item"]["text"], REPLY);
    let expected = json!({
        "projectId": original["projection"]["thread"]["projectId"],
        "threadId": thread.as_str(), "commandId": command.as_str(),
        "snapshotSequence": original["snapshotSequence"],
        "turns":[
            {"role":"user","messageId":items[0]["item"]["messageId"],"text":PROMPT},
            {"role":"assistant","messageId":items[1]["item"]["messageId"],"text":REPLY}
        ],
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut delivered = None;
    let router =
        provision_retained_bound_acp_readonly(address, artifact, command.clone(), |access| {
            assert!(delivered.replace(access).is_none());
            Ok(())
        })
        .unwrap();
    let access = delivered.expect("trusted retained read-only handoff");
    assert!(access.authorization().is_sensitive());
    assert_eq!(
        access.project.as_str(),
        expected["projectId"].as_str().unwrap()
    );
    assert_eq!(access.thread, thread);
    assert_eq!(access.command, command);
    assert_eq!(access.origin, format!("http://{address}"));
    let token = access.authorization().to_str().unwrap();
    let path = format!("/api/private-retained-acp/{thread}");
    let (stop, server) = serve(listener, router);

    for (method, route, origin, auth, code) in [
        ("GET", path.clone(), access.origin.as_str(), None, 403),
        (
            "GET",
            path.clone(),
            access.origin.as_str(),
            Some("Bearer invalid"),
            403,
        ),
        (
            "GET",
            format!("{path}?unused=1"),
            access.origin.as_str(),
            Some(token),
            403,
        ),
        (
            "GET",
            path.clone(),
            "http://elsewhere.invalid",
            Some(token),
            403,
        ),
        (
            "GET",
            format!("/api/private-retained-acp/{}", Uuid::new_v4()),
            access.origin.as_str(),
            Some(token),
            404,
        ),
        (
            "POST",
            path.clone(),
            access.origin.as_str(),
            Some(token),
            405,
        ),
        (
            "POST",
            "/bound-acp/send".to_owned(),
            access.origin.as_str(),
            Some(token),
            404,
        ),
    ] {
        let (status, _, bytes) = retained_http(address, method, &route, origin, auth).await;
        assert_eq!(status, code);
        assert!(!String::from_utf8_lossy(&bytes).contains(REPLY));
    }
    for _ in 0..2 {
        // Separate socket: the preceding read is not a live or resumable session.
        let (status, headers, bytes) =
            retained_http(address, "GET", &path, &access.origin, Some(token)).await;
        assert_eq!(status, 200);
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("cache-control: private, no-store")
        );
        assert!(!String::from_utf8_lossy(&bytes).contains(token));
        let actual: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(actual, expected);
    }
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

async fn retained_http(
    address: SocketAddr,
    method: &str,
    path: &str,
    origin: &str,
    authorization: Option<&str>,
) -> (u16, String, Vec<u8>) {
    let auth =
        authorization.map_or_else(String::new, |value| format!("Authorization: {value}\r\n"));
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket.write_all(format!(
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\n{auth}Connection: close\r\n\r\n"
    ).as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    socket.take(HTTP_LIMIT).read_to_end(&mut raw).await.unwrap();
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap();
    let headers = String::from_utf8(raw[..end].to_vec()).unwrap();
    let status = headers
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, headers, raw[end + 4..].to_vec())
}

async fn exercise() {
    let (artifact, command, thread) = retain_fixture().await;
    let other = CommandId::new(Uuid::new_v4().to_string());
    assert!(read_retained_bound_acp_completed_snapshot(&artifact, &other).is_err());
    let snapshot = read_retained_bound_acp_completed_snapshot(&artifact, &command).unwrap();
    let durable = snapshot["projection"]["turnItems"].as_array().unwrap();
    let [saved_user, saved_assistant] = durable.as_slice() else {
        panic!("expected one persisted user item and one final assistant item");
    };
    assert_eq!(saved_user["type"], "user_message");
    assert_eq!(saved_user["text"], PROMPT);
    assert_eq!(saved_assistant["type"], "assistant_message");
    assert_eq!(saved_assistant["text"], REPLY);
    for item in durable {
        assert_eq!(item["threadId"], thread.as_str());
        assert!(item["id"].as_str().is_some_and(|id| !id.is_empty()));
    }
    let expected = &snapshot["projection"]["visibleTurnItems"][1]["item"];
    assert_eq!(expected, saved_assistant);
    assert_eq!(expected["type"], "assistant_message");
    assert_eq!(expected["text"], REPLY);
    let entry_id = expected["messageId"].as_str().unwrap();
    let run_id = expected["runId"].as_str().unwrap();
    let sequence = snapshot["snapshotSequence"].as_u64().unwrap();
    assert!(sequence > 0);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let authored = BrowserAuth::new(address, Uuid::new_v4(), Some(&nonce))
        .unwrap()
        .with_retained_authored_search(artifact, command)
        .unwrap();
    let router = routes(authored);
    let anonymous = browser_post(&router, address, &origin, TICKET, None, None).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    let cookie = sign_in(&router, address, &origin, &nonce).await;
    let fixture = browser_post(
        &router,
        address,
        &origin,
        "/api/auth/websocket-ticket/search-fixture",
        Some(&cookie),
        None,
    )
    .await;
    assert_eq!(fixture.status(), StatusCode::NOT_FOUND);
    let ticket = mint(&router, address, &origin, &cookie).await;
    let sibling_ticket = mint(&router, address, &origin, &cookie).await;
    let user_ticket = mint(&router, address, &origin, &cookie).await;
    let assistant_ticket = mint(&router, address, &origin, &cookie).await;
    let missing_ticket = mint(&router, address, &origin, &cookie).await;
    let crossed_ticket = mint(&router, address, &origin, &cookie).await;

    // A fresh non-opted listener may serve original RPC, but must not accept
    // an authored ticket or consult the retained scratch artifact.
    let default_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let default_address = default_listener.local_addr().unwrap();
    let default_origin = format!("http://{default_address}");
    let default_nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let default_auth =
        BrowserAuth::new(default_address, Uuid::new_v4(), Some(&default_nonce)).unwrap();
    let default_router = routes(default_auth);
    let default_cookie = sign_in(
        &default_router,
        default_address,
        &default_origin,
        &default_nonce,
    )
    .await;
    let default_ticket = mint(
        &default_router,
        default_address,
        &default_origin,
        &default_cookie,
    )
    .await;
    let (stop_default, default_job) = serve(default_listener, default_router);
    assert_eq!(
        upgrade(default_address, &default_origin, &ticket).await.0,
        401
    );
    let (code, mut unscoped) = upgrade(default_address, &default_origin, &default_ticket).await;
    assert_eq!(code, 101);
    send_json(
        &mut unscoped,
        item_request(
            "default-denied",
            thread.as_str(),
            saved_user["id"].as_str().unwrap(),
            None,
        ),
    )
    .await;
    let (opcode, close) = read_frame(&mut unscoped).await;
    assert_eq!(opcode, 8);
    assert_eq!(close.get(..2), Some(1008_u16.to_be_bytes().as_slice()));
    drop(unscoped);
    stop_default.send(()).unwrap();
    default_job.await.unwrap().unwrap();

    let (shutdown, server) = serve(listener, router);
    let fake_ticket = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    assert_eq!(upgrade(address, &origin, &fake_ticket).await.0, 401);
    assert_eq!(
        upgrade(address, "http://foreign.invalid", &ticket).await.0,
        403
    );
    let (status, mut socket) = upgrade(address, &origin, &ticket).await;
    assert_eq!(status, 101);
    assert_eq!(upgrade(address, &origin, &ticket).await.0, 401);

    send_json(&mut socket, search_request("owned-find", thread.as_str())).await;
    let first = frame_json(&mut socket).await;
    let hit = json!({"entryId":entry_id,"runId":run_id,"occurrence":0});
    assert_eq!(
        first,
        json!({
            "_tag":"Chunk","requestId":"owned-find","values":[{
                "complete":false,"snapshotSequence":sequence,"totalMatches":1,"activeIndex":0,"match":hit,
            }]
        })
    );
    let ack = json!({"_tag":"Ack","requestId":"owned-find"});
    send_json(&mut socket, ack.clone()).await;
    let completion = frame_json(&mut socket).await;
    assert_eq!(completion["_tag"], "Chunk");
    assert_eq!(completion["requestId"], "owned-find");
    let done = &completion["values"][0];
    assert_eq!(done["snapshotSequence"], sequence);
    assert_eq!(done["totalMatches"], 1);
    assert_eq!(done["activeIndex"], 0);
    assert_eq!(done["match"], hit);
    assert_eq!(
        done["navigation"],
        json!([{"entryId":entry_id,"runId":run_id,"count":1,"startIndex":0}])
    );
    send_json(&mut socket, ack).await;
    assert_eq!(
        frame_json(&mut socket).await,
        json!({
            "_tag":"Exit","requestId":"owned-find","exit":{"_tag":"Success","value":null}
        })
    );
    assert_eq!(read_frame(&mut socket).await.0, 8);
    drop(socket);

    let (status, mut sibling) = upgrade(address, &origin, &sibling_ticket).await;
    assert_eq!(status, 101);
    send_json(
        &mut sibling,
        search_request("wrong-thread", &Uuid::new_v4().to_string()),
    )
    .await;
    assert_eq!(
        frame_json(&mut sibling).await,
        json!({
            "_tag":"Exit","requestId":"wrong-thread","exit":{"_tag":"Failure","cause":[{
                "_tag":"Fail","error":{"_tag":"OrchestrationV2SearchThreadError","cause":"Thread not found"}
            }]}
        })
    );
    assert_eq!(read_frame(&mut sibling).await.0, 8);
    drop(sibling);

    // This optional exact-wire evidence contains only freshly generated test
    // item data. No credential, transport header, path, or nonce is captured.
    let mut witness = (std::env::var("T3_TEST_PINNED_TURN_ITEM_WITNESS").as_deref() == Ok("1"))
        .then(|| Vec::with_capacity(3));
    for (ticket, id, wanted, revision, label) in [
        (
            &user_ticket,
            saved_user["id"].as_str().unwrap(),
            saved_user,
            None,
            "saved-user",
        ),
        (
            &assistant_ticket,
            saved_assistant["id"].as_str().unwrap(),
            saved_assistant,
            Some("ignored-client-cache-marker"),
            "saved-assistant",
        ),
    ] {
        let (status, mut socket) = upgrade(address, &origin, ticket).await;
        assert_eq!(status, 101);
        let request = item_request(label, thread.as_str(), id, revision);
        send_json(&mut socket, request.clone()).await;
        let reply = frame_json(&mut socket).await;
        assert_eq!(
            reply,
            json!({
                "_tag":"Exit", "requestId":label,
                "exit":{"_tag":"Success","value":{"item":wanted}},
            })
        );
        if let Some(witness) = &mut witness {
            witness.push(json!({"input":request["payload"],"result":reply["exit"]["value"]}));
        }
        // Unary replies cannot be followed by a second request on this
        // socket, and the consumed ticket cannot open another socket.
        assert_eq!(read_frame(&mut socket).await.0, 8);
        assert_eq!(upgrade(address, &origin, ticket).await.0, 401);
    }
    let (status, mut missing) = upgrade(address, &origin, &missing_ticket).await;
    assert_eq!(status, 101);
    let request = item_request(
        "missing-item",
        thread.as_str(),
        &Uuid::new_v4().to_string(),
        Some("also-ignored"),
    );
    send_json(&mut missing, request.clone()).await;
    let reply = frame_json(&mut missing).await;
    assert_eq!(
        reply,
        json!({
            "_tag":"Exit","requestId":"missing-item","exit":{"_tag":"Success","value":{"item":null}},
        })
    );
    if let Some(witness) = &mut witness {
        witness.push(json!({"input":request["payload"],"result":reply["exit"]["value"]}));
    }
    assert_eq!(read_frame(&mut missing).await.0, 8);
    drop(missing);

    let crossed = Uuid::new_v4().to_string();
    let (status, mut wrong) = upgrade(address, &origin, &crossed_ticket).await;
    assert_eq!(status, 101);
    let request = item_request(
        "crossed-item",
        &crossed,
        saved_assistant["id"].as_str().unwrap(),
        None,
    );
    send_json(&mut wrong, request.clone()).await;
    let reply = frame_json(&mut wrong).await;
    assert_eq!(
        reply,
        json!({
            "_tag":"Exit","requestId":"crossed-item","exit":{"_tag":"Failure","cause":[{
                "_tag":"Fail","error":{
                    "_tag":"OrchestrationV2GetThreadProjectionError",
                    "threadId":crossed,"message":"Failed to load turn item",
                },
            }]},
        })
    );
    assert_eq!(read_frame(&mut wrong).await.0, 8);
    drop(wrong);
    shutdown.send(()).unwrap();
    server.await.unwrap().unwrap();
    if let Some(success) = witness {
        println!(
            "T3_PINNED_TURN_ITEM_WITNESS {}",
            json!({
                "success":success,
                "failure":{"input":request["payload"],"error":reply["exit"]["cause"][0]["error"]},
            }),
        );
    }
}

async fn retain_fixture() -> (BoundAcpRetainedArtifact, CommandId, ThreadId) {
    // This provisioning and Send use the private router directly. Only the
    // subsequent authored Find upgrade needs a real loopback connection.
    let reserve = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reserve.local_addr().unwrap();
    let (wire, peer) = duplex(4096);
    let (finish, gate) = oneshot::channel();
    let peer = tokio::spawn(run_peer(peer, gate));
    let mut handed = None;
    let (router, owner) = provision_retained_bound_acp_app(
        BoundAcpAppHost {
            bind: address,
            instance: ProviderInstanceId::new("authored-fixture"),
            model: MODEL.to_owned(),
        },
        wire,
        |access| {
            handed = Some(access);
            Ok(())
        },
    )
    .await
    .unwrap();
    let access = handed.expect("trusted ACP capability");
    let actor = tokio::task::spawn_local(owner);
    let private = |method: &str, path: &str| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, address.to_string())
            .header(header::ORIGIN, access.origin.as_str())
            .header(header::AUTHORIZATION, access.authorization().clone())
    };
    let send = private("POST", "/bound-acp/send")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"commandId":access.command.as_str(),"text":PROMPT}).to_string(),
        ))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(send).await.unwrap().status(),
        StatusCode::OK
    );
    finish.send(()).unwrap();
    let path = format!("/bound-acp/{}/status", access.command);
    loop {
        let result = router
            .clone()
            .oneshot(private("GET", &path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        let body = axum::body::to_bytes(result.into_body(), 4096)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        match value["phase"].as_str() {
            Some("completed") => {
                assert_eq!(value["text"], REPLY);
                break;
            }
            Some("running") => tokio::time::sleep(Duration::from_millis(10)).await,
            _ => panic!("unexpected retained fixture phase"),
        }
    }
    drop(router);
    drop(reserve);
    let artifact = actor
        .await
        .unwrap()
        .expect("retired-clean completed artifact");
    peer.await.unwrap();
    (artifact, access.command, access.thread)
}

async fn run_peer(stream: DuplexStream, gate: oneshot::Receiver<()>) {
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
    gate.await.unwrap();
    for update in [
        json!({"sessionUpdate":"agent_message_chunk","messageId":"authored-fixture-reply","content":{"type":"text","text":REPLY}}),
        json!({"sessionUpdate":"state_update","state":"idle","stopReason":"end_turn"}),
    ] {
        peer.write_frame(&Frame::Notification {
            method: "session/update".to_owned(),
            params: Some(json!({"sessionId":NATIVE_SESSION,"update":update})),
        })
        .await
        .unwrap();
    }
    assert!(
        peer.read_frame().await.unwrap().is_none(),
        "the artifact must not cause another ACP request"
    );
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

async fn upgrade(address: SocketAddr, origin: &str, ticket: &str) -> (u16, BufReader<TcpStream>) {
    let mut tcp = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "GET /ws?orchestrationProtocol=2&wsTicket={ticket} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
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

fn search_request(id: &str, thread: &str) -> Value {
    json!({"_tag":"Request","id":id,"tag":"orchestration.searchThreadStream",
        "payload":{"threadId":thread,"query":QUERY,"theme":"dark","skills":[]}})
}

fn item_request(request_id: &str, thread_id: &str, item_id: &str, revision: Option<&str>) -> Value {
    let mut payload = json!({"threadId":thread_id,"itemId":item_id});
    if let Some(revision) = revision {
        payload["revision"] = json!(revision);
    }
    json!({"_tag":"Request","id":request_id,"tag":GET_ITEM,"payload":payload,"headers":[]})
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
    assert!(length <= 4096);
    let mut body = vec![0; length];
    socket.read_exact(&mut body).await.unwrap();
    (header[0] & 0x0f, body)
}

async fn frame_json(socket: &mut BufReader<TcpStream>) -> Value {
    let (opcode, frame) = read_frame(socket).await;
    assert_eq!(opcode, 1);
    serde_json::from_slice(&frame).unwrap()
}
