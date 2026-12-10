//! Real pairing, persisted sessions, bearer and cookie authentication over the
//! HTTP routes and `/ws` of a server started against a temporary state
//! directory. No provider, external network or developer state is used.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::Sha256;

const TIMEOUT: Duration = Duration::from_secs(10);
const SIGNING_KEY: [u8; 32] = [7; 32];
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

fn pin_signing_key(state: &Path) {
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
    let secrets = state.join("secrets");
    fs::DirBuilder::new().mode(0o700).create(&secrets).unwrap();
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(secrets.join("server-signing-key.bin"))
        .unwrap();
    file.write_all(&SIGNING_KEY).unwrap();
}

fn launch(dirs: &Dirs, desktop_credential: Option<&str>) -> Server {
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
    if let Some(credential) = desktop_credential {
        command.env("T3_NATIVE_DESKTOP_BOOTSTRAP", credential);
    }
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

fn bearer(token: &str) -> [(&'static str, String); 1] {
    [("Authorization", format!("Bearer {token}"))]
}

fn with<'a>(pairs: &'a [(&'static str, String)]) -> Vec<(&'a str, &'a str)> {
    pairs.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

fn session_state(address: SocketAddr, auth: &[(&str, &str)]) -> Value {
    let response = get(address, "/api/auth/session", auth);
    assert_eq!(response.status, 200);
    let state = response.json();
    let name = if state["authenticated"] == true {
        "sessionSignedIn"
    } else {
        "sessionSignedOut"
    };
    assert_wire(&state, "responses", name);
    state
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
    if response.status == 200 {
        assert_wire(&response.json(), "responses", "accessToken");
    }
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
    assert_wire(&response.json(), "responses", "browserSession");
    cookie.split(';').next().unwrap().to_owned()
}

fn mint_pairing(address: SocketAddr, auth: &[(&str, &str)], body: &Value) -> Response {
    let response = post_json(address, "/api/auth/pairing-token", auth, body);
    if response.status == 200 {
        let name = if body.get("label").is_some() {
            "pairingCredential"
        } else {
            "pairingCredentialWithoutLabel"
        };
        assert_wire(&response.json(), "responses", name);
        assert_eq!(response.get("cache-control"), Some("no-store"));
    }
    response
}

fn access_token_for(address: SocketAddr, cookie: &str, scopes: Option<&[&str]>) -> String {
    let body = scopes.map_or(json!({}), |scopes| json!({"scopes": scopes}));
    let link = mint_pairing(address, &[("Cookie", cookie)], &body);
    assert_eq!(link.status, 200, "{}", link.body);
    let credential = link.json()["credential"].as_str().unwrap().to_owned();
    let exchange = exchange_bootstrap(address, &credential, None);
    assert_eq!(exchange.status, 200, "{}", exchange.body);
    exchange.json()["access_token"].as_str().unwrap().to_owned()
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
    for _ in 0..32 {
        let (opcode, bytes) = read_frame(ws);
        assert_eq!(opcode, 1, "socket closed: {bytes:?}");
        let frame: Value = serde_json::from_slice(&bytes).unwrap();
        if frame["_tag"] == "Exit" && frame["requestId"] == id {
            return frame["exit"].clone();
        }
    }
    panic!("no reply to {tag}");
}

fn ws_ticket(address: SocketAddr, auth: &[(&str, &str)]) -> String {
    let response = post_json(address, "/api/auth/websocket-ticket/rpc", auth, &json!({}));
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.get("cache-control"), Some("no-store"));
    assert_wire(&response.json(), "responses", "webSocketTicket");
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

fn database(state: &Path) -> Connection {
    let connection = Connection::open(state.join("statev2.sqlite")).unwrap();
    connection.busy_timeout(Duration::from_secs(5)).unwrap();
    connection
}

fn sign(claims: &Value) -> String {
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    let mut mac = Hmac::<Sha256>::new_from_slice(&SIGNING_KEY).unwrap();
    mac.update(payload.as_bytes());
    format!(
        "{payload}.{}",
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    )
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn fixtures() -> Value {
    serde_json::from_str(include_str!("../fixtures/auth-real-wire.json")).unwrap()
}

/// Keys and value kinds, with an array reduced to the shape of its first item.
fn shape(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), shape(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.first().map(shape).into_iter().collect()),
        Value::String(_) => json!("string"),
        Value::Number(_) => json!("number"),
        Value::Bool(_) => json!("bool"),
        Value::Null => json!("null"),
    }
}

/// The live body has the keys and kinds of a fixture the original codecs accept.
fn assert_wire(live: &Value, section: &str, name: &str) {
    let fixture = &fixtures()[section][name];
    let fixture = if section == "errors" {
        &fixture["body"]
    } else {
        fixture
    };
    assert_eq!(shape(live), shape(fixture), "{section}.{name}");
}

const ADMIN: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "source-control:write",
    "filesystem:read",
    "filesystem:write",
    "relay:read",
    "access:read",
    "access:write",
    "relay:write",
    "relay:configure",
];

#[test]
fn a_pairing_link_becomes_a_cookie_session_then_a_bearer_session_that_drives_the_socket() {
    let dirs = dirs();
    let server = launch(&dirs, None);
    let address = server.address;

    let signed_out = session_state(address, &[]);
    assert_eq!(signed_out["authenticated"], false);
    assert_eq!(signed_out["auth"]["policy"], "loopback-browser");
    assert_eq!(
        signed_out["auth"]["bootstrapMethods"],
        json!(["one-time-token"])
    );
    assert_eq!(
        signed_out["auth"]["serverUpdateScope"],
        "environment:maintain"
    );

    let cookie = pair_cookie(&server);
    let state = session_state(address, &[("Cookie", &cookie)]);
    assert_eq!(state["authenticated"], true);
    assert_eq!(state["sessionMethod"], "browser-session-cookie");
    assert_eq!(state["permissions"], json!(ADMIN));
    assert!(state["sessionId"].as_str().unwrap().len() == 36);
    assert_eq!(
        state["scopes"],
        json!([
            "orchestration:read",
            "orchestration:operate",
            "terminal:operate",
            "relay:read",
            "access:read",
            "access:write",
            "relay:write"
        ])
    );

    let link = mint_pairing(
        address,
        &[("Cookie", &cookie)],
        &json!({"label": "Test phone"}),
    );
    assert_eq!(link.status, 200, "{}", link.body);
    let link = link.json();
    let credential = link["credential"].as_str().unwrap();
    assert_eq!(credential.len(), 12);
    assert_eq!(link["label"], "Test phone");
    assert!(link["id"].is_string() && link["expiresAt"].is_string());

    let exchange = exchange_bootstrap(
        address,
        credential,
        Some("orchestration:read filesystem:read"),
    );
    assert_eq!(exchange.status, 200, "{}", exchange.body);
    assert_eq!(exchange.get("cache-control"), Some("no-store"));
    let exchange = exchange.json();
    assert_eq!(exchange["token_type"], "Bearer");
    assert_eq!(exchange["issued_token_type"], ACCESS_TOKEN);
    assert_eq!(exchange["scope"], "orchestration:read filesystem:read");
    assert!((29..=30).contains(&(exchange["expires_in"].as_i64().unwrap() / 86_400)));
    let token = exchange["access_token"].as_str().unwrap().to_owned();

    let auth = bearer(&token);
    let auth = with(&auth);
    let state = session_state(address, &auth);
    assert_eq!(state["authenticated"], true);
    assert_eq!(state["sessionMethod"], "bearer-access-token");
    assert_eq!(
        state["permissions"],
        json!(["orchestration:read", "filesystem:read"])
    );

    let refused = post_json(address, "/api/auth/pairing-token", &auth, &json!({}));
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json()["requiredPermission"], "access:write");
    assert_wire(&refused.json(), "errors", "scopeRequired");

    let mut ws = open_socket(address, &auth);
    let probe = call(&mut ws, "1", "server.probe", json!({}));
    assert_eq!(probe["_tag"], "Success");
    let found = call(
        &mut ws,
        "2",
        "projects.searchEntries",
        json!({"cwd": dirs.workspace, "query": "hello", "limit": 5}),
    );
    assert_eq!(found["_tag"], "Success", "{found}");
    let denied = call(
        &mut ws,
        "3",
        "projects.writeFile",
        json!({"cwd": dirs.workspace, "relativePath": "x.txt", "contents": "no"}),
    );
    assert_eq!(denied["_tag"], "Failure", "{denied}");
    assert!(
        serde_json::to_string(&denied)
            .unwrap()
            .contains("filesystem:write")
    );
    assert!(!dirs.workspace.join("x.txt").exists());

    let (status, mut direct) = upgrade(
        address,
        "orchestrationProtocol=2",
        &[("Authorization", &format!("Bearer {token}"))],
    );
    assert_eq!(
        status, 101,
        "a bearer header opens the socket without a ticket"
    );
    assert_eq!(
        call(&mut direct, "1", "server.probe", json!({}))["_tag"],
        "Success"
    );
}

#[test]
fn pairing_codes_are_single_use_and_unknown_requests_are_refused() {
    let dirs = dirs();
    let server = launch(&dirs, None);
    let address = server.address;
    let cookie = pair_cookie(&server);

    let reused = post_json(
        address,
        "/api/auth/browser-session",
        &[],
        &json!({"credential": server.pairing_token.as_deref().unwrap()}),
    );
    assert_eq!(reused.status, 401);
    let body = reused.json();
    assert_eq!(body["_tag"], "EnvironmentAuthInvalidError");
    assert_eq!(body["code"], "auth_invalid");
    assert_eq!(body["reason"], "invalid_credential");
    assert_eq!(body["traceId"].as_str().unwrap().len(), 32);
    assert_wire(&body, "errors", "authInvalid");

    let link = mint_pairing(address, &[("Cookie", &cookie)], &json!({}));
    let credential = link.json()["credential"].as_str().unwrap().to_owned();
    assert_eq!(exchange_bootstrap(address, &credential, None).status, 200);
    assert_eq!(exchange_bootstrap(address, &credential, None).status, 401);

    let missing = post_json(address, "/api/auth/pairing-token", &[], &json!({}));
    assert_eq!(missing.status, 401);
    assert_eq!(missing.json()["reason"], "missing_credential");
    assert_wire(&missing.json(), "errors", "authMissing");
    let forged = post_json(
        address,
        "/api/auth/pairing-token",
        &[("Authorization", "Bearer eyJ2IjoxfQ.AAAA")],
        &json!({}),
    );
    assert_eq!(forged.status, 401);
    assert_eq!(forged.json()["reason"], "invalid_credential");

    let dpop = get(
        address,
        "/api/auth/session",
        &[("Authorization", "DPoP abc")],
    );
    assert_eq!(dpop.json()["authenticated"], false);
    let challenged = post_json(
        address,
        "/api/auth/pairing-token",
        &[("Authorization", "DPoP abc")],
        &json!({}),
    );
    assert_eq!(challenged.status, 401);
    assert_eq!(challenged.get("www-authenticate"), Some("DPoP"));
    assert_eq!(challenged.json()["dpopFailureReason"], "invalid_proof");
    assert_wire(&challenged.json(), "errors", "authDpop");

    let link = mint_pairing(
        address,
        &[("Cookie", &cookie)],
        &json!({"scopes": ["orchestration:read"]}),
    );
    let credential = link.json()["credential"].as_str().unwrap().to_owned();
    let widened = exchange_bootstrap(address, &credential, Some("orchestration:operate"));
    assert_eq!(widened.status, 400);
    assert_eq!(widened.json()["reason"], "scope_not_granted");
    assert_wire(&widened.json(), "errors", "scopeNotGranted");
    let malformed = exchange_bootstrap(address, &credential, Some("a  b"));
    assert_eq!(malformed.status, 400);
    assert_eq!(malformed.json()["reason"], "invalid_scope");
    assert_wire(&malformed.json(), "errors", "invalidScope");
    assert_eq!(
        exchange_bootstrap(address, &credential, Some("orchestration:read")).status,
        200,
        "a refused exchange does not spend the link"
    );

    let empty = post_json(
        address,
        "/api/auth/pairing-token",
        &[("Cookie", &cookie)],
        &json!({"scopes": []}),
    );
    assert_eq!(empty.status, 400);
    assert_eq!(empty.json()["reason"], "invalid_scope");
    let repeated = post_json(
        address,
        "/api/auth/pairing-token",
        &[("Cookie", &cookie)],
        &json!({"scopes": ["orchestration:read", "orchestration:read"]}),
    );
    assert_eq!(repeated.status, 400);
}

#[test]
fn expired_revoked_and_foreign_credentials_fail() {
    let dirs = dirs();
    pin_signing_key(&dirs.state);
    let server = launch(&dirs, None);
    let address = server.address;
    let cookie = pair_cookie(&server);
    let db = database(&dirs.state);

    db.execute(
        "INSERT INTO auth_pairing_links (id, credential, method, scopes, subject, label, \
         created_at, expires_at) VALUES ('old', 'EXPIREDCODE2', 'one-time-token', \
         '[\"orchestration:read\"]', 'one-time-token', NULL, '2000-01-01T00:00:00.000Z', \
         '2000-01-01T00:05:00.000Z')",
        [],
    )
    .unwrap();
    assert_eq!(
        exchange_bootstrap(address, "EXPIREDCODE2", None).status,
        401
    );

    db.execute(
        "INSERT INTO auth_pairing_links (id, credential, method, scopes, subject, label, \
         created_at, expires_at) VALUES ('legacy', 'LEGACYCADE23', 'one-time-token', \
         '[\"orchestration:read\"]', 'one-time-token', NULL, '2000-01-01T00:00:00.000Z', \
         '2999-01-01T00:00:00.000Z')",
        [],
    )
    .unwrap();
    let legacy = exchange_bootstrap(address, "legacy-cade23", None);
    assert_eq!(
        legacy.status, 200,
        "a code the original stored in clear still redeems"
    );

    let revoked_link = mint_pairing(address, &[("Cookie", &cookie)], &json!({}));
    let revoked_link = revoked_link.json();
    let revoke = post_json(
        address,
        "/api/auth/pairing-links/revoke",
        &[("Cookie", &cookie)],
        &json!({"id": revoked_link["id"]}),
    );
    assert_eq!(revoke.json(), json!({"revoked": true}));
    assert_wire(&revoke.json(), "responses", "pairingLinkRevoke");
    assert_eq!(
        exchange_bootstrap(address, revoked_link["credential"].as_str().unwrap(), None).status,
        401
    );
    assert_eq!(
        post_json(
            address,
            "/api/auth/pairing-links/revoke",
            &[("Cookie", &cookie)],
            &json!({"id": revoked_link["id"]}),
        )
        .json(),
        json!({"revoked": false})
    );

    let issued = now_ms() - 120_000;
    db.execute(
        "INSERT INTO auth_sessions (session_id, subject, scopes, method, client_device_type, \
         issued_at, expires_at) VALUES ('11111111-1111-4111-8111-111111111111', 'one-time-token', \
         '[\"orchestration:read\"]', 'bearer-access-token', 'unknown', '2000-01-01T00:00:00.000Z', \
         '2999-01-01T00:00:00.000Z')",
        [],
    )
    .unwrap();
    let claims = |exp: i64, sid: &str| {
        sign(&json!({
            "v": 1, "kind": "session", "sid": sid, "sub": "one-time-token",
            "scopes": ["orchestration:read"], "method": "bearer-access-token",
            "iat": issued, "exp": exp,
        }))
    };
    let valid = claims(now_ms() + 60_000, "11111111-1111-4111-8111-111111111111");
    let auth = bearer(&valid);
    assert_eq!(session_state(address, &with(&auth))["authenticated"], true);
    let expired = claims(now_ms() - 1_000, "11111111-1111-4111-8111-111111111111");
    let auth = bearer(&expired);
    assert_eq!(session_state(address, &with(&auth))["authenticated"], false);
    let unknown = claims(now_ms() + 60_000, "22222222-2222-4222-8222-222222222222");
    let auth = bearer(&unknown);
    assert_eq!(session_state(address, &with(&auth))["authenticated"], false);
    let tampered = format!("{}x", valid);
    let auth = bearer(&tampered);
    assert_eq!(session_state(address, &with(&auth))["authenticated"], false);

    let token = access_token_for(
        address,
        &cookie,
        Some(&["orchestration:read", "access:write"]),
    );
    let auth = bearer(&token);
    let auth = with(&auth);
    let mut ws = open_socket(address, &auth);
    assert_eq!(
        call(&mut ws, "1", "server.probe", json!({}))["_tag"],
        "Success"
    );
    let sid = session_state(address, &auth)["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();

    let own = post_json(
        address,
        "/api/auth/clients/revoke",
        &auth,
        &json!({"sessionId": sid}),
    );
    assert_eq!(own.status, 403);
    assert_eq!(own.json()["_tag"], "EnvironmentOperationForbiddenError");
    assert_eq!(own.json()["reason"], "current_session_revoke_not_allowed");
    assert_wire(&own.json(), "errors", "currentSessionRevoke");

    let revoked = post_json(
        address,
        "/api/auth/clients/revoke",
        &[("Cookie", &cookie)],
        &json!({"sessionId": sid}),
    );
    assert_eq!(revoked.json(), json!({"revoked": true}));
    assert_eq!(session_state(address, &auth)["authenticated"], false);
    assert_eq!(
        post_json(address, "/api/auth/websocket-ticket/rpc", &auth, &json!({})).status,
        401
    );
    let started = Instant::now();
    let (opcode, close) = read_frame(&mut ws);
    assert_eq!(opcode, 8, "revoking a session closes its open socket");
    assert!(String::from_utf8_lossy(&close).contains("Session revoked"));
    assert!(started.elapsed() < Duration::from_secs(5));

    let other = access_token_for(address, &cookie, None);
    let count = post_json(
        address,
        "/api/auth/clients/revoke-others",
        &[("Cookie", &cookie)],
        &json!({}),
    );
    assert_eq!(count.status, 200);
    assert!(count.json()["revokedCount"].as_i64().unwrap() >= 1);
    assert_wire(&count.json(), "responses", "otherClientsRevoke");
    let auth = bearer(&other);
    assert_eq!(session_state(address, &with(&auth))["authenticated"], false);
    assert_eq!(
        session_state(address, &[("Cookie", &cookie)])["authenticated"],
        true
    );
}

#[test]
fn websocket_tickets_are_bound_to_a_live_session_and_the_protocol_is_checked_first() {
    let dirs = dirs();
    let server = launch(&dirs, None);
    let address = server.address;
    let cookie = pair_cookie(&server);
    let auth = [("Cookie", cookie.as_str())];

    let (status, _) = upgrade(address, "", &[]);
    assert_eq!(
        status, 426,
        "an old client is told to update before it is asked to sign in"
    );
    let (status, _) = upgrade(address, "orchestrationProtocol=2", &[]);
    assert_eq!(status, 401);
    let (status, _) = upgrade(
        address,
        "orchestrationProtocol=2&wsTicket=not-a-ticket",
        &[],
    );
    assert_eq!(status, 401);
    let (status, _) = upgrade(
        address,
        "orchestrationProtocol=2",
        &[("Origin", "http://evil.invalid")],
    );
    assert_eq!(status, 403);

    let media = post_json(
        address,
        "/api/auth/websocket-ticket/media",
        &auth,
        &json!({}),
    );
    assert_eq!(media.status, 200);
    let media = media.json()["ticket"].as_str().unwrap().to_owned();
    let (status, _) = upgrade(
        address,
        &format!("orchestrationProtocol=2&wsTicket={media}"),
        &[],
    );
    assert_eq!(status, 401, "a media ticket does not open the RPC socket");

    let ticket = ws_ticket(address, &auth);
    let query = format!("orchestrationProtocol=2&wsTicket={ticket}");
    let (status, mut ws) = upgrade(address, &query, &[]);
    assert_eq!(status, 101);
    assert_eq!(
        call(&mut ws, "1", "server.probe", json!({}))["_tag"],
        "Success"
    );
    let (status, _) = upgrade(address, &query, &[]);
    assert_eq!(
        status, 101,
        "a ticket is reusable until it expires, like the original's"
    );

    let hosted = get(
        address,
        "/api/auth/session",
        &[("Cookie", &cookie), ("Origin", "http://evil.invalid")],
    );
    assert_eq!(hosted.status, 403);
}

#[test]
fn sessions_and_spent_links_survive_a_restart_and_secrets_are_stored_hashed() {
    let dirs = dirs();
    let (token, spent, session_id) = {
        let server = launch(&dirs, None);
        let address = server.address;
        let cookie = pair_cookie(&server);
        let link = mint_pairing(address, &[("Cookie", &cookie)], &json!({}));
        let spent = link.json()["credential"].as_str().unwrap().to_owned();
        let exchange = exchange_bootstrap(address, &spent, None).json();
        let token = exchange["access_token"].as_str().unwrap().to_owned();
        let auth = bearer(&token);
        let session_id = session_state(address, &with(&auth))["sessionId"]
            .as_str()
            .unwrap()
            .to_owned();
        let unspent =
            mint_pairing(address, &[("Cookie", &cookie)], &json!({})).json()["credential"]
                .as_str()
                .unwrap()
                .to_owned();
        let db = database(&dirs.state);
        let stored: Vec<String> = db
            .prepare("SELECT credential FROM auth_pairing_links")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(stored.len() >= 3);
        assert!(stored.iter().all(|value| value.starts_with("sha256:")));
        assert!(!stored.iter().any(|value| value.contains(&unspent)));
        let scopes: String = db
            .query_row(
                "SELECT scopes FROM auth_sessions WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(scopes.contains("orchestration:read"));
        let columns: Vec<String> = db
            .prepare("SELECT name FROM pragma_table_info('auth_sessions')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(!columns.iter().any(|name| name.contains("token")));
        let key = dirs.state.join("secrets/server-signing-key.bin");
        assert_eq!(fs::read(&key).unwrap().len(), 32);
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        (token, spent, session_id)
    };

    let server = launch(&dirs, None);
    let address = server.address;
    assert!(
        server.pairing_token.is_some(),
        "a restart prints a new link"
    );
    let auth = bearer(&token);
    let auth = with(&auth);
    let state = session_state(address, &auth);
    assert_eq!(state["authenticated"], true);
    assert_eq!(state["sessionId"], session_id);
    let mut ws = open_socket(address, &auth);
    assert_eq!(
        call(&mut ws, "1", "server.probe", json!({}))["_tag"],
        "Success"
    );
    assert_eq!(exchange_bootstrap(address, &spent, None).status, 401);

    let db = database(&dirs.state);
    let connected: Option<String> = db
        .query_row(
            "SELECT last_connected_at FROM auth_sessions WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(connected.is_some(), "a socket stamps last_connected_at");
}

#[test]
fn the_desktop_bootstrap_credential_is_reusable_and_replaces_its_previous_bearer_session() {
    let dirs = dirs();
    let credential = "ab".repeat(32);
    let server = launch(&dirs, Some(&credential));
    let address = server.address;
    assert!(
        server.pairing_token.is_none(),
        "the launcher already holds the credential"
    );
    assert_eq!(
        session_state(address, &[])["auth"]["policy"],
        "desktop-managed-local"
    );

    let first = post_json(
        address,
        "/api/auth/browser-session",
        &[],
        &json!({"credential": credential}),
    );
    assert_eq!(first.status, 200);
    assert_eq!(first.json()["permissions"], json!(ADMIN));
    let second = post_json(
        address,
        "/api/auth/browser-session",
        &[],
        &json!({"credential": credential}),
    );
    assert_eq!(
        second.status, 200,
        "the bootstrap credential can be exchanged again"
    );

    let one = exchange_bootstrap(address, &credential, None).json()["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let auth = bearer(&one);
    assert_eq!(session_state(address, &with(&auth))["authenticated"], true);
    let two = exchange_bootstrap(address, &credential, None).json()["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(session_state(address, &with(&auth))["authenticated"], false);
    let auth = bearer(&two);
    assert_eq!(session_state(address, &with(&auth))["authenticated"], true);

    assert_eq!(
        post_json(
            address,
            "/api/auth/browser-session",
            &[],
            &json!({"credential": "00".repeat(32)})
        )
        .status,
        401
    );
}
