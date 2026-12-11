//! `orchestration.launchThread` and `message.dispatch` with an uploaded file
//! over the `/ws` socket of a server started with real workspace services, as
//! a desktop client sends them. No provider, external network or developer
//! state is used.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Server {
    child: Child,
    address: SocketAddr,
    pairing_token: Option<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Dirs {
    _root: tempfile::TempDir,
    state: PathBuf,
    workspace: PathBuf,
}

fn dirs() -> Dirs {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("hello.txt"), "hi").unwrap();
    let state = state.canonicalize().unwrap();
    let workspace = workspace.canonicalize().unwrap();
    Dirs {
        _root: root,
        state,
        workspace,
    }
}

fn launch(dirs: &Dirs) -> Server {
    let mut command = Command::new(env!("CARGO_BIN_EXE_t3-native-server"));
    command
        .env_clear()
        .current_dir(&dirs.workspace)
        .args(["--listen", "127.0.0.1:0", "--state-dir"])
        .arg(&dirs.state)
        .arg("--workspace-services")
        .arg(&dirs.workspace)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (address_tx, address_rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(address) = line
                .strip_prefix("Listening on http://")
                .and_then(|rest| rest.split_once(' '))
                .and_then(|(address, _)| address.parse::<SocketAddr>().ok())
            {
                let _ = address_tx.try_send(address);
            }
        }
    });
    let (token_tx, token_rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some((_, token)) = line.trim().split_once("/pair#token=") {
                let _ = token_tx.send(token.to_owned());
            }
        }
    });
    let address = address_rx
        .recv_timeout(TIMEOUT)
        .expect("server must report readiness");
    let pairing_token = token_rx.recv_timeout(Duration::from_millis(200)).ok();
    Server {
        child,
        address,
        pairing_token,
    }
}

struct Response {
    status: u16,
    fields: Vec<(String, String)>,
    body: String,
}

impl Response {
    fn get(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.body))
    }
}

fn read_head(stream: &mut BufReader<TcpStream>) -> (u16, Vec<(String, String)>) {
    let mut raw = Vec::new();
    loop {
        assert!(stream.read_until(b'\n', &mut raw).unwrap() > 0);
        if raw.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let raw = String::from_utf8(raw).unwrap();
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
            (key.to_owned(), value.trim().to_owned())
        })
        .collect();
    (status, fields)
}

fn connect(address: SocketAddr) -> BufReader<TcpStream> {
    let stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    BufReader::new(stream)
}

fn http(
    address: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    content_type: &str,
    body: &str,
) -> Response {
    let mut stream = connect(address);
    let out = stream.get_mut();
    write!(
        out,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    )
    .unwrap();
    for (key, value) in extra {
        write!(out, "{key}: {value}\r\n").unwrap();
    }
    write!(out, "\r\n{body}").unwrap();
    let (status, fields) = read_head(&mut stream);
    let mut body = String::new();
    stream.read_to_string(&mut body).unwrap();
    Response {
        status,
        fields,
        body,
    }
}

fn get(address: SocketAddr, path: &str, extra: &[(&str, &str)]) -> Response {
    http(address, "GET", path, extra, "application/json", "")
}

fn post_json(address: SocketAddr, path: &str, extra: &[(&str, &str)], body: &Value) -> Response {
    http(
        address,
        "POST",
        path,
        extra,
        "application/json",
        &body.to_string(),
    )
}

/// Pairs with the startup link and returns the cookie pair of that session.
fn pair_cookie(server: &Server) -> String {
    let token = server
        .pairing_token
        .as_deref()
        .expect("startup pairing URL");
    let response = post_json(
        server.address,
        "/api/auth/browser-session",
        &[],
        &json!({"credential": token}),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    let cookie = response.get("set-cookie").expect("session cookie");
    for attribute in ["HttpOnly", "Path=/", "SameSite=Lax", "Expires="] {
        assert!(cookie.contains(attribute), "{cookie}");
    }
    assert!(!cookie.contains("Secure"));
    assert_eq!(response.get("cache-control"), Some("no-store"));
    assert_eq!(response.get("pragma"), Some("no-cache"));
    cookie.split(';').next().unwrap().to_owned()
}

fn upgrade(
    address: SocketAddr,
    query: &str,
    extra: &[(&str, &str)],
) -> (u16, BufReader<TcpStream>) {
    let mut stream = connect(address);
    let out = stream.get_mut();
    write!(
        out,
        "GET /ws?{query} HTTP/1.1\r\nHost: {address}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    )
    .unwrap();
    for (key, value) in extra {
        write!(out, "{key}: {value}\r\n").unwrap();
    }
    write!(out, "\r\n").unwrap();
    let (status, fields) = read_head(&mut stream);
    if status == 101 {
        assert!(fields.iter().any(|(key, value)| {
            key.eq_ignore_ascii_case("sec-websocket-accept")
                && value == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        }));
    } else {
        let mut sink = String::new();
        let _ = stream.read_to_string(&mut sink);
    }
    (status, stream)
}

fn send_text(ws: &mut BufReader<TcpStream>, value: &Value) {
    let bytes = value.to_string().into_bytes();
    assert!(bytes.len() < 65536);
    let mut frame = vec![0x81];
    if bytes.len() < 126 {
        frame.push(0x80 | bytes.len() as u8);
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    }
    let mask = [0x12, 0x34, 0x56, 0x78];
    frame.extend_from_slice(&mask);
    frame.extend(bytes.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    ws.get_mut().write_all(&frame).unwrap();
}

/// The next data or close frame: `(opcode, payload)`.
fn read_frame(ws: &mut BufReader<TcpStream>) -> (u8, Vec<u8>) {
    loop {
        let mut header = [0; 2];
        ws.read_exact(&mut header).unwrap();
        let len = match header[1] & 0x7f {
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
        let mut payload = vec![0; len];
        ws.read_exact(&mut payload).unwrap();
        let opcode = header[0] & 0x0f;
        if opcode != 9 && opcode != 10 {
            return (opcode, payload);
        }
    }
}

/// Sends one request and waits for its `Exit`.
fn call(ws: &mut BufReader<TcpStream>, id: &str, tag: &str, payload: Value) -> Value {
    send_text(
        ws,
        &json!({"_tag": "Request", "id": id, "tag": tag, "headers": [], "payload": payload}),
    );
    loop {
        let (opcode, bytes) = read_frame(ws);
        assert_eq!(opcode, 1, "socket closed: {bytes:?}");
        let frame: Value = serde_json::from_slice(&bytes).unwrap();
        if frame["_tag"] == "Exit" && frame["requestId"] == id {
            return frame["exit"].clone();
        }
    }
}

fn ws_ticket(address: SocketAddr, auth: &[(&str, &str)]) -> String {
    let response = post_json(address, "/api/auth/websocket-ticket/rpc", auth, &json!({}));
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.get("cache-control"), Some("no-store"));
    response.json()["ticket"].as_str().unwrap().to_owned()
}

fn open_socket(address: SocketAddr, auth: &[(&str, &str)]) -> BufReader<TcpStream> {
    let ticket = ws_ticket(address, auth);
    let (status, ws) = upgrade(
        address,
        &format!("orchestrationProtocol=2&wsTicket={ticket}"),
        &[],
    );
    assert_eq!(status, 101);
    ws
}

const PROJECT: &str = "5f8e2f0c-3d0e-4e56-8d31-0b6a5c2f7a10";

fn success(exit: &Value) -> &Value {
    assert_eq!(exit["_tag"], "Success", "{exit}");
    &exit["value"]
}

#[test]
fn a_real_socket_launches_a_thread_and_sends_it_an_uploaded_file() {
    let dirs = dirs();
    let server = launch(&dirs);
    let address = server.address;
    let cookie = pair_cookie(&server);
    let owner = [("Cookie", cookie.as_str())];
    let mut ws = open_socket(address, &owner);

    let project = call(
        &mut ws,
        "project",
        "projects.mutate",
        json!({
            "type": "project.create", "commandId": "create-project", "projectId": PROJECT,
            "title": "App", "workspaceRoot": dirs.workspace,
        }),
    );
    assert_eq!(project["_tag"], "Success", "{project}");

    let launched = call(
        &mut ws,
        "launch",
        "orchestration.launchThread",
        json!({
            "commandId": "launch-1", "threadId": "thread:socket", "projectId": PROJECT,
            "title": "From the desktop",
            "modelSelection": {"instanceId": "codex", "model": "gpt-5.1-codex"},
            "runtimeMode": "full-access", "interactionMode": "default",
            "workspaceStrategy": {"type": "root"},
            "initialMessage": {"messageId": "message:socket:first", "text": "hello", "attachments": []},
        }),
    );
    let result = success(&launched);
    assert_eq!(result["threadId"], "thread:socket");
    assert_eq!(result["projection"]["messages"][0]["text"], "hello");

    // An upload the client made through `assets.createUrl`, then a send that names it.
    let attachments = dirs.state.join("attachments");
    fs::create_dir_all(&attachments).unwrap();
    let id = "pending-0b0e5c5e-6f5b-4c0e-9d2a-5d8f2a7e9c11-txt";
    fs::write(attachments.join(format!("{id}.txt")), "remember the milk").unwrap();
    let sent = call(
        &mut ws,
        "send",
        "orchestration.dispatchCommand",
        json!({
            "type": "message.dispatch", "commandId": "send-1", "threadId": "thread:socket",
            "messageId": "message:socket:second", "text": "see attached",
            "attachments": [{
                "type": "file", "id": id, "name": "notes.txt",
                "mimeType": "text/plain", "sizeBytes": 17,
            }],
            "dispatchMode": {"type": "queue_after_active"},
            "createdBy": "user", "creationSource": "web",
        }),
    );
    assert!(success(&sent)["sequence"].as_u64().unwrap() > 0, "{sent}");
    let claimed: Vec<String> = fs::read_dir(&attachments)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("thread-socket-"))
        .collect();
    assert_eq!(claimed.len(), 1, "{claimed:?}");
}
