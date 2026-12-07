//! Restart proof for the opt-in ordinary native synthetic routes. The child
//! has a cleared environment and only owns its disposable catalog.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use uuid::Uuid;

const CATALOG: &str = "/api/native-projects";
const DISPATCH: &str = "/api/native-projects/dispatch";
const HTTP_LIMIT: u64 = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(6);

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Http {
    address: SocketAddr,
    cookie: Option<String>,
}

impl Http {
    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Response {
        let mut stream = TcpStream::connect_timeout(&self.address, TIMEOUT).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        let payload = body.map_or_else(String::new, Value::to_string);
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nConnection: close\r\nContent-Length: {}\r\n",
            payload.len(),
            addr = self.address,
        )
        .unwrap();
        if let Some(cookie) = &self.cookie {
            write!(stream, "Cookie: {cookie}\r\n").unwrap();
        }
        if body.is_some() {
            write!(stream, "Content-Type: application/json\r\n").unwrap();
        }
        write!(stream, "\r\n{payload}").unwrap();
        let mut raw = String::new();
        stream
            .take(HTTP_LIMIT + 1)
            .read_to_string(&mut raw)
            .unwrap();
        assert!((raw.len() as u64) <= HTTP_LIMIT);
        let (head, body) = raw.split_once("\r\n\r\n").unwrap();
        let status = head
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
            headers: head.to_owned(),
            body: body.to_owned(),
        }
    }

    fn login(&mut self, nonce: &str) {
        let response = self.request(
            "POST",
            AUTH_BROWSER_SESSION_PATH,
            Some(&json!({
                "credential": nonce,
            })),
        );
        let body = response.json(200);
        assert_eq!(body["authenticated"], true);
        assert!(
            body["scopes"]
                .as_array()
                .unwrap()
                .contains(&json!("native-projects:synthetic-chat"))
        );
        let cookie = response.header("set-cookie").expect("session cookie");
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
        self.cookie = Some(cookie.split(';').next().unwrap().to_owned());
    }

    fn poll(&self, path: &str, phase: &str, accept: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let body = self.request("GET", path, None).json(200);
            if accept(&body) {
                return body;
            }
            assert!(
                matches!(
                    body["phase"].as_str(),
                    Some("running" | "stopping" | "committing")
                ),
                "reached another terminal phase before {phase}: {body}"
            );
            assert!(Instant::now() < deadline, "did not reach {phase}");
            thread::sleep(Duration::from_millis(15));
        }
    }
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
        assert_eq!(self.status, status, "response body: {}", self.body);
        assert_eq!(self.header("cache-control"), Some("private, no-store"));
        assert!(self.header("access-control-allow-origin").is_none());
        serde_json::from_str(&self.body).unwrap()
    }
}

fn launch(scratch: &Path, catalog: &Path) -> (Server, Http, String) {
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_t3-native-server"))
            .env_clear()
            .env("T3_NATIVE_DESKTOP_BOOTSTRAP", &nonce)
            .env("TMPDIR", scratch)
            .current_dir(scratch)
            .args([
                "--listen",
                "127.0.0.1:0",
                "--native-project-metadata",
                "--enable-synthetic-project-chat",
                "--state-dir",
            ])
            .arg(catalog)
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
                .and_then(|(addr, _)| addr.parse::<SocketAddr>().ok())
            {
                let _ = tx.try_send(address);
            }
        }
    });
    let address = rx.recv_timeout(TIMEOUT).expect("ordinary listener ready");
    assert!(address.ip().is_loopback());
    (
        server,
        Http {
            address,
            cookie: None,
        },
        nonce,
    )
}

fn uuid() -> String {
    Uuid::new_v4().to_string()
}

#[test]
fn settled_stop_is_terminal_after_fresh_listener_without_storing_a_turn() {
    let scratch = tempfile::tempdir().unwrap();
    let catalog = scratch.path().join("catalog");
    fs::create_dir(&catalog).unwrap();
    fs::set_permissions(&catalog, fs::Permissions::from_mode(0o700)).unwrap();
    let project = uuid();
    let left = uuid();
    let right = uuid();
    let command = uuid();
    let permission_command = uuid();
    let turns = format!("{CATALOG}/threads/{left}/turns");
    let left_runs = format!("{CATALOG}/threads/{left}/runs");
    let right_runs = format!("{CATALOG}/threads/{right}/runs");
    let left_run = format!("{left_runs}/{command}");
    let right_run = format!("{right_runs}/{command}");
    let permission_run = format!("{left_runs}/{permission_command}");
    let permission_start = format!("{left_runs}?permission=fixture");
    let ordinary_input = json!({
        "commandId": command,
        "text": "Disposable exact stopped prompt café",
        "profile": "legacy-load",
        "model": "baseline",
        "mode": "standard",
    });
    let permission_input = json!({
        "commandId": permission_command,
        "text": "Disposable permission run; do not grant it",
    });
    let stopped = json!({"phase": "stopped", "text": "", "turn": null});
    let empty = json!({"turns": [], "before": null});

    let (previous_cookie, old_challenge) = {
        let (_server, mut http, nonce) = launch(scratch.path(), &catalog);
        http.login(&nonce);
        http.request(
            "POST",
            DISPATCH,
            Some(&json!({
                "type": "project.create", "commandId": uuid(), "projectId": project,
                "title": "Disposed project",
            })),
        )
        .json(200);
        for id in [&left, &right] {
            http.request(
                "POST",
                DISPATCH,
                Some(&json!({
                    "type": "thread.create", "commandId": uuid(), "projectId": project,
                    "threadId": id, "title": "Same visible thread title",
                })),
            )
            .json(200);
        }
        assert_eq!(
            http.request("POST", &left_runs, Some(&ordinary_input))
                .json(200)["phase"],
            "running"
        );
        let ack = http
            .request("POST", &format!("{left_run}/stop"), None)
            .json(200);
        assert!(matches!(
            ack["phase"].as_str(),
            Some("stopping" | "stopped")
        ));
        assert_eq!(
            http.poll(&left_run, "stopped", |b| b["phase"] == "stopped"),
            stopped
        );

        assert_eq!(
            http.request("POST", &permission_start, Some(&permission_input))
                .json(200)["phase"],
            "running"
        );
        let prompt = http.poll(&permission_run, "fixture permission", |b| {
            b.get("permission").is_some()
        });
        let challenge = prompt["permission"]["challenge"]
            .as_str()
            .unwrap()
            .to_owned();
        http.request("POST", &format!("{permission_run}/stop"), None)
            .json(200);
        assert_eq!(
            http.poll(&permission_run, "stopped", |b| b["phase"] == "stopped"),
            stopped
        );
        assert_eq!(http.request("GET", &turns, None).json(200), empty);
        (http.cookie.unwrap(), challenge)
    }; // Kill and reap the first process after observing durable terminal state.

    let (_server, mut http, nonce) = launch(scratch.path(), &catalog);
    http.cookie = Some(previous_cookie);
    http.request("GET", &left_run, None).json(401);
    http.cookie = None;
    http.login(&nonce);
    assert_eq!(http.request("GET", &left_run, None).json(200), stopped);
    assert_eq!(
        http.request("GET", &permission_run, None).json(200),
        stopped
    );
    http.request(
        "POST",
        &format!("{permission_run}/permission"),
        Some(&json!({
            "challenge": old_challenge, "decision": "allow_once",
        })),
    )
    .json(404);
    assert_eq!(
        http.request("POST", &left_runs, Some(&ordinary_input))
            .json(200),
        stopped
    );
    assert_eq!(
        http.request("POST", &permission_start, Some(&permission_input))
            .json(200),
        stopped
    );
    http.request("POST", &left_runs, Some(&permission_input))
        .json(409);
    http.request(
        "POST",
        &format!("{left_runs}?plan=fixture"),
        Some(&ordinary_input),
    )
    .json(409);
    for (key, different) in [
        ("text", "Disposable exact stopped prompt café changed"),
        ("profile", "current-new"),
        ("model", "alternate"),
        ("mode", "selected"),
    ] {
        let mut drifted = ordinary_input.clone();
        drifted[key] = json!(different);
        http.request("POST", &left_runs, Some(&drifted)).json(409);
    }
    http.request("POST", &turns, Some(&ordinary_input))
        .json(409);
    assert_eq!(http.request("GET", &turns, None).json(200), empty);

    // An exact command ID belongs to the thread, not the visible title and
    // not the entire catalog. The other thread can commit its own first turn.
    http.request("GET", &right_run, None).json(404);
    http.request("POST", &format!("{right_run}/stop"), None)
        .json(404);
    assert_eq!(
        http.request("POST", &right_runs, Some(&ordinary_input))
            .json(200)["phase"],
        "running"
    );
    let completed = http.poll(&right_run, "completed", |b| b["phase"] == "completed");
    assert_eq!(completed["turn"]["commandId"], command);
    assert_eq!(completed["turn"]["ordinal"], 1);
    assert_eq!(http.request("GET", &left_run, None).json(200), stopped);
    assert_eq!(http.request("GET", &turns, None).json(200), empty);
}
