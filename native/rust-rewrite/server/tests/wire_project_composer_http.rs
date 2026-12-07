//! Real loopback check for opt-in composer requests carried by an in-memory ACP peer.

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
use t3_native_protocol::{AUTH_BROWSER_SESSION_PATH, AUTH_SESSION_PATH};
use uuid::Uuid;

const CATALOG: &str = "/api/native-projects";
const LEFT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647101";
const RIGHT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647102";
const MODE: &str = "--enable-wire-project-composer";
const LIMIT: u64 = 64 * 1024;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn binary() -> Command {
    let mut process = Command::new(env!("CARGO_BIN_EXE_t3-native-server"));
    process.env_clear().args(["--listen", "127.0.0.1:0", MODE]);
    process
}

struct Http {
    address: SocketAddr,
    origin: String,
    host: String,
    cookie: Option<String>,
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

    fn json(&self, expected: u16) -> Value {
        assert_eq!(self.status, expected, "response body: {}", self.body);
        assert_eq!(self.header("cache-control"), Some("private, no-store"));
        assert!(self.header("access-control-allow-origin").is_none());
        serde_json::from_str(&self.body).expect("JSON response")
    }
}

impl Http {
    fn call(
        &self,
        method: &str,
        path: &str,
        origin: Option<&str>,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> Response {
        let timeout = Duration::from_secs(6);
        let mut connection = TcpStream::connect_timeout(&self.address, timeout).unwrap();
        connection.set_read_timeout(Some(timeout)).unwrap();
        connection.set_write_timeout(Some(timeout)).unwrap();
        let payload = body.map_or_else(String::new, |body| body.to_string());
        write!(
            connection,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.host,
            payload.len()
        )
        .unwrap();
        if !payload.is_empty() {
            write!(connection, "Content-Type: application/json\r\n").unwrap();
        }
        if let Some(origin) = origin {
            write!(connection, "Origin: {origin}\r\n").unwrap();
        }
        if let Some(cookie) = cookie {
            write!(connection, "Cookie: {cookie}\r\n").unwrap();
        }
        write!(connection, "\r\n{payload}").unwrap();
        let mut raw = String::new();
        connection.take(LIMIT).read_to_string(&mut raw).unwrap();
        assert!(
            (raw.len() as u64) < LIMIT,
            "HTTP response exceeds test bound"
        );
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
            headers: headers.to_owned(),
            body: body.to_owned(),
        }
    }

    fn request(&self, method: &str, path: &str, body: Option<Value>) -> Response {
        self.call(
            method,
            path,
            Some(&self.origin),
            self.cookie.as_deref(),
            body,
        )
    }

    fn get(&self, path: &str) -> Value {
        self.request("GET", path, None).json(200)
    }
}

fn new_server(scratch: &tempfile::TempDir, nonce: &str) -> (Server, Http) {
    let mut server = Server(
        binary()
            .env("T3_NATIVE_DESKTOP_BOOTSTRAP", nonce)
            .env("TMPDIR", scratch.path())
            .current_dir(scratch.path())
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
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
    let address = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("wire composer server must report ready");
    assert!(address.ip().is_loopback());
    let http = Http {
        address,
        origin: format!("http://{address}"),
        host: address.to_string(),
        cookie: None,
    };
    (server, http)
}

fn run(thread: &str) -> String {
    format!("{CATALOG}/threads/{thread}/runs")
}

fn turns(thread: &str) -> String {
    format!("{CATALOG}/threads/{thread}/turns")
}

fn send(command: &str, text: &str) -> Value {
    json!({"commandId": command, "text": text})
}

const REPLY: &str = "Generated ACP preview reply. No live provider was contacted.";

fn running() -> Value {
    json!({"phase": "running", "text": "", "turn": null})
}

fn stopped() -> Value {
    json!({"phase": "stopped", "text": "", "turn": null})
}

fn completed_row(command: &str, text: &str) -> Value {
    json!({"ordinal": 1, "commandId": command, "text": text, "reply": REPLY})
}

fn completed(row: &Value) -> Value {
    json!({"phase": "completed", "text": REPLY, "turn": row})
}

fn wait_for_completion(http: &Http, path: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = http.get(path);
        if state["phase"] == "completed" {
            return state;
        }
        assert_eq!(state, running(), "{path} should finish automatically");
        assert!(
            Instant::now() < deadline,
            "{path} automatic completion did not settle"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn wire_composer_replays_one_completed_or_stopped_turn_per_thread() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, mut http) = new_server(&scratch, &nonce);
    let credential = json!({"credential": nonce});
    http.request("GET", CATALOG, None).json(401);
    assert_eq!(
        http.call(
            "POST",
            AUTH_BROWSER_SESSION_PATH,
            Some("http://foreign.invalid"),
            None,
            Some(credential.clone()),
        )
        .status,
        403
    );
    let login = http.request("POST", AUTH_BROWSER_SESSION_PATH, Some(credential));
    let info = login.json(200);
    assert_eq!(info["authenticated"], true);
    assert_eq!(
        info["scopes"],
        json!(["orchestration:read", "native-projects:generated-composer"])
    );
    let cookie = login.header("set-cookie").expect("session cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    http.cookie = Some(cookie.split(';').next().unwrap().to_owned());
    assert_eq!(http.get(AUTH_SESSION_PATH)["authenticated"], true);
    http.call("GET", CATALOG, None, http.cookie.as_deref(), None)
        .json(403);
    let wrong_host = Http {
        address: http.address,
        origin: http.origin.clone(),
        host: "foreign.invalid".to_owned(),
        cookie: http.cookie.clone(),
    };
    wrong_host.request("GET", CATALOG, None).json(403);

    let catalog = http.get(CATALOG);
    let items = catalog["threads"].as_array().expect("seeded threads");
    assert_eq!(items.len(), 2);
    for id in [LEFT, RIGHT] {
        assert!(items.iter().any(|item| item["id"] == id));
    }

    // Reuse one external command ID on separate seeded threads to verify
    // that the reply, Stop, and replay do not cross thread boundaries.
    let command = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    let left = run(LEFT);
    let right = run(RIGHT);
    let left_status = format!("{left}/{command}");
    let right_status = format!("{right}/{command}");
    let left_text = "Isolated wire integration café";
    let left_payload = send(&command, left_text);
    let right_payload = send(&command, "Disposable wire turn to stop");
    let empty = json!({"turns": [], "before": null});
    assert_eq!(http.get(&turns(LEFT)), empty);
    assert_eq!(http.get(&turns(RIGHT)), empty);

    assert_eq!(
        http.request("POST", &left, Some(left_payload.clone()))
            .json(200),
        running()
    );
    http.request("GET", &right_status, None).json(404);
    let left_row = completed_row(&command, left_text);
    let left_done = completed(&left_row);
    assert_eq!(wait_for_completion(&http, &left_status), left_done);

    assert_eq!(
        http.request("POST", &right, Some(right_payload.clone()))
            .json(200),
        running()
    );
    let right_stop = format!("{right_status}/stop");
    assert_eq!(http.request("POST", &right_stop, None).json(200), stopped());
    assert_eq!(http.get(&right_status), stopped());
    assert_eq!(http.request("POST", &right_stop, None).json(200), stopped());

    for (path, exact, expected) in [
        (&left, left_payload, left_done),
        (&right, right_payload, stopped()),
    ] {
        assert_eq!(http.request("POST", path, Some(exact)).json(200), expected);
        http.request("POST", path, Some(send(&command, "Changed replay")))
            .json(409);
        http.request("POST", path, Some(send(&other, "Second distinct turn")))
            .json(409);
        http.request("GET", &format!("{path}/{other}"), None)
            .json(404);
    }
    assert_eq!(
        http.get(&turns(LEFT)),
        json!({"turns": [left_row], "before": null})
    );
    assert_eq!(http.get(&turns(RIGHT)), empty);
    assert_eq!(http.get(CATALOG), catalog);
}
