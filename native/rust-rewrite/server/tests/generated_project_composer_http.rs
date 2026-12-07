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

const REPLY: &str = "Hello from the Rust preview.";

fn running() -> Value {
    json!({"phase": "running", "text": "", "turn": null})
}

fn stopped() -> Value {
    json!({"phase": "stopped", "text": "", "turn": null})
}

fn completed_row(command: &str, text: &str, ordinal: u64) -> Value {
    json!({"ordinal": ordinal, "commandId": command, "text": text, "reply": REPLY})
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
fn generated_binary_serves_existing_composer_routes_without_legacy_mutations() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (server, mut http) = new_server(&scratch, &nonce);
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
    let next_command = Uuid::new_v4().to_string();
    let left_first_prompt = "Disposable synthetic first turn to finish café";
    let left_first = send(&command, left_first_prompt);
    let left_second = send(&next_command, "Disposable synthetic second turn to stop");
    let right_first = send(&command, "Disposable synthetic first turn to stop");
    let right_second_prompt = "Disposable synthetic second turn to finish";
    let right_second = send(&next_command, right_second_prompt);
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
        ("POST", turns(LEFT), Some(left_first.clone())),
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
    http.call(
        "POST",
        &left,
        Some(&http.origin),
        None,
        Some(left_first.clone()),
    )
    .json(401);
    http.call(
        "POST",
        &left,
        None,
        http.cookie.as_deref(),
        Some(left_first.clone()),
    )
    .json(403);
    http.request("POST", &run(&missing), Some(left_first.clone()))
        .json(404);
    http.request("GET", &turns(&missing), None).json(404);
    http.request(
        "POST",
        &format!("{left}?plan=fixture"),
        Some(left_first.clone()),
    )
    .json(400);

    for invalid in ["literal\rreturn", "literal\u{202e}override"] {
        http.request("POST", &left, Some(send(&command, invalid)))
            .json(400);
    }

    assert_eq!(
        http.request("POST", &left, Some(left_first.clone()))
            .json(200),
        running()
    );
    http.request("POST", &left, Some(left_second.clone()))
        .json(503);
    let unavailable_second = format!("{left}/{next_command}");
    http.request("GET", &unavailable_second, None).json(404);
    let left_row = completed_row(&command, left_first_prompt, 1);
    let left_done = completed(&left_row);
    assert_eq!(wait_for_completion(&http, &left_status), left_done);

    // Reuse the same external IDs in both threads; their payloads and outcomes differ.
    http.request("GET", &right_status, None).json(404);
    assert_eq!(
        http.request("POST", &right, Some(right_first.clone()))
            .json(200),
        running()
    );
    assert_eq!(http.request("POST", &right_stop, None).json(200), stopped());
    assert_eq!(http.get(&turns(RIGHT)), empty);

    let left_second_status = format!("{left}/{next_command}");
    let right_second_status = format!("{right}/{next_command}");
    assert_eq!(
        http.request("POST", &left, Some(left_second.clone()))
            .json(200),
        running()
    );
    assert_eq!(
        http.request("POST", &left, Some(left_first)).json(200),
        left_done
    );
    assert_eq!(http.request("POST", &left_stop, None).json(200), left_done);
    assert_eq!(http.get(&left_second_status), running());
    http.request("POST", &left, Some(send(&missing, "A third while running")))
        .json(409);
    let left_second_stop = format!("{left_second_status}/stop");
    // Lose the response after submitting an exact Stop. The actor may or
    // may not have received it before the disconnect; observing either state
    // must not send anything, and the same Stop can be retried safely.
    let mut abandoned = TcpStream::connect_timeout(&http.address, Duration::from_secs(2)).unwrap();
    abandoned
        .set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        abandoned,
        "POST {left_second_stop} HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nCookie: {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        http.host,
        http.origin,
        http.cookie.as_deref().unwrap()
    ).unwrap();
    drop(abandoned);
    let observed = http.get(&left_second_status);
    assert!(observed == running() || observed == stopped());
    assert_eq!(http.get(&left_status), left_done);
    http.request("GET", &format!("{left}/{missing}"), None)
        .json(404);
    assert_eq!(
        http.get(&turns(LEFT)),
        json!({"turns":[left_row],"before":null})
    );
    assert_eq!(
        http.request("POST", &left_second_stop, None).json(200),
        stopped()
    );
    assert_eq!(http.get(&left_second_status), stopped());
    assert_eq!(
        http.request("POST", &left, Some(left_second)).json(200),
        stopped()
    );

    http.request("GET", &right_second_status, None).json(404);
    assert_eq!(
        http.request("POST", &right, Some(right_second.clone()))
            .json(200),
        running()
    );
    assert_eq!(
        http.request("POST", &right, Some(right_first)).json(200),
        stopped()
    );
    assert_eq!(http.request("POST", &right_stop, None).json(200), stopped());
    // A pending second turn must not create a visible history row.
    assert_eq!(http.get(&turns(RIGHT)), empty);
    let right_row = completed_row(&next_command, right_second_prompt, 1);
    let right_done = completed(&right_row);
    assert_eq!(wait_for_completion(&http, &right_second_status), right_done);
    assert_eq!(
        http.request("POST", &format!("{right_second_status}/stop"), None)
            .json(200),
        right_done
    );
    assert_eq!(
        http.request("POST", &right, Some(right_second)).json(200),
        right_done
    );

    for run_path in [&left, &right] {
        for id in [&command, &next_command] {
            http.request("POST", run_path, Some(send(id, "Changed replay")))
                .json(409);
        }
        http.request(
            "POST",
            run_path,
            Some(send(&missing, "A third distinct turn")),
        )
        .json(409);
    }

    for (thread, row) in [(LEFT, left_row), (RIGHT, right_row)] {
        let history = json!({"turns": [row], "before": null});
        assert_eq!(http.get(&turns(thread)), history);
        assert_eq!(http.get(&format!("{}?before=2", turns(thread))), history);
        assert_eq!(http.get(&format!("{}?before=1", turns(thread))), empty);
    }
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

    let state_db = std::fs::read_dir(scratch.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("t3-generated-project-")
        })
        .expect("generated engine directory")
        .join("statev2.sqlite");
    let state =
        rusqlite::Connection::open_with_flags(state_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let checkpoints: (u64, u64, u64) = state
        .query_row(
            "SELECT count(*),
                    count(*) FILTER (WHERE status = 'cancelled' AND attempt_count = 0),
                    count(*) FILTER (WHERE status = 'pending' AND attempt_count = 0)
               FROM orchestration_v2_effect_outbox WHERE effect_type = 'checkpoint.capture'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(checkpoints, (4, 2, 2), "fixture checkpoints never execute");
    let left_prompts: (u64, u64, u64, u64) = state
        .query_row(
            "SELECT count(*), count(DISTINCT run_id),
                    count(*) FILTER (WHERE json_extract(payload_json, '$.text') = ?2),
                    count(*) FILTER (WHERE json_extract(payload_json, '$.text') = ?3)
               FROM orchestration_v2_projection_messages
              WHERE thread_id = ?1 AND role = 'user'",
            rusqlite::params![
                LEFT,
                left_first_prompt,
                "Disposable synthetic second turn to stop"
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(
        left_prompts,
        (2, 2, 1, 1),
        "ambiguous Stop and reads must not send"
    );
    drop(state);
    shutdown(server, &scratch);
}

fn shutdown(mut server: Server, scratch: &tempfile::TempDir) {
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

#[test]
fn generated_binary_keeps_reloaded_history_and_exclusive_cursors_thread_scoped() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (server, mut http) = new_server(&scratch, &nonce);
    let login = http.request(
        "POST",
        AUTH_BROWSER_SESSION_PATH,
        Some(json!({"credential": nonce})),
    );
    login.json(200);
    http.cookie = Some(
        login
            .header("set-cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned(),
    );

    let first_id = Uuid::new_v4().to_string();
    let next_id = Uuid::new_v4().to_string();
    let first_prompt = "First complete";
    let next_prompt = "Second complete";
    let sibling_run = run(RIGHT);
    let run = run(LEFT);
    let urls = [format!("{run}/{first_id}"), format!("{run}/{next_id}")];
    let first_row = completed_row(&first_id, first_prompt, 1);
    let second_row = completed_row(&next_id, next_prompt, 2);
    assert_eq!(
        http.request("POST", &run, Some(send(&first_id, first_prompt)))
            .json(200),
        running()
    );
    // Use the same external command ID in both threads, but different text
    // so that a page served from the wrong scope cannot pass on ID alone.
    let sibling_row = completed_row(&first_id, "Sibling only café", 1);
    assert_eq!(
        http.request(
            "POST",
            &sibling_run,
            Some(send(&first_id, "Sibling only café"))
        )
        .json(200),
        running()
    );
    assert_eq!(wait_for_completion(&http, &urls[0]), completed(&first_row));
    assert_eq!(
        wait_for_completion(&http, &format!("{sibling_run}/{first_id}")),
        completed(&sibling_row)
    );
    assert_eq!(
        http.request("POST", &run, Some(send(&next_id, next_prompt)))
            .json(200),
        running()
    );
    assert_eq!(wait_for_completion(&http, &urls[1]), completed(&second_row));
    assert_eq!(http.get(&urls[0]), completed(&first_row));
    let history = json!({"turns": [first_row, second_row], "before": null});
    assert_eq!(http.get(&turns(LEFT)), history);
    assert_eq!(http.get(&format!("{}?before=3", turns(LEFT))), history);
    assert_eq!(
        http.get(&format!("{}?before=2", turns(LEFT))),
        json!({"turns": [first_row], "before": null})
    );
    let left = turns(LEFT);
    let sibling = turns(RIGHT);
    let sibling_page = json!({"turns": [sibling_row], "before": null});
    let empty = json!({"turns": [], "before": null});
    // A cursor is a bound inside the requested thread, not authority over
    // the rows or thread that led the caller to pick that numeric value.
    assert_eq!(http.get(&format!("{sibling}?before=2")), sibling_page);
    assert_eq!(http.get(&format!("{sibling}?before=1")), empty);
    assert_eq!(http.get(&format!("{left}?before=64")), history);
    for scope in [&left, &sibling] {
        for invalid in ["before=0", "before=65", "before=02", "before=2&before=1"] {
            http.request("GET", &format!("{scope}?{invalid}"), None)
                .json(400);
        }
    }
    let unknown = turns(&Uuid::new_v4().to_string());
    http.request("GET", &format!("{unknown}?before=2"), None)
        .json(404);
    http.call(
        "GET",
        &format!("{left}?before=2"),
        Some(&http.origin),
        None,
        None,
    )
    .json(401);

    // Alternating current-page reloads after rejected reads must preserve
    // both scoped histories, with no stale pagination state.
    assert_eq!(http.get(&sibling), sibling_page);
    assert_eq!(http.get(&left), history);
    assert_eq!(http.get(&sibling), sibling_page);
    shutdown(server, &scratch);
}
