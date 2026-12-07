//! Real loopback checks for the explicitly generated composer binary mode.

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
const PROJECT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647100";
const LEFT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647101";
const RIGHT: &str = "b3ff42a1-86e2-42ae-9301-9a5dd9647102";
const MODE: &str = "--enable-generated-project-composer";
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
        .expect("generated server must report ready");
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

#[test]
fn generated_binary_serves_existing_composer_routes_without_legacy_mutations() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (mut server, mut http) = new_server(&scratch, &nonce);
    let login_body = json!({"credential": nonce});
    assert_eq!(
        http.call(
            "POST",
            AUTH_BROWSER_SESSION_PATH,
            Some("http://foreign.invalid"),
            None,
            Some(login_body.clone()),
        )
        .status,
        403,
    );
    http.request("GET", CATALOG, None).json(401);
    let login = http.request("POST", AUTH_BROWSER_SESSION_PATH, Some(login_body.clone()));
    let info = login.json(200);
    assert_eq!(info["authenticated"], true);
    assert_eq!(info["scopes"], info["permissions"]);
    assert_eq!(
        info["scopes"],
        json!(["orchestration:read", "native-projects:generated-composer"])
    );
    let cookie = login.header("set-cookie").expect("session cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    http.cookie = Some(cookie.split(';').next().unwrap().to_owned());
    assert_eq!(
        http.request("POST", AUTH_BROWSER_SESSION_PATH, Some(login_body))
            .status,
        401
    );
    assert_eq!(http.get(AUTH_SESSION_PATH)["authenticated"], true);
    for origin in [None, Some("http://foreign.invalid")] {
        http.call("GET", CATALOG, origin, http.cookie.as_deref(), None)
            .json(403);
    }

    let wrong_host = Http {
        address: http.address,
        origin: http.origin.clone(),
        host: "foreign.invalid".to_owned(),
        cookie: http.cookie.clone(),
    };
    wrong_host.request("GET", CATALOG, None).json(403);
    http.call(
        "GET",
        CATALOG,
        Some(&http.origin),
        Some("not-the-generated-session=invalid"),
        None,
    )
    .json(401);

    let catalog = http.get(CATALOG);
    assert_eq!(catalog["projects"].as_array().unwrap().len(), 1);
    assert_eq!(catalog["projects"][0]["id"], PROJECT);
    let listed = catalog["threads"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    for expected in [LEFT, RIGHT] {
        assert!(
            listed
                .iter()
                .any(|item| item["id"] == expected && item["projectId"] == PROJECT)
        );
    }

    let command = Uuid::new_v4().to_string();
    let missing = Uuid::new_v4().to_string();
    let left = run(LEFT);
    let right = run(RIGHT);
    let left_status = format!("{left}/{command}");
    let right_status = format!("{right}/{command}");
    let left_stop = format!("{left_status}/stop");
    let right_stop = format!("{right_status}/stop");
    let first = send(&command, "Disposable synthetic turn to stop");
    let prompt = "Disposable synthetic turn to finish café";
    let second = send(&command, prompt);
    let empty = json!({"turns": [], "before": null});
    let prefs = format!("{CATALOG}/threads/{LEFT}/composer-preferences");

    assert_eq!(
        http.get(&prefs),
        json!({"profile": "current-new", "model": "alternate"})
    );
    for (method, path, body) in [
        (
            "POST",
            format!("{CATALOG}/dispatch"),
            Some(json!({
                "type": "thread.archive", "threadId": LEFT, "commandId": missing
            })),
        ),
        (
            "PUT",
            prefs,
            Some(json!({"profile":"legacy-load","model":"baseline"})),
        ),
        ("POST", turns(LEFT), Some(first.clone())),
        ("POST", format!("{left_status}/permission"), None),
    ] {
        let response = http.request(method, &path, body);
        assert!(
            matches!(response.status, 404 | 405),
            "{method} {path}: {}",
            response.status
        );
    }
    assert_eq!(http.get(CATALOG), catalog);
    assert_eq!(http.get(&turns(LEFT)), empty);
    http.call("POST", &left, Some(&http.origin), None, Some(first.clone()))
        .json(401);
    http.call(
        "POST",
        &left,
        None,
        http.cookie.as_deref(),
        Some(first.clone()),
    )
    .json(403);
    http.request("POST", &run(&missing), Some(first.clone()))
        .json(404);
    http.request("GET", &turns(&missing), None).json(404);
    http.request("POST", &format!("{left}?plan=fixture"), Some(first.clone()))
        .json(400);

    for invalid in ["literal\rreturn", "literal\u{202e}override"] {
        http.request("POST", &left, Some(send(&command, invalid)))
            .json(400);
    }

    let running = json!({"phase": "running", "text": "", "turn": null});
    let stopped = json!({"phase": "stopped", "text": "", "turn": null});
    assert_eq!(
        http.request("POST", &left, Some(first.clone())).json(200),
        running
    );
    assert_eq!(http.get(&left_status), running);
    assert_eq!(http.request("POST", &left_stop, None).json(200), stopped);
    assert_eq!(http.get(&left_status), stopped);
    assert_eq!(http.request("POST", &left, Some(first)).json(200), stopped);
    assert_eq!(http.get(&turns(LEFT)), empty);

    // The same external command ID has its own independent scope in the other thread.
    http.request("GET", &right_status, None).json(404);
    assert_eq!(
        http.request("POST", &right, Some(second.clone())).json(200),
        running
    );
    assert_eq!(http.get(&turns(RIGHT)), empty);
    let deadline = Instant::now() + Duration::from_secs(8);
    let completed = loop {
        let state = http.get(&right_status);
        if state["phase"] == "completed" {
            break state;
        }
        assert_eq!(state, running);
        assert!(
            Instant::now() < deadline,
            "automatic completion did not settle"
        );
        thread::sleep(Duration::from_millis(30));
    };

    let reply = "Hello from the Rust preview.";
    let saved = json!({"ordinal": 1, "commandId": command, "text": prompt, "reply": reply});
    assert_eq!(
        completed,
        json!({"phase": "completed", "text": reply, "turn": saved})
    );
    assert_eq!(http.request("POST", &right_stop, None).json(200), completed);
    assert_eq!(
        http.request("POST", &right, Some(second)).json(200),
        completed
    );
    http.request("POST", &right, Some(send(&command, "Changed replay")))
        .json(409);
    http.request(
        "POST",
        &right,
        Some(send(&missing, "A second distinct turn")),
    )
    .json(409);
    assert_eq!(
        http.get(&turns(RIGHT)),
        json!({"turns": [saved], "before": null})
    );
    assert_eq!(http.get(&format!("{}?before=1", turns(RIGHT))), empty);
    assert_eq!(http.get(&turns(LEFT)), empty);
    assert_eq!(http.get(CATALOG), catalog);

    let mut catalog_dirs = std::fs::read_dir(scratch.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("t3-generated-catalog-"))
        })
        .collect::<Vec<_>>();
    assert_eq!(catalog_dirs.len(), 1);
    let catalog_db = catalog_dirs
        .pop()
        .unwrap()
        .join(t3_native_server::native_project_store::STORE_FILE);
    let legacy_count: u64 = rusqlite::Connection::open_with_flags(
        catalog_db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row("SELECT count(*) FROM chat_turns", [], |row| row.get(0))
    .unwrap();
    assert_eq!(legacy_count, 0, "generated turns must not mirror to legacy");

    // Send TERM only to the subprocess created above, then verify both
    // App-owned databases are removed before the process returns.
    assert!(
        Command::new("kill")
            .args(["-TERM", &server.0.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(
                status.success(),
                "generated server cleanup failed: {status}"
            );
            break;
        }
        assert!(Instant::now() < deadline, "generated server did not stop");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(std::fs::read_dir(scratch.path()).unwrap().next().is_none());
}
