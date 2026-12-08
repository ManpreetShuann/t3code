//! External-protocol acceptance of the actual packaged feature example.
//! Build it first, then point T3_PRIVATE_FIRST_MESSAGE_EXAMPLE to the exact
//! absolute example binary and run this ignored feature test explicitly.

#![cfg(all(unix, feature = "private-first-message-fixture"))]

use std::{net::SocketAddr, path::PathBuf, process::Stdio, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
    time::timeout,
};
use uuid::Uuid;

const ADDRESS_CAP: usize = 16 * 1024;
const FRAME_CAP: usize = 64 * 1024;
type Socket = BufReader<TcpStream>;

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires an already-built private_first_message example"]
async fn actual_private_first_message_example_signed_launch_reopens() {
    timeout(Duration::from_secs(20), exercise())
        .await
        .expect("the packaged fixture completed within its smoke deadline");
}

async fn exercise() {
    let binary = PathBuf::from(
        std::env::var_os("T3_PRIVATE_FIRST_MESSAGE_EXAMPLE")
            .expect("point the test at the built private_first_message example"),
    );
    assert!(binary.is_absolute() && binary.is_file());
    assert_eq!(
        binary.file_name().and_then(|s| s.to_str()),
        Some("private_first_message")
    );
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut child = Command::new(binary)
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
    assert!(ready["event"] == "ready");
    let origin = ready["origin"].as_str().unwrap();
    let address: SocketAddr = origin.strip_prefix("http://").unwrap().parse().unwrap();
    assert_eq!(address.ip(), std::net::Ipv4Addr::LOCALHOST);
    assert_ne!(address.port(), 0);
    assert_eq!(origin, format!("http://{address}"));

    let session_json = json!({"credential":nonce}).to_string();
    let (status, headers, _) = post(
        address,
        "/api/auth/browser-session",
        origin,
        None,
        &session_json,
    )
    .await;
    assert_eq!(status, 200);
    let set_cookie = header(&headers, "set-cookie").unwrap();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap();
    assert!(cookie.is_ascii() && !cookie.contains(['\r', '\n']));
    let (status, _, data) = post(
        address,
        "/api/auth/websocket-ticket/rpc",
        origin,
        Some(cookie),
        "",
    )
    .await;
    assert_eq!(status, 200);
    let offer: Value = serde_json::from_slice(&data).expect("valid mint response");
    let ticket = offer["ticket"].as_str().unwrap();
    assert!(ticket.len() == 64 && ticket.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(upgrade(address, origin, None, Some(cookie)).await.0, 400);
    assert_eq!(
        upgrade(address, "http://wrong.invalid", Some(ticket), None)
            .await
            .0,
        403
    );
    let (status, mut socket) = upgrade(address, origin, Some(ticket), None).await;
    assert_eq!(status, 101);
    assert!(matches!(
        upgrade(address, origin, Some(ticket), None).await.0,
        401 | 403
    ));

    let text = "  Smoke-test this one saved prompt.\nPreserve the exact line.  ";
    let message_id = Uuid::new_v4().to_string();
    let mut launch = json!({
        "_tag": "Request", "id": "launch", "tag": "orchestration.launchThread", "headers": [],
        "payload": {
            "commandId": ready["commandId"], "threadId": ready["threadId"],
            "projectId": ready["projectId"], "title": "Actual packaged Rust launch",
            "creationSource": "web", "runtimeMode": "approval-required",
            "interactionMode": "default",
            "modelSelection": {"instanceId": ready["providerInstanceId"], "model": ready["model"]},
            "workspaceStrategy": {"type": "root"},
            "initialMessage": {"messageId": message_id, "text": text, "attachments": []},
        },
    });
    write_frame(&mut socket, 1, launch.to_string().as_bytes()).await;
    let first = read_frame(&mut socket).await;
    assert!(first["requestId"] == "launch" && first["exit"]["_tag"] == "Success");
    let initial = &first["exit"]["value"];
    assert!(initial["resumed"] == false && initial["threadId"] == ready["threadId"]);
    let sequence = initial["sequence"].as_u64().unwrap();
    assert!((1..=9_007_199_254_740_991).contains(&sequence));
    let projection = &initial["projection"];
    assert!(projection["messages"][0]["id"] == message_id);
    assert!(projection["messages"][0]["text"] == text);
    assert!(projection["runs"][0]["status"] == "preparing");
    assert!(projection["providerSessions"] == json!([]));

    launch["id"] = json!("same");
    write_frame(&mut socket, 1, launch.to_string().as_bytes()).await;
    let retry = read_frame(&mut socket).await;
    let mut expected = initial.clone();
    expected["resumed"] = json!(true);
    assert!(retry["requestId"] == "same" && retry["exit"]["value"] == expected);
    launch["id"] = json!("changed");
    launch["payload"]["initialMessage"]["text"] = json!("Do not replace the accepted prompt.");
    write_frame(&mut socket, 1, launch.to_string().as_bytes()).await;
    let changed = read_frame(&mut socket).await;
    assert!(changed["exit"]["cause"][0]["error"]["_tag"] == "OrchestrationV2ThreadLaunchError");

    // Nothing can report completion or close stdout before this explicit 1000.
    let mut unexpected = Vec::new();
    assert!(
        timeout(
            Duration::from_millis(80),
            stdout.read_until(b'\n', &mut unexpected)
        )
        .await
        .is_err()
    );
    assert!(unexpected.is_empty());
    write_frame(&mut socket, 8, &1000_u16.to_be_bytes()).await;
    drop(socket);

    let completed = json_line(&mut stdout).await;
    assert_eq!(completed.as_object().unwrap().len(), 5);
    assert!(completed["event"] == "completed");
    assert!(completed["threadId"] == ready["threadId"]);
    assert!(completed["launchSequence"] == sequence);
    assert!(completed["promptCount"] == 1 && completed["reopened"] == true);
    assert!(child.wait().await.unwrap().success());
    let mut extra = [0_u8; 1];
    assert_eq!(stdout.read(&mut extra).await.unwrap(), 0);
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
    let mut reader = connect(address, &format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: {origin}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{cookie}\r\n{body}",
        body.len()
    )).await;
    let (status, headers) = response_headers(&mut reader).await;
    let length = header(&headers, "content-length")
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(0);
    assert!(length < ADDRESS_CAP);
    let mut data = vec![0; length];
    reader.read_exact(&mut data).await.unwrap();
    (status, headers, data)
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
