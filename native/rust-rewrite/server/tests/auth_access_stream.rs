//! `subscribeAuthAccess` over the persisted pairing links and client sessions of
//! a server started with real workspace services: the snapshot, then one event
//! per change, as apps/server/src/ws.ts streams them. No provider, external
//! network or developer state is used.
//!
//! `T3_WRITE_ACCESS_FIXTURE=1` rewrites `fixtures/auth-access-wire.json`;
//! `tools/verify-auth-access.mjs` decodes it with the original codecs.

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
const TOKEN_EXCHANGE: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const ACCESS_TOKEN: &str = "urn:ietf:params:oauth:token-type:access_token";
const BOOTSTRAP_TOKEN: &str = "urn:t3:params:oauth:token-type:environment-bootstrap";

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

fn exchange_bootstrap(address: SocketAddr, credential: &str, scope: Option<&str>) -> Response {
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", TOKEN_EXCHANGE)
        .append_pair("subject_token", credential)
        .append_pair("subject_token_type", BOOTSTRAP_TOKEN)
        .append_pair("requested_token_type", ACCESS_TOKEN)
        .append_pair("client_label", "Test phone");
    if let Some(scope) = scope {
        form.append_pair("scope", scope);
    }
    let response = http(
        address,
        "POST",
        "/oauth/token",
        &[],
        "application/x-www-form-urlencoded",
        &form.finish(),
    );
    response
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

fn mint_pairing(address: SocketAddr, auth: &[(&str, &str)], body: &Value) -> Response {
    let response = post_json(address, "/api/auth/pairing-token", auth, body);
    assert_eq!(response.status, 200, "{}", response.body);
    response
}

fn access_token_for(address: SocketAddr, cookie: &str, scopes: Option<&[&str]>) -> String {
    let body = scopes.map_or(json!({}), |scopes| json!({"scopes": scopes}));
    let link = mint_pairing(address, &[("Cookie", cookie)], &body);
    let credential = link.json()["credential"].as_str().unwrap().to_owned();
    let exchange = exchange_bootstrap(address, &credential, None);
    assert_eq!(exchange.status, 200, "{}", exchange.body);
    exchange.json()["access_token"].as_str().unwrap().to_owned()
}

fn session_id(address: SocketAddr, auth: &[(&str, &str)]) -> String {
    let response = get(address, "/api/auth/session", auth);
    assert_eq!(response.status, 200);
    response.json()["sessionId"].as_str().unwrap().to_owned()
}

/// Sends the subscription and reads its first chunk, acknowledging it.
fn subscribe(ws: &mut BufReader<TcpStream>, id: &str) -> Value {
    send_text(
        ws,
        &json!({"_tag": "Request", "id": id, "tag": "subscribeAuthAccess", "headers": [], "payload": {}}),
    );
    next_event(ws, id)
}

/// The next chunk of the stream, acknowledged so the server sends the one after.
fn next_chunk(ws: &mut BufReader<TcpStream>, id: &str) -> Vec<Value> {
    let (opcode, bytes) = read_frame(ws);
    assert_eq!(opcode, 1, "socket closed: {bytes:?}");
    let frame: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(frame["_tag"], "Chunk", "{frame}");
    assert_eq!(frame["requestId"], id);
    send_text(ws, &json!({"_tag": "Ack", "requestId": id}));
    frame["values"].as_array().unwrap().clone()
}

fn next_event(ws: &mut BufReader<TcpStream>, id: &str) -> Value {
    let mut values = next_chunk(ws, id);
    assert_eq!(values.len(), 1, "{values:?}");
    values.remove(0)
}

fn revoke(address: SocketAddr, path: &str, auth: &[(&str, &str)], body: &Value) {
    let response = post_json(address, path, auth, body);
    assert_eq!(
        response.json(),
        json!({"revoked": true}),
        "{}",
        response.body
    );
}

fn client<'a>(snapshot: &'a Value, id: &str) -> &'a Value {
    snapshot["clientSessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|client| client["sessionId"] == id)
        .unwrap_or_else(|| panic!("no client {id} in {snapshot}"))
}

#[test]
fn the_access_stream_sends_a_snapshot_then_each_change_in_order() {
    let dirs = dirs();
    let server = launch(&dirs);
    let address = server.address;
    let cookie = pair_cookie(&server);
    let owner = [("Cookie", cookie.as_str())];
    let owner_id = session_id(address, &owner);
    let mut ws = open_socket(address, &owner);

    let snapshot = subscribe(&mut ws, "access");
    assert_eq!(snapshot["version"], 1);
    assert_eq!(snapshot["revision"], 1);
    assert_eq!(snapshot["type"], "snapshot");
    let payload = &snapshot["payload"];
    assert_eq!(
        payload["pairingLinks"],
        json!([]),
        "the startup link is spent and never listed"
    );
    assert_eq!(payload["connectDevices"], json!([]));
    let own = client(payload, &owner_id);
    assert_eq!(own["current"], true);
    assert_eq!(own["connected"], true);
    assert_eq!(own["method"], "browser-session-cookie");
    assert_eq!(payload["clientSessions"].as_array().unwrap().len(), 1);
    let mut wire = vec![snapshot.clone()];

    let link = mint_pairing(address, &owner, &json!({"label": "Tablet"})).json();
    let upserted = next_event(&mut ws, "access");
    assert_eq!(upserted["revision"], 2);
    assert_eq!(upserted["type"], "pairingLinkUpserted");
    assert_eq!(upserted["payload"]["id"], link["id"]);
    assert_eq!(upserted["payload"]["label"], "Tablet");
    assert_eq!(upserted["payload"]["subject"], "one-time-token");
    assert!(upserted["payload"].get("credential").is_none());
    wire.push(upserted);

    let credential = link["credential"].as_str().unwrap();
    let exchange = exchange_bootstrap(address, credential, None);
    assert_eq!(exchange.status, 200, "{}", exchange.body);
    let phone_token = exchange.json()["access_token"].as_str().unwrap().to_owned();
    // One exchange spends the link and issues the session, so both arrive together.
    let [first, second]: [Value; 2] = next_chunk(&mut ws, "access").try_into().unwrap();
    assert_eq!(first["type"], "pairingLinkRemoved");
    assert_eq!(first["payload"], json!({"id": link["id"]}));
    let joined = &second;
    assert_eq!(joined["type"], "clientUpserted");
    assert_eq!(joined["payload"]["current"], false);
    assert_eq!(joined["payload"]["connected"], false);
    assert_eq!(joined["payload"]["client"]["label"], "Tablet");
    assert_eq!(joined["payload"]["lastConnectedAt"], Value::Null);
    assert_eq!(
        [first["revision"].as_u64(), second["revision"].as_u64()],
        [Some(3), Some(4)]
    );
    let phone_id = joined["payload"]["sessionId"].as_str().unwrap().to_owned();
    wire.extend([first.clone(), second.clone()]);

    let phone = [("Authorization", format!("Bearer {phone_token}"))];
    let phone: Vec<(&str, &str)> = phone.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut phone_ws = open_socket(address, &phone);
    let connected = next_event(&mut ws, "access");
    assert_eq!(connected["type"], "clientUpserted");
    assert_eq!(connected["revision"], 5);
    assert_eq!(connected["payload"]["sessionId"], phone_id);
    assert_eq!(connected["payload"]["connected"], true);
    assert!(connected["payload"]["lastConnectedAt"].is_string());
    wire.push(connected);
    drop(phone_ws.get_mut().shutdown(std::net::Shutdown::Both));

    // A client that disconnects is announced the same way, then revoking it removes it.
    let disconnected = next_event(&mut ws, "access");
    assert_eq!(disconnected["type"], "clientUpserted");
    assert_eq!(disconnected["payload"]["connected"], false);
    wire.push(disconnected);
    revoke(
        address,
        "/api/auth/clients/revoke",
        &owner,
        &json!({"sessionId": phone_id}),
    );
    let gone = next_event(&mut ws, "access");
    assert_eq!(gone["type"], "clientRemoved");
    assert_eq!(gone["payload"], json!({"sessionId": phone_id}));
    wire.push(gone);

    let spare = mint_pairing(address, &owner, &json!({})).json();
    let added = next_event(&mut ws, "access");
    assert_eq!(added["type"], "pairingLinkUpserted");
    assert!(added["payload"].get("label").is_none());
    wire.push(added);
    revoke(
        address,
        "/api/auth/pairing-links/revoke",
        &owner,
        &json!({"id": spare["id"]}),
    );
    let withdrawn = next_event(&mut ws, "access");
    assert_eq!(withdrawn["type"], "pairingLinkRemoved");
    assert_eq!(withdrawn["payload"], json!({"id": spare["id"]}));
    wire.push(withdrawn);

    if std::env::var_os("T3_WRITE_ACCESS_FIXTURE").is_some() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/auth-access-wire.json");
        fs::write(path, serde_json::to_string_pretty(&wire).unwrap() + "\n").unwrap();
    }
}

#[test]
fn a_late_subscriber_sees_the_current_state_and_marks_its_own_session() {
    let dirs = dirs();
    let server = launch(&dirs);
    let address = server.address;
    let cookie = pair_cookie(&server);
    let owner = [("Cookie", cookie.as_str())];
    let owner_id = session_id(address, &owner);
    let token = access_token_for(address, &cookie, None);
    let second = [("Authorization", format!("Bearer {token}"))];
    let second: Vec<(&str, &str)> = second.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let second_id = session_id(address, &second);
    mint_pairing(address, &owner, &json!({"label": "Waiting"}));

    let mut ws = open_socket(address, &second);
    let snapshot = subscribe(&mut ws, "late")["payload"].clone();
    assert_eq!(snapshot["pairingLinks"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["pairingLinks"][0]["label"], "Waiting");
    assert_eq!(client(&snapshot, &second_id)["current"], true);
    assert_eq!(client(&snapshot, &owner_id)["current"], false);
    assert_eq!(client(&snapshot, &second_id)["connected"], true);
    assert_eq!(client(&snapshot, &owner_id)["connected"], false);
    let order: Vec<_> = snapshot["clientSessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|client| client["connected"].as_bool().unwrap())
        .collect();
    assert_eq!(order, [true, false], "connected sessions come first");
}

#[test]
fn a_session_without_access_read_is_refused() {
    let dirs = dirs();
    let server = launch(&dirs);
    let address = server.address;
    let cookie = pair_cookie(&server);
    let token = access_token_for(address, &cookie, Some(&["orchestration:read"]));
    let limited = [("Authorization", format!("Bearer {token}"))];
    let limited: Vec<(&str, &str)> = limited.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let mut ws = open_socket(address, &limited);
    let exit = call(&mut ws, "denied", "subscribeAuthAccess", json!({}));
    let error = &exit["cause"][0]["error"];
    assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{exit}");
    assert_eq!(error["requiredPermission"], "access:read");
}
