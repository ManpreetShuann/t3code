//! Opt-in process acceptance for the packaged Linux phased renderer example.
//! Build the example, then set `T3_PRIVATE_PHASED_RENDERER_EXAMPLE` to its
//! absolute binary path and run this ignored test explicitly.

#![cfg(target_os = "linux")]

use std::{net::SocketAddr, path::PathBuf, process::Stdio, time::Duration};

use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
    time::timeout,
};
use uuid::Uuid;

const ADDRESS_CAP: usize = 16 * 1024;
const FRAME_CAP: usize = 64 * 1024;
const INDEX: &str =
    "<!doctype html><script type=\"module\" src=\"/assets/main-Abcd1234.js\"></script>";
const SCRIPT: &str = "export const composed = true;";
const PROMPT: &str = "Send on the signed original socket.";
const REPLY: &str = "This reply belongs to the signed original command.";
type Socket = BufReader<TcpStream>;

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires an already-built phased_renderer_session example"]
async fn actual_phased_renderer_serves_build_and_reopens_signed_saved_turn() {
    timeout(Duration::from_secs(24), exercise(false))
        .await
        .expect("packaged phased renderer smoke completed within its deadline");
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires an already-built phased_renderer_session example"]
async fn actual_phased_renderer_discards_stopped_reply_and_reopens() {
    timeout(Duration::from_secs(24), exercise(true))
        .await
        .expect("packaged stopped renderer smoke completed within its deadline");
}

async fn exercise(discarded_stop: bool) {
    let binary = PathBuf::from(
        std::env::var_os("T3_PRIVATE_PHASED_RENDERER_EXAMPLE")
            .expect("point the test at the built phased_renderer_session example"),
    );
    assert!(binary.is_absolute() && binary.is_file());
    assert_eq!(
        binary.file_name().and_then(|s| s.to_str()),
        Some("phased_renderer_session")
    );

    let dist = tempfile::tempdir().unwrap();
    std::fs::create_dir(dist.path().join(".vite")).unwrap();
    std::fs::create_dir(dist.path().join("assets")).unwrap();
    std::fs::write(dist.path().join("index.html"), INDEX).unwrap();
    std::fs::write(dist.path().join("assets/main-Abcd1234.js"), SCRIPT).unwrap();
    std::fs::write(
        dist.path().join(".vite/manifest.json"),
        r#"{"index.html":{"file":"assets/main-Abcd1234.js"}}"#,
    )
    .unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut command = Command::new(binary);
    command.arg("--renderer-dist").arg(dist.path());
    if discarded_stop {
        command.arg("--discarded-stop");
    }
    let mut child = command
        .env_clear()
        .env("T3_NATIVE_DESKTOP_BOOTSTRAP", &nonce)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("run the explicit opt-in example");
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let ready = json_line(&mut stdout).await;
    assert_eq!(ready.as_object().unwrap().len(), 7);
    assert_eq!(ready["event"], "ready");
    let origin = ready["origin"].as_str().unwrap();
    let address: SocketAddr = origin.strip_prefix("http://").unwrap().parse().unwrap();
    assert_eq!(address.ip(), std::net::Ipv4Addr::LOCALHOST);
    assert_ne!(address.port(), 0);
    assert_eq!(origin, format!("http://{address}"));
    for field in ["projectId", "threadId", "createCommandId", "instanceId"] {
        assert!(ready[field].as_str().is_some_and(|id| !id.is_empty()));
    }

    for (path, mime, expected) in [
        ("/", "text/html; charset=utf-8", INDEX),
        (
            "/assets/main-Abcd1234.js",
            "text/javascript; charset=utf-8",
            SCRIPT,
        ),
    ] {
        let socket = connect(address, &format!(
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nAccept: text/html\r\n\r\n"
        )).await;
        let (status, headers, bytes) = response(socket).await;
        assert_eq!(status, 200);
        assert_eq!(header(&headers, "content-type"), Some(mime));
        assert_eq!(header(&headers, "x-content-type-options"), Some("nosniff"));
        assert_eq!(bytes, expected.as_bytes());
    }

    let (status, headers, _) = post(
        address,
        "/api/auth/browser-session",
        origin,
        None,
        &json!({ "credential": nonce }).to_string(),
    )
    .await;
    assert_eq!(status, 200);
    let set_cookie = header(&headers, "set-cookie").unwrap();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap();
    assert!(cookie.is_ascii() && !cookie.contains(['\r', '\n']));
    let (unsigned, _, _) = post(address, "/api/auth/websocket-ticket/rpc", origin, None, "").await;
    assert_eq!(unsigned, 401);
    let first_ticket = mint(address, origin, cookie).await;
    let (status, mut create_socket) = upgrade(address, origin, Some(&first_ticket), None).await;
    assert_eq!(status, 101);
    assert!(matches!(
        upgrade(address, origin, Some(&first_ticket), None).await.0,
        401 | 403
    ));

    assert_server_probe(&mut create_socket, "probe-create").await;
    let created = rpc(&mut create_socket, json!({
        "_tag":"Request", "id":"create", "tag":"orchestration.dispatchCommand", "headers":[],
        "payload":{"type":"thread.create", "projectId":ready["projectId"], "threadId":ready["threadId"],
            "commandId":ready["createCommandId"], "title":"Packaged phased renderer smoke",
            "createdBy":"user", "creationSource":"web", "runtimeMode":"approval-required",
            "interactionMode":"default", "branch":null, "worktreePath":null,
            "modelSelection":{"instanceId":ready["instanceId"],"model":ready["model"]}}
    })).await;
    let created_seq = assert_ack(&created, "create");
    write_frame(&mut create_socket, 8, &1000_u16.to_be_bytes()).await;
    drop(create_socket);
    signal_child(&child, Signal::USR1);
    let bound = json_line(&mut stdout).await;
    assert_eq!(
        bound.as_object().unwrap().len(),
        if discarded_stop { 3 } else { 2 }
    );
    assert_eq!(bound["event"], "bound");
    let send_id = bound["sendCommandId"].as_str().unwrap();
    assert_ne!(send_id, ready["createCommandId"].as_str().unwrap());

    let fresh = mint(address, origin, cookie).await;
    assert_ne!(fresh, first_ticket);
    let (status, mut socket) = upgrade(address, origin, Some(&fresh), None).await;
    assert_eq!(status, 101);
    assert_server_probe(&mut socket, "probe-bound").await;
    let thread = ready["threadId"].as_str().unwrap();
    let message = Uuid::new_v4().to_string();
    let sent = rpc(
        &mut socket,
        json!({
            "_tag":"Request", "id":"send", "tag":"orchestration.dispatchCommand", "headers":[],
            "payload":{"type":"message.dispatch", "commandId":send_id, "threadId":thread,
                "messageId":message, "createdBy":"user", "creationSource":"web",
                "text":PROMPT, "attachments":[], "dispatchMode":{"type":"start_immediately"}}
        }),
    )
    .await;
    let sent_seq = assert_ack(&sent, "send");
    assert!(sent_seq > created_seq);

    let foreign = rpc(&mut socket, read_request("foreign", "unowned-thread")).await;
    assert_eq!(foreign["requestId"], "foreign");
    assert_eq!(foreign["exit"]["_tag"], "Failure");
    if discarded_stop {
        let stop_id = bound["stopCommandId"].as_str().unwrap();
        assert_ne!(stop_id, send_id);
        assert_ne!(stop_id, ready["createCommandId"].as_str().unwrap());
        let stop = |id| {
            json!({
                "_tag":"Request", "id":id, "tag":"orchestration.dispatchCommand", "headers":[],
                "payload":{"type":"thread.stop", "commandId":stop_id, "threadId":thread}
            })
        };
        let stopped = rpc(&mut socket, stop("stop")).await;
        let stop_seq = assert_ack(&stopped, "stop");
        assert!(stop_seq > sent_seq);
        assert_eq!(
            assert_ack(&rpc(&mut socket, stop("stop-replay")).await, "stop-replay"),
            stop_seq
        );
        let interrupted = rpc(&mut socket, read_request("interrupted", thread)).await;
        assert_eq!(interrupted["requestId"], "interrupted");
        assert_eq!(interrupted["exit"]["_tag"], "Failure");
        assert!(
            !interrupted
                .to_string()
                .contains("This provisional reply must be discarded after Stop.")
        );
    } else {
        let projection = timeout(Duration::from_secs(5), async {
            loop {
                let frame = rpc(&mut socket, read_request("saved", thread)).await;
                assert_eq!(frame["requestId"], "saved");
                if frame["exit"]["_tag"] == "Success" {
                    return frame["exit"]["value"].clone();
                }
                assert_eq!(frame["exit"]["_tag"], "Failure");
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("actual saved reply through the scoped RPC");
        assert_eq!(projection["thread"]["id"], thread);
        assert_eq!(projection["messages"][0]["id"], message);
        assert_eq!(projection["messages"][0]["text"], PROMPT);
        assert_eq!(projection["messages"][1]["text"], REPLY);
    }

    write_frame(&mut socket, 8, &1000_u16.to_be_bytes()).await;
    drop(socket);
    signal_child(&child, Signal::INT);
    let completed = json_line(&mut stdout).await;
    assert_eq!(
        completed,
        if discarded_stop {
            // This distinct result requires the runner's typed stopped SQLite
            // reopen proof, which checks that only the user message persisted.
            json!({"event":"completed","threadId":thread,"reopened":true,"stopped":true})
        } else {
            json!({"event":"completed","threadId":thread,"reopened":true})
        }
    );
    assert!(child.wait().await.unwrap().success());
    let mut tail = [0_u8; 1];
    assert_eq!(stdout.read(&mut tail).await.unwrap(), 0);
}

fn signal_child(child: &Child, signal: Signal) {
    let pid = child.id().expect("this test still owns its demo process");
    let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    kill_process(pid, signal).expect("signal only the process this test spawned");
}

async fn assert_server_probe(socket: &mut Socket, id: &str) {
    let reply = rpc(
        socket,
        json!({"_tag":"Request","id":id,"tag":"server.probe","headers":[],"payload":{}}),
    )
    .await;
    assert_eq!(reply["_tag"], "Exit");
    assert_eq!(reply["requestId"], id);
    assert_eq!(reply["exit"]["_tag"], "Success");
    let utc = reply["exit"]["value"]["serverTime"].as_str().unwrap();
    let reported =
        time::OffsetDateTime::parse(utc, &time::format_description::well_known::Rfc3339).unwrap();
    assert_eq!(reported.offset(), time::UtcOffset::UTC);
}

async fn mint(address: SocketAddr, origin: &str, cookie: &str) -> String {
    let (status, _, bytes) = post(
        address,
        "/api/auth/websocket-ticket/rpc",
        origin,
        Some(cookie),
        "",
    )
    .await;
    assert_eq!(status, 200);
    let response: Value = serde_json::from_slice(&bytes).unwrap();
    let ticket = response["ticket"].as_str().unwrap();
    assert!(ticket.len() == 64 && ticket.bytes().all(|b| b.is_ascii_hexdigit()));
    ticket.to_owned()
}

fn assert_ack(frame: &Value, id: &str) -> u64 {
    let sequence = frame["exit"]["value"]["sequence"].as_u64().unwrap();
    assert!((1..=9_007_199_254_740_991).contains(&sequence));
    assert_eq!(
        *frame,
        json!({"_tag":"Exit","requestId":id,"exit":{"_tag":"Success","value":{"sequence":sequence}}})
    );
    sequence
}

fn read_request(id: &str, thread: &str) -> Value {
    json!({"_tag":"Request","id":id,"tag":"orchestration.getThreadProjection",
        "headers":[],"payload":{"threadId":thread}})
}

async fn rpc(socket: &mut Socket, request: Value) -> Value {
    write_frame(socket, 1, request.to_string().as_bytes()).await;
    read_frame(socket).await
}

async fn response(mut reader: Socket) -> (u16, String, Vec<u8>) {
    let (status, headers) = response_headers(&mut reader).await;
    let length = header(&headers, "content-length")
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(0);
    assert!(length < ADDRESS_CAP);
    let mut data = vec![0; length];
    reader.read_exact(&mut data).await.unwrap();
    (status, headers, data)
}
async fn json_line(reader: &mut (impl AsyncBufRead + Unpin)) -> Value {
    let mut bytes = Vec::new();
    let length = reader
        .take(4096)
        .read_until(b'\n', &mut bytes)
        .await
        .unwrap();
    assert!((2..4096).contains(&length) && bytes.last() == Some(&b'\n'));
    serde_json::from_slice(&bytes).expect("valid redacted fixture stdout JSON")
}

async fn post(
    address: SocketAddr,
    path: &str,
    origin: &str,
    cookie: Option<&str>,
    body: &str,
) -> (u16, String, Vec<u8>) {
    let cookie = cookie_header(cookie);
    let reader = connect(address, &format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{cookie}\r\n{body}",
        body.len()
    )).await;
    response(reader).await
}

async fn upgrade(
    address: SocketAddr,
    origin: &str,
    ticket: Option<&str>,
    cookie: Option<&str>,
) -> (u16, Socket) {
    let cookie = cookie_header(cookie);
    let suffix = ticket.map_or_else(String::new, |ticket| format!("&wsTicket={ticket}"));
    let mut socket = connect(address, &format!(
        "GET /ws?orchestrationProtocol=2{suffix} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{cookie}\r\n"
    )).await;
    let (status, headers) = response_headers(&mut socket).await;
    if status == 101 {
        assert!(header(&headers, "sec-websocket-accept") == Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
    }
    (status, socket)
}

fn cookie_header(cookie: Option<&str>) -> String {
    cookie.map_or_else(String::new, |cookie| format!("Cookie: {cookie}\r\n"))
}

fn header<'a>(headers: &'a str, key: &str) -> Option<&'a str> {
    headers.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case(key).then(|| value.trim())
    })
}

async fn connect(address: SocketAddr, request: &str) -> Socket {
    let mut socket = TcpStream::connect(address).await.unwrap();
    socket.write_all(request.as_bytes()).await.unwrap();
    BufReader::new(socket)
}

async fn response_headers(socket: &mut Socket) -> (u16, String) {
    let mut bytes = Vec::new();
    let mut capped = socket.take(ADDRESS_CAP as u64);
    loop {
        assert!(capped.read_until(b'\n', &mut bytes).await.unwrap() > 0);
        if bytes.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let headers = String::from_utf8(bytes).expect("ASCII fixture HTTP headers");
    let status = headers
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, headers)
}

async fn write_frame(socket: &mut Socket, opcode: u8, payload: &[u8]) {
    assert!(payload.len() < 4096);
    let mut frame = vec![0x80 | opcode];
    if payload.len() < 126 {
        frame.push(0x80 | payload.len() as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend((payload.len() as u16).to_be_bytes());
    }
    let mask = Uuid::new_v4().into_bytes();
    frame.extend(&mask[..4]);
    frame.extend(
        payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ mask[index % 4]),
    );
    socket.get_mut().write_all(&frame).await.unwrap();
}

async fn read_frame(socket: &mut Socket) -> Value {
    let mut header = [0_u8; 2];
    socket.read_exact(&mut header).await.unwrap();
    assert_eq!(header[0], 0x81);
    assert_eq!(header[1] & 0x80, 0);
    let length = match header[1] {
        126 => socket.read_u16().await.unwrap().into(),
        127 => panic!("unexpected large fixture frame"),
        size => usize::from(size),
    };
    assert!(length < FRAME_CAP);
    let mut bytes = vec![0; length];
    socket.read_exact(&mut bytes).await.unwrap();
    serde_json::from_slice(&bytes).expect("valid original RPC response")
}
