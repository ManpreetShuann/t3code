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
const TWO_MODE: &str = "--enable-wire-two-project-composer";
const LIMIT: u64 = 64 * 1024;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn binary(mode: &str) -> Command {
    let mut process = Command::new(env!("CARGO_BIN_EXE_t3-native-server"));
    process.env_clear().args(["--listen", "127.0.0.1:0", mode]);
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

fn new_server(scratch: &tempfile::TempDir, nonce: &str, mode: &str) -> (Server, Http) {
    let mut server = Server(
        binary(mode)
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
fn wire_composer_replays_one_completed_or_stopped_turn_per_thread() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, mut http) = new_server(&scratch, &nonce, MODE);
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
    let left_row = completed_row(&command, left_text, 1);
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

fn login_wire_two(http: &mut Http, nonce: &str) {
    let probe = send(&Uuid::new_v4().to_string(), "Do not admit unauthenticated");
    http.request("POST", &run(LEFT), Some(probe.clone()))
        .json(401);
    let credentials = json!({"credential": nonce});
    assert_eq!(
        http.call(
            "POST",
            AUTH_BROWSER_SESSION_PATH,
            Some("http://foreign.invalid"),
            None,
            Some(credentials.clone()),
        )
        .status,
        403
    );
    let login = http.request("POST", AUTH_BROWSER_SESSION_PATH, Some(credentials.clone()));
    let info = login.json(200);
    assert_eq!(info["authenticated"], true);
    assert_eq!(
        info["scopes"],
        json!(["orchestration:read", "native-projects:generated-composer"])
    );
    let cookie = login.header("set-cookie").expect("isolated session cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    http.cookie = Some(cookie.split(';').next().unwrap().to_owned());
    assert_eq!(
        http.request("POST", AUTH_BROWSER_SESSION_PATH, Some(credentials))
            .status,
        401
    );
    for origin in [None, Some("http://foreign.invalid")] {
        http.call(
            "POST",
            &run(LEFT),
            origin,
            http.cookie.as_deref(),
            Some(probe.clone()),
        )
        .json(403);
    }
    let wrong_host = Http {
        address: http.address,
        origin: http.origin.clone(),
        host: "foreign.invalid".to_owned(),
        cookie: http.cookie.clone(),
    };
    wrong_host
        .request("POST", &run(LEFT), Some(probe))
        .json(403);
    assert_eq!(http.get(AUTH_SESSION_PATH)["authenticated"], true);
}

#[derive(Clone, Copy)]
enum Finish {
    Natural,
    Stop,
}

fn settle_wire(http: &Http, path: &str, mode: Finish, row: &Value) -> Value {
    match mode {
        Finish::Natural => {
            let state = completed(row);
            assert_eq!(wait_for_completion(http, path), state);
            state
        }
        Finish::Stop => {
            let state = stopped();
            assert_eq!(
                http.request("POST", &format!("{path}/stop"), None)
                    .json(200),
                state
            );
            assert_eq!(http.get(path), state);
            state
        }
    }
}

fn exercise_two_wire_turns(
    http: &Http,
    thread: &str,
    [first, second, third]: [&str; 3],
    [first_prompt, second_prompt]: [&str; 2],
    [first_end, second_end]: [Finish; 2],
) {
    let path = run(thread);
    let history = turns(thread);
    let first_status = format!("{path}/{first}");
    let second_status = format!("{path}/{second}");
    let third_status = format!("{path}/{third}");
    let first_send = send(first, first_prompt);
    let second_send = send(second, second_prompt);
    let empty = json!({"turns": [], "before": null});
    assert_eq!(http.get(&history), empty);
    assert_eq!(
        http.request("POST", &path, Some(first_send.clone()))
            .json(200),
        running()
    );
    http.request("GET", &second_status, None).json(404);

    let first_row = completed_row(first, first_prompt, 1);
    let first_state = settle_wire(http, &first_status, first_end, &first_row);
    let mut rows = Vec::new();
    if matches!(first_end, Finish::Natural) {
        rows.push(first_row);
    }
    assert_eq!(http.get(&history), json!({"turns": rows, "before": null}));

    assert_eq!(
        http.request("POST", &path, Some(second_send.clone()))
            .json(200),
        running()
    );
    // Retrying or stopping a terminal first command must not address the
    // current prompt on the same native wire session.
    assert_eq!(
        http.request("POST", &path, Some(first_send.clone()))
            .json(200),
        first_state
    );
    assert_eq!(
        http.request("POST", &format!("{first_status}/stop"), None)
            .json(200),
        first_state
    );
    assert_eq!(http.get(&second_status), running());
    assert_eq!(http.get(&history), json!({"turns": rows, "before": null}));

    let second_ordinal = u64::try_from(rows.len()).unwrap() + 1;
    let second_row = completed_row(second, second_prompt, second_ordinal);
    let second_state = settle_wire(http, &second_status, second_end, &second_row);
    if matches!(second_end, Finish::Natural) {
        rows.push(second_row);
    }

    for (id, exact, status, state) in [
        (first, first_send, first_status, first_state),
        (second, second_send, second_status, second_state),
    ] {
        assert_eq!(http.get(&status), state);
        assert_eq!(http.request("POST", &path, Some(exact)).json(200), state);
        assert_eq!(
            http.request("POST", &format!("{status}/stop"), None)
                .json(200),
            state
        );
        http.request("POST", &path, Some(send(id, "Changed retry must conflict")))
            .json(409);
    }
    http.request(
        "POST",
        &path,
        Some(send(third, "Third distinct turn must not be admitted")),
    )
    .json(409);
    http.request("GET", &third_status, None).json(404);
    assert_eq!(http.get(&history), json!({"turns": rows, "before": null}));
    assert_eq!(http.get(&format!("{history}?before=1")), empty);
    let cursor_rows = rows.iter().take(1).cloned().collect::<Vec<_>>();
    assert_eq!(
        http.get(&format!("{history}?before=2")),
        json!({"turns": cursor_rows, "before": null})
    );
    assert_eq!(
        http.get(&format!("{history}?before=3")),
        json!({"turns": rows, "before": null})
    );
}

#[test]
fn two_wire_turns_preserve_both_natural_replies() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, mut http) = new_server(&scratch, &nonce, TWO_MODE);
    login_wire_two(&mut http, &nonce);
    let baseline = http.get(CATALOG);
    let ids = std::array::from_fn::<_, 3, _>(|_| Uuid::new_v4().to_string());
    exercise_two_wire_turns(
        &http,
        LEFT,
        ids.each_ref().map(String::as_str),
        ["First wire reply café", "Second wire reply"],
        [Finish::Natural, Finish::Natural],
    );
    assert_eq!(
        http.get(&turns(RIGHT)),
        json!({"turns": [], "before": null})
    );
    assert_eq!(http.get(CATALOG), baseline);
}

#[test]
fn two_wire_turns_keep_only_completed_history_around_stop() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, mut http) = new_server(&scratch, &nonce, TWO_MODE);
    login_wire_two(&mut http, &nonce);
    let baseline = http.get(CATALOG);
    // Deliberately use the same external keys for the separate threads.
    let ids = std::array::from_fn::<_, 3, _>(|_| Uuid::new_v4().to_string());
    exercise_two_wire_turns(
        &http,
        LEFT,
        ids.each_ref().map(String::as_str),
        ["Wire first Stop", "Wire reply after Stop"],
        [Finish::Stop, Finish::Natural],
    );
    for id in &ids {
        http.request("GET", &format!("{}/{}", run(RIGHT), id), None)
            .json(404);
    }
    exercise_two_wire_turns(
        &http,
        RIGHT,
        ids.each_ref().map(String::as_str),
        ["Wire reply before Stop", "Wire second Stop"],
        [Finish::Natural, Finish::Stop],
    );
    assert_eq!(http.get(CATALOG), baseline);
}

const STREAM_MODE: &str = "--enable-wire-stream-project-composer";
const PLAN_MODE: &str = "--enable-wire-plan-project-composer";

fn assert_staged_running(state: &Value) -> &str {
    let text = state["text"]
        .as_str()
        .expect("running text must be a string");
    let mut expected = json!({"phase": "running", "text": text, "turn": null});
    if let Some(acknowledged) = state.get("providerAcknowledged") {
        assert_eq!(acknowledged, true, "an unobserved ACK must be omitted");
        expected["providerAcknowledged"] = json!(true);
    }
    assert_eq!(
        state, &expected,
        "the prefix must be nonterminal, not a completed turn"
    );
    assert!(
        text.len() < REPLY.len() && REPLY.starts_with(text),
        "running text must be a strict prefix of the synthetic reply"
    );
    text
}

fn wait_for_prefix(http: &Http, status: &str, initial: &Value) -> String {
    let deadline = Instant::now() + Duration::from_secs(8);
    assert_eq!(initial, &running(), "Send is only a local admission");
    loop {
        let snapshot = http.get(status);
        let prefix = assert_staged_running(&snapshot);
        if !prefix.is_empty() {
            // The in-memory ACP V2 fixture sends the matched result before
            // the first chunk; its bounded stream preserves that wire order.
            assert_eq!(snapshot["providerAcknowledged"], true);
            return prefix.to_owned();
        }
        assert!(Instant::now() < deadline, "wire prefix did not arrive");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn staged_wire_exposes_prefix_then_stop_discards_it_and_natural_completion_records_full_reply() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, mut http) = new_server(&scratch, &nonce, STREAM_MODE);
    login_wire_two(&mut http, &nonce);
    let catalog = http.get(CATALOG);
    let empty = json!({"turns": [], "before": null});
    let command = Uuid::new_v4().to_string();
    let left = run(LEFT);
    let left_status = format!("{left}/{command}");
    let stop_payload = send(&command, "Disposable streamed turn to stop");

    let accepted = http
        .request("POST", &left, Some(stop_payload.clone()))
        .json(200);
    wait_for_prefix(&http, &left_status, &accepted);
    let sibling_status = format!("{}/{command}", run(RIGHT));
    http.request("GET", &sibling_status, None).json(404);
    let other_status = format!("{left}/{}", Uuid::new_v4());
    http.request("GET", &other_status, None).json(404);
    for (cookie, expected_status) in [(None, 401), (http.cookie.as_deref(), 403)] {
        let origin = if cookie.is_none() {
            http.origin.as_str()
        } else {
            "http://foreign.invalid"
        };
        assert!(
            http.call("GET", &left_status, Some(origin), cookie, None)
                .json(expected_status)
                .get("providerAcknowledged")
                .is_none()
        );
    }
    assert_eq!(http.get(&turns(LEFT)), empty);
    assert_eq!(
        http.request("POST", &format!("{left_status}/stop"), None)
            .json(200),
        stopped()
    );
    assert_eq!(http.get(&left_status), stopped());
    assert_eq!(
        http.request("POST", &left, Some(stop_payload)).json(200),
        stopped()
    );
    assert_eq!(http.get(&turns(LEFT)), empty);

    let right = run(RIGHT);
    let right_status = format!("{right}/{command}");
    let natural_text = "Disposable streamed turn to finish café";
    let accepted = http
        .request("POST", &right, Some(send(&command, natural_text)))
        .json(200);
    let mut observed = wait_for_prefix(&http, &right_status, &accepted);
    assert_eq!(http.get(&turns(RIGHT)), empty);
    let row = completed_row(&command, natural_text, 1);
    let expected = completed(&row);
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let snapshot = http.get(&right_status);
        if snapshot["phase"] == "completed" {
            assert_eq!(snapshot, expected);
            break;
        }
        let latest = assert_staged_running(&snapshot);
        assert_eq!(
            snapshot["providerAcknowledged"], true,
            "a correlated ACK stays visible until this running turn settles"
        );
        assert!(
            latest.starts_with(&observed),
            "Running must not lose an already visible staged prefix before durable completion"
        );
        if latest.len() > observed.len() {
            observed = latest.to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "staged reply did not complete naturally"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        http.get(&turns(RIGHT)),
        json!({"turns": [row], "before": null})
    );
    // Check again after the other peer has completed, so a stray late
    // chunk or terminal event from the stopped run cannot pass unnoticed.
    assert_eq!(http.get(&left_status), stopped());
    assert_eq!(http.get(&turns(LEFT)), empty);
    assert_eq!(http.get(CATALOG), catalog);
}

#[test]
fn staged_plan_acknowledges_only_the_active_command_not_history_or_terminal() {
    let scratch = tempfile::tempdir().unwrap();
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let (_server, mut http) = new_server(&scratch, &nonce, PLAN_MODE);
    login_wire_two(&mut http, &nonce);
    let command = Uuid::new_v4().to_string();
    let left = run(LEFT);
    let status_path = format!("{left}/{command}");
    let accepted = http
        .request("POST", &left, Some(send(&command, "Disposable ACP plan")))
        .json(200);
    assert_eq!(accepted, running());

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let snapshot = http.get(&status_path);
        assert_eq!(snapshot["phase"], "running");
        assert!(snapshot["turn"].is_null());
        if snapshot["plan"].is_object() {
            assert_eq!(snapshot["providerAcknowledged"], true);
            break;
        }
        assert!(Instant::now() < deadline, "wire plan did not arrive");
        thread::sleep(Duration::from_millis(20));
    }
    let empty = json!({"turns": [], "before": null});
    assert_eq!(http.get(&turns(LEFT)), empty);
    assert_eq!(
        http.request("POST", &format!("{status_path}/stop"), None)
            .json(200),
        stopped()
    );
    assert_eq!(http.get(&status_path), stopped());
    assert_eq!(http.get(&turns(LEFT)), empty);
}
