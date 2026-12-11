//! The HTTP routes of `auth/real_routes` and the connect-device routes of the
//! real authority, driven over TCP against the server binary started on a
//! temporary state directory. No provider, external network or developer state
//! is used.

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

fn database(state: &Path) -> Connection {
    let connection = Connection::open(state.join("statev2.sqlite")).unwrap();
    connection.busy_timeout(Duration::from_secs(5)).unwrap();
    connection
}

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
    response
        .get("set-cookie")
        .expect("session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

/// A session limited to `scopes`, as a bearer token.
fn limited_token(address: SocketAddr, cookie: &str, origin: &str, scopes: &[&str]) -> String {
    let link = post_json(
        address,
        "/api/auth/pairing-token",
        &[("Cookie", cookie), ("Origin", origin)],
        &json!({"scopes": scopes}),
    );
    assert_eq!(link.status, 200, "{}", link.body);
    let credential = link.json()["credential"].as_str().unwrap().to_owned();
    let mut form = url::form_urlencoded::Serializer::new(String::new());
    form.append_pair("grant_type", TOKEN_EXCHANGE)
        .append_pair("subject_token", &credential)
        .append_pair("subject_token_type", BOOTSTRAP_TOKEN)
        .append_pair("requested_token_type", ACCESS_TOKEN)
        .append_pair("client_label", "Limited");
    let exchange = http(
        address,
        "POST",
        "/oauth/token",
        &[],
        "application/x-www-form-urlencoded",
        &form.finish(),
    );
    assert_eq!(exchange.status, 200, "{}", exchange.body);
    exchange.json()["access_token"].as_str().unwrap().to_owned()
}

struct Fixture {
    dirs: Dirs,
    server: Server,
    cookie: String,
    origin: String,
}

fn fixture() -> Fixture {
    let dirs = dirs();
    pin_signing_key(&dirs.state);
    let server = launch(&dirs, None);
    let cookie = pair_cookie(&server);
    let origin = format!("http://{}", server.address);
    Fixture {
        dirs,
        server,
        cookie,
        origin,
    }
}

impl Fixture {
    fn owner(&self) -> [(&str, &str); 2] {
        [("Cookie", &self.cookie), ("Origin", &self.origin)]
    }

    fn bearer(&self, scopes: &[&str]) -> [(String, String); 2] {
        let token = limited_token(self.server.address, &self.cookie, &self.origin, scopes);
        [
            ("Authorization".to_owned(), format!("Bearer {token}")),
            ("Origin".to_owned(), self.origin.clone()),
        ]
    }
}

fn as_pairs(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

fn scope_required(response: &Response, permission: &str) {
    assert_eq!(response.status, 403, "{}", response.body);
    let body = response.json();
    assert_eq!(body["_tag"], "EnvironmentScopeRequiredError");
    assert_eq!(body["requiredPermission"], permission);
}

fn request_invalid(response: &Response, reason: &str) {
    assert_eq!(response.status, 400, "{}", response.body);
    let body = response.json();
    assert_eq!(body["_tag"], "EnvironmentRequestInvalidError");
    assert_eq!(body["reason"], reason);
}

#[test]
fn connect_device_approval_and_revocation() {
    let fixture = fixture();
    let address = fixture.server.address;
    let db = database(&fixture.dirs.state);
    let approve = |headers: &[(&str, &str)], body: &Value| {
        post_json(address, "/api/auth/connect-devices/approve", headers, body)
    };
    let revoke = |headers: &[(&str, &str)], body: &Value| {
        post_json(address, "/api/auth/connect-devices/revoke", headers, body)
    };

    let anonymous = approve(
        &[("Origin", &fixture.origin)],
        &json!({"pairingLinkId": "x"}),
    );
    assert_eq!(anonymous.status, 401);
    assert_eq!(anonymous.json()["_tag"], "EnvironmentAuthInvalidError");

    let limited = fixture.bearer(&["orchestration:read"]);
    scope_required(
        &approve(&as_pairs(&limited), &json!({"pairingLinkId": "x"})),
        "access:write",
    );
    scope_required(
        &revoke(&as_pairs(&limited), &json!({"proofKeyThumbprint": "x"})),
        "access:write",
    );

    let malformed = approve(&fixture.owner(), &json!({"pairingLinkId": "  "}));
    assert_eq!(malformed.status, 400);
    assert_eq!(malformed.json()["_tag"], "HttpApiDecodeError");
    assert_eq!(
        revoke(&fixture.owner(), &json!({})).json()["_tag"],
        "HttpApiDecodeError"
    );

    let unknown = approve(&fixture.owner(), &json!({"pairingLinkId": "missing"}));
    assert_eq!(unknown.status, 200);
    assert_eq!(unknown.json(), json!({"approved": false}));
    assert!(unknown.get("cache-control").unwrap().contains("no-store"));

    db.execute(
        "INSERT INTO auth_pairing_links (id, credential, method, scopes, subject, label, \
         proof_key_thumbprint, requires_connect_approval, requested_client_json, created_at, \
         expires_at) VALUES ('waiting', 'WAITINGCODE2', 'one-time-token', \
         '[\"orchestration:read\"]', 'one-time-token', NULL, 'thumb-1', 1, '{\"label\":\"Phone\"}', \
         '2000-01-01T00:00:00.000Z', '2999-01-01T00:00:00.000Z')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO auth_pairing_links (id, credential, method, scopes, subject, label, \
         proof_key_thumbprint, requires_connect_approval, created_at, expires_at) \
         VALUES ('expired', 'EXPIREDCODE3', 'one-time-token', '[\"orchestration:read\"]', \
         'one-time-token', NULL, 'thumb-2', 1, '2000-01-01T00:00:00.000Z', \
         '2000-01-01T00:05:00.000Z')",
        [],
    )
    .unwrap();
    let devices = || -> i64 {
        db.query_row("SELECT COUNT(*) FROM auth_connect_devices", [], |row| {
            row.get(0)
        })
        .unwrap()
    };

    assert_eq!(
        approve(&fixture.owner(), &json!({"pairingLinkId": "expired"})).json(),
        json!({"approved": false})
    );
    assert_eq!(devices(), 0);
    let approved = approve(&fixture.owner(), &json!({"pairingLinkId": "waiting"}));
    assert_eq!(approved.json(), json!({"approved": true}));
    assert_eq!(devices(), 1);
    let client: String = db
        .query_row(
            "SELECT client_json FROM auth_connect_devices WHERE proof_key_thumbprint = 'thumb-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(client, "{\"label\":\"Phone\"}");

    let removed = revoke(&fixture.owner(), &json!({"proofKeyThumbprint": "thumb-1"}));
    assert_eq!(removed.json(), json!({"revoked": true}));
    assert!(removed.get("cache-control").unwrap().contains("no-store"));
    assert_eq!(devices(), 0);
    assert_eq!(
        revoke(&fixture.owner(), &json!({"proofKeyThumbprint": "thumb-1"})).json(),
        json!({"revoked": false})
    );
}

fn seed_hook(
    state: &Path,
    id: &str,
    token: &str,
    enabled: bool,
    schedule: &Value,
    secret: Option<&str>,
) {
    let connection = Connection::open(state.join("scheduled-tasks.sqlite")).unwrap();
    connection
        .execute(
            "INSERT INTO scheduled_tasks (task_id, title, prompt, enabled, schedule_json, \
             project_id, workspace_strategy_json, model_selection_json, runtime_mode, \
             interaction_mode, created_by, creation_source, created_at, updated_at, \
             last_run_status, run_count, webhook_token, webhook_secret) VALUES (?1, 'Hook', \
             'Run', ?2, ?3, 'project-1', '{}', '{}', 'full-access', 'default', 'user', 'user', \
             '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 'never', 0, ?4, ?5)",
            params![id, enabled, schedule.to_string(), token, secret],
        )
        .unwrap();
}

fn hook(
    address: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &str,
) -> Response {
    http(address, method, path, extra, "application/json", body)
}

#[test]
fn webhook_delivery_checks_run_in_the_original_order() {
    let fixture = fixture();
    let address = fixture.server.address;
    let state = &fixture.dirs.state;

    let missing = hook(address, "POST", "/api/hooks/nobody/token", &[], "{}");
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json(), json!({"error": "hook_not_found"}));
    assert_eq!(missing.get("x-t3-hook-outcome"), Some("not_found"));

    let open = json!({"type": "webhook", "signature": null, "maxDeliveryAgeMinutes": null});
    let signed = json!({
        "type": "webhook",
        "signature": {"header": "X-Signature", "encoding": "hex", "prefix": "sha256="},
        "maxDeliveryAgeMinutes": null,
    });
    seed_hook(state, "open", "open-token", true, &open, None);
    seed_hook(state, "off", "off-token", false, &open, None);
    seed_hook(state, "signed", "signed-token", true, &signed, Some("shh"));
    seed_hook(
        state,
        "plain",
        "plain-token",
        true,
        &json!({"type": "interval", "everyMs": 60000}),
        None,
    );

    let wrong = hook(address, "POST", "/api/hooks/open/other", &[], "{}");
    assert_eq!(wrong.status, 404);
    assert_eq!(wrong.json(), json!({"error": "hook_not_found"}));
    let not_a_hook = hook(address, "POST", "/api/hooks/plain/plain-token", &[], "{}");
    assert_eq!(not_a_hook.status, 404);
    let workflow = hook(address, "POST", "/api/hooks/wf-1/anything", &[], "{}");
    assert_eq!(workflow.status, 404);

    let disabled = hook(address, "POST", "/api/hooks/off/off-token", &[], "{}");
    assert_eq!(disabled.status, 409);
    assert_eq!(disabled.json(), json!({"error": "hook_disabled"}));
    assert_eq!(disabled.get("x-t3-hook-outcome"), Some("disabled"));

    let head = hook(address, "HEAD", "/api/hooks/open/open-token", &[], "");
    assert_eq!(head.status, 405);
    assert_eq!(head.get("allow"), Some("GET, POST, PUT, PATCH"));
    assert_eq!(head.get("x-t3-hook-outcome"), Some("method_not_allowed"));

    let oversized = "x".repeat(1024 * 1024 + 1);
    let large = hook(
        address,
        "POST",
        "/api/hooks/open/open-token",
        &[],
        &oversized,
    );
    assert_eq!(large.status, 413);
    assert_eq!(large.json(), json!({"error": "body_too_large"}));
    assert_eq!(large.get("x-t3-hook-outcome"), Some("body_too_large"));

    let unsigned = hook(address, "POST", "/api/hooks/signed/signed-token", &[], "{}");
    assert_eq!(unsigned.status, 401);
    assert_eq!(unsigned.json(), json!({"error": "invalid_signature"}));
    assert_eq!(
        unsigned.get("x-t3-hook-outcome"),
        Some("rejected_signature")
    );
    let forged = hook(
        address,
        "POST",
        "/api/hooks/signed/signed-token",
        &[("X-Signature", "sha256=00")],
        "{}",
    );
    assert_eq!(forged.status, 401);

    let mut mac = Hmac::<Sha256>::new_from_slice(b"shh").unwrap();
    mac.update(b"{\"a\":1}");
    let tag = mac.finalize().into_bytes();
    let hex: String = tag.iter().map(|byte| format!("{byte:02x}")).collect();
    let header = format!("  SHA256={hex}  ");
    for method in ["POST", "PUT", "PATCH"] {
        let delivered = hook(
            address,
            method,
            "/api/hooks/signed/signed-token",
            &[("X-Signature", &header)],
            "{\"a\":1}",
        );
        assert_eq!(delivered.status, 202, "{method}: {}", delivered.body);
        assert_eq!(delivered.get("x-t3-hook-outcome"), Some("accepted"));
        assert!(delivered.json()["deliveryId"].is_string());
    }
    assert_eq!(
        hook(address, "GET", "/api/hooks/open/open-token", &[], "").status,
        202
    );
}

#[test]
fn connect_routes_answer_for_an_unlinked_server() {
    let fixture = fixture();
    let address = fixture.server.address;
    let owner = fixture.owner();

    let state = get(address, "/api/connect/link-state", &owner);
    assert_eq!(state.status, 200, "{}", state.body);
    assert_eq!(
        state.json(),
        json!({
            "linked": false, "linkRevoked": false, "cloudUserId": null, "relayUrl": null,
            "relayIssuer": null, "managedTunnelActive": false, "publishAgentActivity": false,
            "holdWebhooksWhileOffline": false, "linkableHere": true,
        })
    );

    let reader = fixture.bearer(&["relay:read"]);
    let read_only = get(address, "/api/connect/link-state", &as_pairs(&reader));
    assert_eq!(read_only.json()["linkableHere"], false);
    scope_required(
        &post_json(
            address,
            "/api/connect/unlink",
            &as_pairs(&reader),
            &json!({}),
        ),
        "relay:write",
    );
    scope_required(
        &post_json(
            address,
            "/api/connect/relay-config",
            &as_pairs(&reader),
            &json!({}),
        ),
        "relay:configure",
    );
    let none = fixture.bearer(&["orchestration:read"]);
    scope_required(
        &get(address, "/api/connect/link-state", &as_pairs(&none)),
        "relay:read",
    );

    let check = post_json(address, "/api/connect/reachability", &owner, &json!({}));
    assert_eq!(check.status, 200, "{}", check.body);
    let result = check.json();
    assert_eq!(result["status"], "unreachable");
    assert_eq!(result["cause"], "not_linked");
    assert_eq!(result["hint"], Value::Null);
    assert!(result["checkedAt"].as_str().unwrap().ends_with('Z'));
    let after = get(address, "/api/connect/link-state", &owner).json();
    assert_eq!(after["reachability"], result);

    let unlink = post_json(address, "/api/connect/unlink", &owner, &json!({}));
    assert_eq!(
        unlink.json(),
        json!({"ok": true, "endpointRuntimeStatus": {"status": "disabled"}})
    );

    let live = post_json(
        address,
        "/api/connect/live-activity-preference",
        &owner,
        &json!({"liveActivitiesEnabled": true}),
    );
    assert_eq!(live.json(), json!({"ok": false}));
    assert_eq!(
        post_json(
            address,
            "/api/connect/live-activity-preference",
            &owner,
            &json!({"liveActivitiesEnabled": "yes"}),
        )
        .json()["_tag"],
        "HttpApiDecodeError"
    );

    let refused = post_json(
        address,
        "/api/connect/relay-config",
        &owner,
        &json!({"anything": true}),
    );
    assert_eq!(refused.status, 500);
    assert_eq!(refused.json()["_tag"], "EnvironmentHttpInternalServerError");

    for path in ["/api/t3-connect/health", "/api/t3-connect/mint-credential"] {
        let response = post_json(address, path, &[], &json!({"proof": "a.b.c"}));
        assert_eq!(response.status, 500, "{path}: {}", response.body);
        assert_eq!(response.get("cache-control"), Some("no-store"));
        assert_eq!(
            response.json(),
            json!({
                "_tag": "EnvironmentHttpInternalServerError",
                "message": "Cloud mint public key is not installed for this environment.",
            })
        );
    }
}

#[test]
fn local_voice_routes_check_scopes_then_refuse() {
    let fixture = fixture();
    let address = fixture.server.address;
    let owner = fixture.owner();

    request_invalid(
        &get(address, "/api/voice/status", &owner),
        "speech_unavailable",
    );
    request_invalid(
        &get(address, "/api/voice/models?benchmarks=1", &owner),
        "speech_unavailable",
    );
    request_invalid(
        &post_json(address, "/api/voice/models/prepare", &owner, &json!({})),
        "speech_unavailable",
    );
    request_invalid(
        &post_json(
            address,
            "/api/voice/models/download",
            &owner,
            &json!({"modelId": "base"}),
        ),
        "speech_unavailable",
    );
    assert_eq!(
        post_json(address, "/api/voice/models/download", &owner, &json!({})).json()["_tag"],
        "HttpApiDecodeError"
    );

    let operator = fixture.bearer(&["orchestration:operate"]);
    request_invalid(
        &get(address, "/api/voice/status", &as_pairs(&operator)),
        "speech_unavailable",
    );
    let reader = fixture.bearer(&["orchestration:read"]);
    scope_required(
        &get(address, "/api/voice/status", &as_pairs(&reader)),
        "orchestration:operate",
    );
    scope_required(
        &post_json(
            address,
            "/api/voice/models/select",
            &as_pairs(&operator),
            &json!({"modelId": "base"}),
        ),
        "settings:write",
    );

    let writer = fixture.bearer(&["settings:write"]);
    scope_required(
        &post_json(
            address,
            "/api/voice/models/link",
            &as_pairs(&writer),
            &json!({"path": "/models"}),
        ),
        "filesystem:read",
    );
    request_invalid(
        &post_json(
            address,
            "/api/voice/acceleration",
            &as_pairs(&writer),
            &json!({"acceleration": "auto"}),
        ),
        "speech_unavailable",
    );
    request_invalid(
        &post_json(
            address,
            "/api/voice/model-unload-timeout",
            &owner,
            &json!({"timeout": "never"}),
        ),
        "speech_unavailable",
    );

    let options = json!({
        "speechLanguage": "en",
        "speechTranslateToEnglish": false,
        "speechCustomWords": [],
        "speechRemoveFillerWords": false,
    })
    .to_string();
    assert!(options.len() < 128);
    let mut audio = vec![options.len() as u8, 0, 0, 0];
    audio.extend_from_slice(options.as_bytes());
    audio.extend_from_slice(&[0, 0, 0, 0]);
    let audio = String::from_utf8(audio).unwrap();
    let transcribe = |headers: &[(&str, &str)], body: &str| {
        http(
            address,
            "POST",
            "/api/voice/transcribe",
            headers,
            "application/octet-stream",
            body,
        )
    };
    request_invalid(&transcribe(&owner, ""), "invalid_audio");
    request_invalid(&transcribe(&owner, "\u{1}\0\0\0{}"), "invalid_audio");
    request_invalid(&transcribe(&owner, &audio), "speech_unavailable");
    scope_required(
        &transcribe(&as_pairs(&reader), &audio),
        "orchestration:operate",
    );
}

#[test]
fn device_hub_guards_paths_methods_and_scopes() {
    let fixture = fixture();
    let address = fixture.server.address;
    let owner = fixture.owner();

    let unknown = get(address, "/api/device-hub/api/nothing", &owner);
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.body, "Not Found");
    let wrong_method = post_json(address, "/api/device-hub/api/devices", &owner, &json!({}));
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.body, "Method Not Allowed");

    let anonymous = get(
        address,
        "/api/device-hub/api/devices",
        &[("Origin", &fixture.origin)],
    );
    assert_eq!(anonymous.status, 401);
    let stopped = get(address, "/api/device-hub/api/devices", &owner);
    assert_eq!(stopped.status, 503);
    assert_eq!(stopped.body, "Device hub is not running");

    let reader = fixture.bearer(&["orchestration:read"]);
    let control = post_json(
        address,
        "/api/device-hub/vendor/serve-emu/api/fold",
        &as_pairs(&reader),
        &json!({}),
    );
    scope_required(&control, "orchestration:operate");
    let signalling = post_json(
        address,
        "/api/device-hub/vendor/serve-emu/webrtc/offer",
        &as_pairs(&reader),
        &json!({}),
    );
    assert_eq!(signalling.status, 503);

    let ticket = get(
        address,
        "/api/device-hub/api/devices?wsTicket=bogus",
        &[("Origin", &fixture.origin)],
    );
    assert_eq!(ticket.status, 401);
}

#[test]
fn cloud_voice_routes_accept_bearer_sessions() {
    let fixture = fixture();
    let address = fixture.server.address;

    let operator = fixture.bearer(&["orchestration:operate"]);
    let keys = get(address, "/api/voice/cloud/keys", &as_pairs(&operator));
    assert_eq!(keys.status, 200, "{}", keys.body);
    assert_eq!(keys.json()["openai"], false);

    let reader = fixture.bearer(&["orchestration:read"]);
    scope_required(
        &get(address, "/api/voice/cloud/keys", &as_pairs(&reader)),
        "orchestration:operate",
    );
    assert_eq!(
        get(
            address,
            "/api/voice/cloud/keys",
            &[("Origin", &fixture.origin)]
        )
        .status,
        401
    );

    let writer = fixture.bearer(&["settings:write"]);
    let saved = post_json(
        address,
        "/api/voice/cloud/openai/key",
        &as_pairs(&writer),
        &json!({"key": "sk-test"}),
    );
    assert_eq!(saved.status, 204, "{}", saved.body);
    let keys = get(address, "/api/voice/cloud/keys", &as_pairs(&operator));
    assert_eq!(keys.json()["openai"], true);

    let native = [("Authorization", operator[0].1.as_str())];
    assert_eq!(get(address, "/api/voice/cloud/keys", &native).status, 200);
}
