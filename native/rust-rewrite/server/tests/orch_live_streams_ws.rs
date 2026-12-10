//! The live orchestration streams through the real binary: cookie bootstrap,
//! one-use tickets, and the `/ws` RPC socket with typed Ack frames.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use uuid::Uuid;

const THREAD: &str = "6f0e8a52-6a49-4c5e-9d0f-6a3c2b9f4d11";
const PROJECT: &str = "1b7c4f0a-2d6e-4a8b-9c3d-5e7f9a1b2c3d";
const TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_LIMIT: u64 = 64 * 1024;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn launch(
    state: &std::path::Path,
    workspace: &std::path::Path,
    nonce: &str,
) -> (Server, SocketAddr) {
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_t3-native-server"))
            .env_clear()
            .env("T3_NATIVE_DESKTOP_BOOTSTRAP", nonce)
            .current_dir(workspace)
            .args(["--listen", "127.0.0.1:0", "--state-dir"])
            .arg(state)
            .arg("--workspace-services")
            .arg(workspace)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stderr = server.0.stderr.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(address) = line
                .strip_prefix("Listening on http://")
                .and_then(|rest| rest.split_once(' '))
                .and_then(|(address, _)| address.parse::<SocketAddr>().ok())
            {
                let _ = tx.try_send(address);
            }
        }
    });
    let address = rx.recv_timeout(TIMEOUT).expect("CLI must report readiness");
    (server, address)
}

fn connect(address: SocketAddr) -> BufReader<TcpStream> {
    let stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    BufReader::new(stream)
}

fn headers(stream: &mut BufReader<TcpStream>) -> (u16, Vec<(String, String)>) {
    let mut raw = Vec::new();
    let mut limited = stream.take(HTTP_LIMIT);
    loop {
        assert!(limited.read_until(b'\n', &mut raw).unwrap() > 0);
        if raw.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let raw = std::str::from_utf8(&raw).unwrap();
    let mut lines = raw.lines();
    let status = lines
        .next()
        .unwrap()
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let fields = lines
        .take_while(|line| !line.is_empty())
        .map(|line| {
            let (key, value) = line.split_once(':').unwrap();
            (key.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect();
    (status, fields)
}

fn post(
    address: SocketAddr,
    path: &str,
    cookie: Option<&str>,
    body: &str,
) -> (u16, Vec<(String, String)>, String) {
    let mut stream = connect(address);
    let out = stream.get_mut();
    write!(
        out,
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    )
    .unwrap();
    if let Some(cookie) = cookie {
        write!(out, "Cookie: {cookie}\r\n").unwrap();
    }
    write!(out, "\r\n{body}").unwrap();
    let (status, fields) = headers(&mut stream);
    let mut body = String::new();
    stream.take(HTTP_LIMIT).read_to_string(&mut body).unwrap();
    (status, fields, body)
}

fn login(address: SocketAddr, nonce: &str) -> String {
    let body = json!({"credential": nonce}).to_string();
    let (status, fields, _) = post(address, AUTH_BROWSER_SESSION_PATH, None, &body);
    assert_eq!(status, 200);
    let cookie = &fields
        .iter()
        .find(|(key, _)| key == "set-cookie")
        .unwrap()
        .1;
    cookie.split(';').next().unwrap().to_owned()
}

/// A socket on `/ws` with its own one-use ticket.
fn open(address: SocketAddr, cookie: &str) -> BufReader<TcpStream> {
    let (status, _, body) = post(address, "/api/auth/websocket-ticket/rpc", Some(cookie), "");
    assert_eq!(status, 200, "{body}");
    let ticket = serde_json::from_str::<Value>(&body).unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut stream = connect(address);
    write!(
        stream.get_mut(),
        "GET /ws?orchestrationProtocol=2&wsTicket={ticket} HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    )
    .unwrap();
    assert_eq!(headers(&mut stream).0, 101);
    stream
}

fn send_json(ws: &mut BufReader<TcpStream>, value: Value) {
    let json = value.to_string();
    let bytes = json.as_bytes();
    let mut frame = vec![0x81];
    if bytes.len() < 126 {
        frame.push(0x80 | bytes.len() as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    }
    let mask = Uuid::new_v4().into_bytes();
    frame.extend_from_slice(&mask[..4]);
    frame.extend(bytes.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    ws.get_mut().write_all(&frame).unwrap();
}

fn read_json(ws: &mut BufReader<TcpStream>) -> Value {
    loop {
        let mut header = [0; 2];
        ws.read_exact(&mut header).unwrap();
        assert_eq!(header[1] & 0x80, 0, "server frames are not masked");
        let len = match header[1] {
            126 => {
                let mut bytes = [0; 2];
                ws.read_exact(&mut bytes).unwrap();
                usize::from(u16::from_be_bytes(bytes))
            }
            127 => {
                let mut bytes = [0; 8];
                ws.read_exact(&mut bytes).unwrap();
                usize::try_from(u64::from_be_bytes(bytes)).unwrap()
            }
            n => usize::from(n),
        };
        let mut bytes = vec![0; len];
        ws.read_exact(&mut bytes).unwrap();
        match header[0] & 0x0f {
            1 => return serde_json::from_slice(&bytes).unwrap(),
            9 | 10 => continue,
            other => panic!("unexpected opcode {other}"),
        }
    }
}

fn request(ws: &mut BufReader<TcpStream>, id: &str, tag: &str, payload: Value) {
    send_json(
        ws,
        json!({"_tag": "Request", "id": id, "tag": tag, "headers": [], "payload": payload}),
    );
}

/// The values of the next Chunk for `id`, acknowledged so the server goes on.
fn chunk(ws: &mut BufReader<TcpStream>, id: &str) -> Vec<Value> {
    loop {
        let frame = read_json(ws);
        match frame["_tag"].as_str() {
            Some("Chunk") => {
                assert_eq!(frame["requestId"], id);
                send_json(ws, json!({"_tag": "Ack", "requestId": id}));
                return frame["values"].as_array().unwrap().clone();
            }
            Some("Ping") => send_json(ws, json!({"_tag": "Pong"})),
            other => panic!("expected a chunk for {id}, got {other:?}: {frame}"),
        }
    }
}

fn chunks_until(
    ws: &mut BufReader<TcpStream>,
    id: &str,
    mut done: impl FnMut(&Value) -> bool,
) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        for item in chunk(ws, id) {
            let last = done(&item);
            seen.push(item);
            if last {
                return seen;
            }
        }
    }
}

fn command(ws: &mut BufReader<TcpStream>, id: &str, payload: Value) -> u64 {
    request(ws, id, "orchestration.dispatchCommand", payload);
    loop {
        let frame = read_json(ws);
        if frame["_tag"] == "Exit" && frame["requestId"] == id {
            assert_eq!(frame["exit"]["_tag"], "Success", "{frame}");
            return frame["exit"]["value"]["sequence"].as_u64().unwrap();
        }
    }
}

#[test]
fn two_sockets_follow_the_real_store_and_a_cursor_resumes() {
    let scratch = tempfile::tempdir().unwrap();
    let workspace = scratch.path().join("workspace");
    let state = scratch.path().join("state");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, address) = launch(&state, &workspace, &nonce);
    let cookie = login(address, &nonce);

    let mut shell = open(address, &cookie);
    let mut watcher = open(address, &cookie);
    let mut writer = open(address, &cookie);

    let created = command(
        &mut writer,
        "create",
        json!({
            "type": "thread.create", "commandId": "cmd-create", "threadId": THREAD,
            "projectId": PROJECT, "title": "Port the engine",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5-codex"},
            "runtimeMode": "full-access", "interactionMode": "default",
            "branch": null, "worktreePath": null, "createdBy": "user", "creationSource": "web",
        }),
    );

    request(
        &mut shell,
        "shell",
        "orchestration.subscribeShell",
        json!({"requestCompletionMarker": true}),
    );
    let first = chunk(&mut shell, "shell");
    assert_eq!(first[0]["kind"], "snapshot");
    assert_eq!(first[0]["snapshot"]["snapshotSequence"], created);
    assert_eq!(first[0]["snapshot"]["threads"][0]["id"], THREAD);
    assert_eq!(
        chunk(&mut shell, "shell"),
        [json!({"kind": "synchronized"})]
    );

    request(
        &mut watcher,
        "thread",
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "requestCompletionMarker": true}),
    );
    let first = chunk(&mut watcher, "thread");
    assert_eq!(first[0]["kind"], "snapshot");
    assert_eq!(first[0]["snapshotSequence"], created);
    assert_eq!(first[1], json!({"kind": "synchronized"}));

    let pinned = command(
        &mut writer,
        "pin",
        json!({"type": "thread.pin", "commandId": "cmd-pin", "threadId": THREAD}),
    );
    let live = chunks_until(&mut shell, "shell", |item| item["sequence"] == pinned);
    assert_eq!(live.last().unwrap()["kind"], "thread.updated");
    let live = chunks_until(&mut watcher, "thread", |item| item["sequence"] == pinned);
    assert_eq!(live.last().unwrap()["event"]["type"], "thread.pinned");

    let mut resumed = open(address, &cookie);
    request(
        &mut resumed,
        "resume",
        "orchestration.subscribeThread",
        json!({"threadId": THREAD, "afterSequence": created, "requestCompletionMarker": true}),
    );
    let replay = chunk(&mut resumed, "resume");
    assert_eq!(replay.len(), 2, "{replay:?}");
    assert_eq!(replay[0]["sequence"], pinned);
    assert_eq!(replay[1], json!({"kind": "synchronized"}));
}
