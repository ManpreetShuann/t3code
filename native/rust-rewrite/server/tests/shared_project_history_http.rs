//! Both clients read turns written by the same isolated native composer.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use uuid::Uuid;

const PROJECT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647100";
const LEFT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647101";
const RIGHT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647102";
const MODE: &str = "--enable-generated-project-composer";
const SHARED: &str = "--enable-shared-project-history";
const LIMIT: u64 = 256 * 1024;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Http {
    addr: SocketAddr,
    origin: String,
    cookie: String,
}

struct Response {
    status: u16,
    headers: String,
    body: String,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    fn json(&self, status: u16) -> Value {
        assert_eq!(self.status, status, "{}", self.body);
        assert_eq!(self.header("cache-control"), Some("private, no-store"));
        assert!(self.header("access-control-allow-origin").is_none());
        serde_json::from_str(&self.body).expect("JSON")
    }
}

impl Http {
    fn call(&self, method: &str, path: &str, body: Option<Value>, headers: &str) -> Response {
        let timeout = Duration::from_secs(6);
        let mut stream = TcpStream::connect_timeout(&self.addr, timeout).unwrap();
        stream.set_read_timeout(Some(timeout)).unwrap();
        stream.set_write_timeout(Some(timeout)).unwrap();
        let payload = body.map_or_else(String::new, |value| value.to_string());
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{headers}\r\n{payload}",
            payload.len(),
        )
        .unwrap();
        let mut raw = String::new();
        stream.take(LIMIT).read_to_string(&mut raw).unwrap();
        assert!((raw.len() as u64) < LIMIT);
        let (headers, body) = raw.split_once("\r\n\r\n").expect("HTTP header boundary");
        let status = headers
            .lines()
            .next()
            .unwrap()
            .split_ascii_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        Response {
            status,
            headers: headers.into(),
            body: body.into(),
        }
    }

    fn headers(&self, protocol: Option<&str>) -> String {
        let mut headers = format!("Host: {}\r\nOrigin: {}\r\n", self.addr, self.origin);
        if !self.cookie.is_empty() {
            headers.push_str(&format!("Cookie: {}\r\n", self.cookie));
        }
        if let Some(protocol) = protocol {
            headers.push_str(&format!("x-t3-orchestration-protocol: {protocol}\r\n"));
        }
        headers
    }

    fn native(&self, method: &str, path: &str, body: Option<Value>) -> Value {
        self.call(method, path, body, &self.headers(None)).json(200)
    }

    fn bounded(&self, thread: &str) -> Value {
        self.call("GET", &bounded(thread), None, &self.headers(Some("2")))
            .json(200)
    }
}

fn launch(with_shared: bool) -> (tempfile::TempDir, Server, Http) {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut command = Command::new(env!("CARGO_BIN_EXE_t3-native-server"));
    command
        .env_clear()
        .args(["--listen", "127.0.0.1:0", MODE])
        .env("T3_NATIVE_DESKTOP_BOOTSTRAP", &nonce)
        .env("TMPDIR", scratch.path())
        .current_dir(scratch.path())
        .stderr(Stdio::piped())
        .stdout(Stdio::null());
    if with_shared {
        command.arg(SHARED);
    }
    let mut server = Server(command.spawn().unwrap());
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
    let addr = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("server ready");
    assert!(addr.ip().is_loopback());
    let mut http = Http {
        addr,
        origin: format!("http://{addr}"),
        cookie: String::new(),
    };
    let login = http.call(
        "POST",
        AUTH_BROWSER_SESSION_PATH,
        Some(json!({"credential":nonce})),
        &http.headers(None),
    );
    let session = login.json(200);
    assert_eq!(session["authenticated"], true);
    assert_eq!(
        session["scopes"],
        json!(["orchestration:read", "native-projects:generated-composer"])
    );
    http.cookie = login
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .into();
    (scratch, server, http)
}

fn bounded(thread: &str) -> String {
    format!("/api/orchestration/threads/{thread}/bounded")
}

fn runs(thread: &str) -> String {
    format!("/api/native-projects/threads/{thread}/runs")
}

fn turns(thread: &str) -> String {
    format!("/api/native-projects/threads/{thread}/turns")
}

fn send(http: &Http, thread: &str, command: Uuid, prompt: &str) -> Value {
    http.native(
        "POST",
        &runs(thread),
        Some(json!({"commandId": command.to_string(), "text": prompt})),
    )
}

fn messages(snapshot: &Value) -> &[Value] {
    snapshot["projection"]["messages"].as_array().unwrap()
}

fn read_completion(http: &Http, command: Uuid) -> Value {
    let path = format!("{}/{command}", runs(LEFT));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let current = http.native("GET", &path, None);
        if current["phase"] == "completed" {
            return current["turn"].clone();
        }
        assert_eq!(current["phase"], "running");
        assert!(Instant::now() < deadline, "native turn did not settle");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn original_bounded_snapshot_reads_the_rust_composers_authoritative_turns() {
    let (_scratch, _server, http) = launch(true);
    let before = http.bounded(LEFT);
    assert_eq!(before["projection"]["thread"]["id"], LEFT);
    assert_eq!(before["projection"]["thread"]["projectId"], PROJECT);
    assert_eq!(before["historyCursor"], Value::Null);
    assert_eq!(before["hasMoreHistory"], false);
    assert_eq!(before["latestLocalTurnOrdinal"], Value::Null);
    assert!(messages(&before).is_empty());

    let command = Uuid::new_v4();
    let prompt = format!("A newly submitted generated-composer prompt: {command}");
    let answer_id = format!("fixture-project:reply:fixture-project:send:{LEFT}:{command}");
    let prompt_id = format!("fixture-project:message:{LEFT}:{command}");
    assert_eq!(send(&http, LEFT, command, &prompt)["phase"], "running");
    let admitted = http.bounded(LEFT);
    assert!(
        admitted["snapshotSequence"].as_u64().unwrap()
            > before["snapshotSequence"].as_u64().unwrap()
    );
    assert_eq!(
        messages(&admitted)
            .iter()
            .find(|row| row["id"] == prompt_id)
            .unwrap()["text"],
        prompt
    );
    // The 2s timer may expire under a slow host: distinguish by the very
    // same SQLite snapshot's run, not a racy second HTTP GET.
    if admitted["projection"]["runs"][0]["status"] != "completed" {
        assert!(
            !messages(&admitted)
                .iter()
                .any(|row| row["role"] == "assistant")
        );
    }
    assert!(messages(&http.bounded(RIGHT)).is_empty());

    let native = read_completion(&http, command);
    let page = http.native("GET", &turns(LEFT), None);
    assert_eq!(page["turns"], json!([native.clone()]));
    assert_eq!(native["commandId"], command.to_string());
    assert_eq!(native["text"], prompt);
    let finished = http.bounded(LEFT);
    assert!(
        finished["snapshotSequence"].as_u64().unwrap()
            >= admitted["snapshotSequence"].as_u64().unwrap()
    );
    let stored = messages(&finished);
    assert_eq!(stored.len(), 2);
    let user = stored.iter().find(|row| row["role"] == "user").unwrap();
    let assistant = stored
        .iter()
        .find(|row| row["role"] == "assistant")
        .unwrap();
    assert_eq!(user["id"], prompt_id);
    assert_eq!(assistant["id"], answer_id);
    assert_eq!(user["text"], native["text"]);
    assert_eq!(assistant["text"], native["reply"]);
    assert_eq!(assistant["streaming"], false);
    assert_eq!(user["threadId"], LEFT);
    assert_eq!(assistant["threadId"], LEFT);
    assert_eq!(user["runId"], assistant["runId"]);
    let items = finished["projection"]["visibleTurnItems"]
        .as_array()
        .unwrap();
    for row in [user, assistant] {
        assert!(
            items
                .iter()
                .any(|visible| visible["item"]["messageId"] == row["id"]
                    && visible["item"]["text"] == row["text"])
        );
    }
    assert_eq!(http.bounded(LEFT), finished);

    // Even reusing the client command ID in a neighboring thread must not
    // conflate the authoritative user records or the native history.
    let sibling_prompt = "An independent stopped synthetic prompt";
    assert_eq!(
        send(&http, RIGHT, command, sibling_prompt)["phase"],
        "running"
    );
    let stop = format!("{}/{command}/stop", runs(RIGHT));
    assert_eq!(http.native("POST", &stop, None)["phase"], "stopped");
    assert_eq!(http.native("GET", &turns(RIGHT), None)["turns"], json!([]));
    let sibling = http.bounded(RIGHT);
    let rows = messages(&sibling);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["role"], "user");
    assert_eq!(
        rows[0]["id"],
        format!("fixture-project:message:{RIGHT}:{command}")
    );
    assert_eq!(rows[0]["text"], sibling_prompt);
    assert_eq!(messages(&http.bounded(LEFT)), stored);
}

#[test]
fn shared_snapshot_is_opt_in_and_keeps_existing_auth_and_route_boundaries() {
    let (_scratch, _server, http) = launch(true);
    let path = bounded(LEFT);
    let expected = http.headers(Some("2"));
    for (headers, expected_status) in [
        (
            expected.replace(&format!("Cookie: {}\r\n", http.cookie), ""),
            401,
        ),
        (
            expected.replace(&format!("Origin: {}\r\n", http.origin), ""),
            403,
        ),
        (
            expected.replace(&http.origin, "http://foreign.invalid"),
            403,
        ),
        (
            expected.replace(&format!("Host: {}", http.addr), "Host: foreign.invalid"),
            403,
        ),
        (http.headers(None), 426),
        (http.headers(Some("1")), 426),
    ] {
        assert_eq!(
            http.call("GET", &path, None, &headers).status,
            expected_status
        );
    }
    let malformed = format!("{path}?unknown=1");
    assert_eq!(
        http.call("GET", &malformed, None, &expected).json(400)["code"],
        "invalid_request"
    );
    let client_query = format!("{path}?compactTurnItems=1&dedupeBodies=1&compactIds=1&deferWork=1");
    assert_eq!(
        http.call("GET", &client_query, None, &expected).json(200),
        http.bounded(LEFT)
    );
    let missing = bounded(&Uuid::new_v4().to_string());
    assert_eq!(
        http.call("GET", &missing, None, &expected).json(404)["code"],
        "not_found"
    );
    assert_eq!(
        http.call(
            "GET",
            &format!("/api/orchestration/threads/{LEFT}/history"),
            None,
            &expected,
        )
        .status,
        404
    );
    assert!(matches!(
        http.call("POST", &path, Some(json!({})), &expected).status,
        404 | 405
    ));
    let (_default_scratch, _default_server, standard) = launch(false);
    assert_eq!(
        standard
            .call("GET", &path, None, &standard.headers(Some("2")))
            .status,
        404
    );
}
