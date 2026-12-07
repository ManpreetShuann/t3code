//! Real loopback checks for an explicitly enabled, inert ACP draft read.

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
    time::Duration,
};

use serde_json::{Value, json};
use t3_native_protocol::AUTH_BROWSER_SESSION_PATH;
use uuid::Uuid;

const DRAFTS: &str = "/api/native-projects/acp-drafts";
const STORE: &str = "native-project-acp-drafts.sqlite";
const SCOPE: &str = "native-projects:acp-drafts";
const ID: &str = "generated_draft";
const SIBLING: &str = "sibling_draft";
const ARGV: &str = "inert-argument-never-echo";
const TIMEOUT: Duration = Duration::from_secs(6);
const MAX_RESPONSE: u64 = 16 * 1024;

struct Listener(Child);

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Http {
    address: SocketAddr,
    host: String,
    origin: String,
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

    fn status(&self, expected: u16) {
        assert_eq!(self.status, expected, "response: {}", self.body);
    }

    fn private(&self, expected: u16) {
        self.status(expected);
        assert_eq!(self.header("cache-control"), Some("private, no-store"));
        assert!(self.header("access-control-allow-origin").is_none());
        assert!(!self.body.contains(ARGV));
        assert!(!self.body.contains("nonexistent-generated-agent"));
    }

    fn json(&self, expected: u16) -> Value {
        self.private(expected);
        serde_json::from_str(&self.body).expect("JSON response")
    }
}

impl Http {
    fn call(
        &self,
        method: &str,
        route: &str,
        body: Option<&Value>,
        (host, origin, cookie): (&str, Option<&str>, Option<&str>),
    ) -> Response {
        let mut stream = TcpStream::connect_timeout(&self.address, TIMEOUT).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        let payload = body.map_or_else(String::new, Value::to_string);
        write!(
            stream,
            "{method} {route} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
            payload.len(),
        )
        .unwrap();
        if body.is_some() {
            write!(stream, "Content-Type: application/json\r\n").unwrap();
        }
        if let Some(origin) = origin {
            write!(stream, "Origin: {origin}\r\n").unwrap();
        }
        if let Some(cookie) = cookie {
            write!(stream, "Cookie: {cookie}\r\n").unwrap();
        }
        write!(stream, "\r\n{payload}").unwrap();
        let mut raw = String::new();
        stream
            .take(MAX_RESPONSE + 1)
            .read_to_string(&mut raw)
            .unwrap();
        assert!(raw.len() as u64 <= MAX_RESPONSE);
        let (headers, body) = raw.split_once("\r\n\r\n").unwrap();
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

    fn request(&self, method: &str, route: &str, body: Option<&Value>) -> Response {
        self.call(
            method,
            route,
            body,
            (&self.host, Some(&self.origin), self.cookie.as_deref()),
        )
    }

    fn login(&mut self, nonce: &str, enabled: bool) {
        let response = self.request(
            "POST",
            AUTH_BROWSER_SESSION_PATH,
            Some(&json!({"credential": nonce})),
        );
        let session = response.json(200);
        assert_eq!(session["authenticated"], true);
        assert_eq!(
            session["scopes"]
                .as_array()
                .unwrap()
                .contains(&json!(SCOPE)),
            enabled,
        );
        self.cookie = Some(
            response
                .header("set-cookie")
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned(),
        );
    }

    fn revision(&self, id: &str) -> String {
        self.request("GET", DRAFTS, None).json(200)["drafts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["instanceId"] == id)
            .expect("exact saved draft")["revision"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

fn launch(directory: &Path, enabled: bool) -> (Listener, Http, String) {
    let nonce = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let mut command = Command::new(env!("CARGO_BIN_EXE_t3-native-server"));
    command
        .env_clear()
        .env("T3_NATIVE_DESKTOP_BOOTSTRAP", &nonce)
        .env("TMPDIR", directory)
        .current_dir(directory)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--native-project-metadata",
            "--state-dir",
        ])
        .arg(directory)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if enabled {
        command.arg("--enable-project-acp-drafts");
    }
    let mut listener = Listener(command.spawn().unwrap());
    let stderr = listener.0.stderr.take().unwrap();
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(address) = line
                .strip_prefix("Listening on http://")
                .and_then(|value| value.split_once(' '))
                .and_then(|(address, _)| address.parse::<SocketAddr>().ok())
            {
                let _ = send.try_send(address);
            }
        }
    });
    let address = receive.recv_timeout(TIMEOUT).expect("local listener ready");
    assert!(address.ip().is_loopback());
    (
        listener,
        Http {
            address,
            host: address.to_string(),
            origin: format!("http://{address}"),
            cookie: None,
        },
        nonce,
    )
}

fn availability(id: &str, revision: &str) -> String {
    format!("{DRAFTS}/{id}/{revision}/availability")
}

#[test]
fn availability_is_opt_in_and_bound_to_exact_disabled_draft_revision() {
    let scratch = tempfile::tempdir().unwrap();
    let directory = scratch.path().join("catalog");
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();

    let none = availability(ID, &Uuid::new_v4().to_string());
    {
        let (_listener, mut http, nonce) = launch(&directory, false);
        http.login(&nonce, false);
        http.request("GET", &none, None).status(404);
        assert!(!directory.join(STORE).exists());
    }

    let (_listener, mut http, nonce) = launch(&directory, true);
    http.request("GET", &none, None).private(401);
    http.login(&nonce, true);
    for id in [ID, SIBLING] {
        http.request(
            "POST",
            DRAFTS,
            Some(&json!({
                "selection": {
                    "source": "local",
                    "commandPath": scratch.path().join("nonexistent-generated-agent"),
                    "commandArgs": [ARGV],
                },
                "instanceIdOverride": id,
                "label": "Generated Draft",
            })),
        )
        .json(201);
    }
    let revision = http.revision(ID);
    let sibling_revision = http.revision(SIBLING);
    let path = availability(ID, &revision);
    let get = || http.request("GET", &path, None);
    assert_eq!(
        get().json(200),
        json!({"instanceId": ID, "revision": revision, "state": "disabled"}),
    );

    let cookie = http.cookie.as_deref();
    for headers in [
        (&*http.host, None, cookie),
        (&*http.host, Some("https://other.invalid"), cookie),
        ("other.invalid", Some(&*http.origin), cookie),
    ] {
        http.call("GET", &path, None, headers).private(403);
    }
    http.request("GET", &format!("{path}?unexpected=1"), None)
        .private(400);
    http.request("GET", &availability("%67enerated_draft", &revision), None)
        .private(400);
    http.request("GET", &availability(ID, "invalid-revision"), None)
        .private(400);
    let head = http.request("HEAD", &path, None);
    head.private(405);
    assert_eq!(head.header("allow"), Some("GET"));
    http.request("POST", &path, None).private(405);

    assert_eq!(
        http.request("GET", &availability(ID, &sibling_revision), None)
            .json(409),
        json!({"instanceId": ID, "revision": sibling_revision, "state": "stale"}),
    );
    assert_eq!(
        http.request("GET", &availability("missing_draft", &revision), None)
            .json(404),
        json!({"instanceId": "missing_draft", "revision": revision, "state": "missing"}),
    );
    assert_eq!(get().json(200)["revision"], revision);

    http.request(
        "POST",
        &format!("{DRAFTS}/rename"),
        Some(&json!({"instanceId": ID, "expectedRevision": revision, "displayName": "New name"})),
    )
    .private(204);
    let new_revision = http.revision(ID);
    assert_ne!(new_revision, revision);
    get().private(409);
    assert_eq!(
        http.request("GET", &availability(ID, &new_revision), None)
            .json(200),
        json!({"instanceId": ID, "revision": new_revision, "state": "disabled"}),
    );
    http.request(
        "POST",
        &format!("{DRAFTS}/remove"),
        Some(&json!({"instanceId": ID, "expectedRevision": new_revision})),
    )
    .private(204);
    http.request("GET", &availability(ID, &new_revision), None)
        .private(404);
    assert_eq!(
        http.request("GET", &availability(SIBLING, &sibling_revision), None)
            .json(200)["revision"],
        sibling_revision,
    );
}
