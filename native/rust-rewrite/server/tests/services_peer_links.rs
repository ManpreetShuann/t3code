//! The `peerLinks` family through its own dispatch, against a fake peer this
//! test serves on loopback: linking over the peer's MCP OAuth endpoints,
//! listing, unlinking, pairing, the three thread reads, and answering a link
//! request card.
//!
//! No test reaches the network and none holds a real credential: every
//! request goes to a listener this test opened on 127.0.0.1, and the pairing
//! code, the peer's token and the minted credential are strings made up here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use t3_native_server::services::peer_links::{PeerLinks, requests};
use t3_native_server::services::{Dispatch, ServiceContext};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const ACCESS_READ: &str = "access:read";
const ACCESS_WRITE: &str = "access:write";
const ORCHESTRATION_READ: &str = "orchestration:read";
const ALL: &[&str] = &[
    ACCESS_READ,
    ACCESS_WRITE,
    ORCHESTRATION_READ,
    "orchestration:operate",
    "settings:write",
    "source-control:write",
];

/// A pairing code and a peer token, both made up for this test.
const PAIRING_CODE: &str = "TESTPAIR2345";
const PEER_TOKEN: &str = "peer-session-token";

// ---------------------------------------------------------------- fake peer

/// One route's status, extra headers and body.
type Route = (u16, Vec<(String, String)>, String);

/// What the fake peer answers with, and what it was asked.
#[derive(Clone)]
struct PeerConfig {
    environment_id: String,
    label: String,
    capabilities: Value,
    /// The code the peer approves; anything else is refused.
    pairing_code: String,
    expires_in: i64,
    /// Status, headers and body per route, for the thread reads.
    routes: HashMap<String, Route>,
    /// Frames the stream route writes, one SSE `data:` each.
    stream: Vec<String>,
    /// Answer the pairing route refuses with, when set.
    pairing_status: u16,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            environment_id: "env:attic".into(),
            label: "Attic".into(),
            capabilities: json!({
                "peerLinks": true,
                "mcpModeLimitHeader": true,
                "linkFence": true,
                "linkThreadStream": true,
                "linkClientPairing": true,
                "linkPairingForLink": true,
            }),
            pairing_code: PAIRING_CODE.into(),
            expires_in: 3600,
            routes: HashMap::new(),
            stream: Vec::new(),
            pairing_status: 200,
        }
    }
}

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    authorization: Option<String>,
    body: String,
}

struct FakePeer {
    origin: String,
    config: Arc<Mutex<PeerConfig>>,
    seen: Arc<Mutex<Vec<Recorded>>>,
}

impl FakePeer {
    async fn start(config: PeerConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let origin = format!("http://{}", listener.local_addr().expect("the address"));
        let config = Arc::new(Mutex::new(config));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let served = Arc::clone(&config);
        let recorded = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let config = Arc::clone(&served);
                let seen = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let _ = serve(stream, config, seen).await;
                });
            }
        });
        Self {
            origin,
            config,
            seen,
        }
    }

    fn set(&self, change: impl FnOnce(&mut PeerConfig)) {
        change(&mut self.config.lock().expect("the config"));
    }

    fn asked(&self, path: &str) -> Vec<Recorded> {
        self.seen
            .lock()
            .expect("the log")
            .iter()
            .filter(|request| request.path.starts_with(path))
            .cloned()
            .collect()
    }
}

async fn serve(
    mut stream: TcpStream,
    config: Arc<Mutex<PeerConfig>>,
    seen: Arc<Mutex<Vec<Recorded>>>,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while stream.read(&mut byte).await? == 1 {
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or_default().to_owned();
    let mut method = request_line.split_whitespace();
    let method_name = method.next().unwrap_or_default().to_owned();
    let path = method.next().unwrap_or_default().to_owned();
    let mut length = 0usize;
    let mut authorization = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorization = Some(value.trim().to_owned());
            }
        }
    }
    let mut body = vec![0u8; length];
    if length > 0 {
        stream.read_exact(&mut body).await?;
    }
    let body = String::from_utf8_lossy(&body).into_owned();
    seen.lock().expect("the log").push(Recorded {
        method: method_name.clone(),
        path: path.clone(),
        authorization,
        body: body.clone(),
    });
    let config = config.lock().expect("the config").clone();
    let route = path.split('?').next().unwrap_or_default();
    let reply = |status: u16, body: String| -> Route { (status, Vec::new(), body) };
    let (status, headers, payload) = match route {
        "/.well-known/t3/environment" => reply(
            200,
            json!({
                "environmentId": config.environment_id,
                "label": config.label,
                "platform": "linux",
                "serverVersion": "0.0.0-fake",
                "capabilities": config.capabilities,
            })
            .to_string(),
        ),
        "/oauth/mcp/register" => reply(
            201,
            json!({
                "client_id": "client-1",
                "client_name": "T3 Code · tester",
                "redirect_uris": ["http://127.0.0.1/t3code-peer-link"],
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            })
            .to_string(),
        ),
        "/oauth/mcp/decision" => {
            let asked: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let state = asked
                .pointer("/authorization/state")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let code = asked
                .pointer("/decision/code")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if code == config.pairing_code {
                reply(
                    200,
                    json!({
                        "redirectTo": format!(
                            "http://127.0.0.1/t3code-peer-link?code=grant-1&state={state}"
                        ),
                    })
                    .to_string(),
                )
            } else {
                reply(
                    400,
                    json!({
                        "_tag": "AuthMcpApprovalError",
                        "message": "That pairing code is not valid here.",
                    })
                    .to_string(),
                )
            }
        }
        "/oauth/mcp/token" => reply(
            200,
            json!({
                "access_token": PEER_TOKEN,
                "token_type": "Bearer",
                "expires_in": config.expires_in,
                "scope": "orchestration:read",
            })
            .to_string(),
        ),
        "/oauth/mcp/revoke" => reply(200, String::new()),
        "/api/peer-link/client-pairing" => {
            if config.pairing_status == 200 {
                reply(
                    200,
                    json!({
                        "credential": "minted-pairing-credential",
                        "expiresAt": "2026-12-06T12:03:00.000Z",
                    })
                    .to_string(),
                )
            } else {
                reply(
                    config.pairing_status,
                    json!({"error": "forbidden"}).to_string(),
                )
            }
        }
        "/api/links/thread/stream" => {
            let mut response = String::from(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\ncache-control: no-store\r\n\r\n",
            );
            response.push_str(": ping\n\n");
            for frame in &config.stream {
                response.push_str(&format!("data: {frame}\n\n"));
            }
            stream.write_all(response.as_bytes()).await?;
            stream.flush().await?;
            return Ok(());
        }
        other => config
            .routes
            .get(other)
            .cloned()
            .unwrap_or_else(|| reply(404, json!({"error": "not_found"}).to_string())),
    };
    let mut response = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        payload.len()
    );
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(&payload);
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

// ------------------------------------------------------------------ fixture

struct Fixture {
    _root: tempfile::TempDir,
    state: PathBuf,
    service: PeerLinks,
    scopes: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_scopes(ALL)
    }

    fn with_scopes(scopes: &[&str]) -> Self {
        let root = tempfile::tempdir().expect("a temp dir");
        let state = root.path().join("state");
        std::fs::create_dir_all(&state).expect("the state dir");
        std::fs::write(state.join("environment-id"), "env:this-machine\n")
            .expect("this machine's id");
        std::fs::write(
            state.join("settings.json"),
            json!({"linkedEnvironmentsEnabled": true}).to_string(),
        )
        .expect("the settings");
        Self {
            // A peer served on loopback is not this machine for these tests,
            // as the original's `LoopbackHost` reference lets a test say.
            service: PeerLinks::new(|_| false),
            state,
            scopes: scopes.iter().map(|scope| (*scope).to_owned()).collect(),
            _root: root,
        }
    }

    fn turn_off_the_beta(&self) {
        std::fs::write(
            self.state.join("settings.json"),
            json!({"linkedEnvironmentsEnabled": false}).to_string(),
        )
        .expect("the settings");
    }

    fn context(&self) -> ServiceContext {
        ServiceContext {
            state_dir: self.state.clone(),
            workspace_root: self.state.clone(),
            granted_scopes: self.scopes.clone(),
        }
    }

    async fn call(&self, tag: &str, payload: Value) -> Dispatch {
        self.service
            .dispatch(&self.context(), tag, &payload)
            .await
            .unwrap_or_else(|| panic!("{tag} is owned by this family"))
    }

    async fn ok(&self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Success(value) => value,
            Dispatch::Failure(error) => panic!("{tag} failed: {error}"),
            Dispatch::Stream { .. } => panic!("{tag} answered with a stream"),
        }
    }

    async fn err(&self, tag: &str, payload: Value) -> Value {
        match self.call(tag, payload).await {
            Dispatch::Failure(error) => error,
            Dispatch::Success(value) => panic!("{tag} unexpectedly succeeded: {value}"),
            Dispatch::Stream { .. } => panic!("{tag} answered with a stream"),
        }
    }

    /// Links the fake peer, as every later method needs a link.
    async fn link(&self, peer: &FakePeer, access: &str) -> Value {
        self.ok(
            "peerLinks.link",
            json!({
                "url": peer.origin,
                "pairingCode": PAIRING_CODE,
                "access": access,
            }),
        )
        .await
    }

    /// What the links file holds, or an empty list before anything is linked.
    fn stored(&self) -> Value {
        std::fs::read_to_string(self.state.join("peer_links").join("links.json"))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| json!({"links": []}))
    }

    fn token_files(&self) -> Vec<String> {
        let tokens = self.state.join("peer_links").join("tokens");
        let Ok(entries) = std::fs::read_dir(tokens) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

fn reason(error: &Value) -> &str {
    error.get("reason").and_then(Value::as_str).unwrap_or("")
}

fn message(error: &Value) -> &str {
    error.get("message").and_then(Value::as_str).unwrap_or("")
}

fn tag(error: &Value) -> &str {
    error.get("_tag").and_then(Value::as_str).unwrap_or("")
}

/// Writes a link straight into the store, for a method that needs one the
/// fake peer never has to answer for.
fn put_link(state: &Path, environment_id: &str, label: &str, expires_at: &str, urls: &[&str]) {
    let path = state.join("peer_links").join("links.json");
    std::fs::create_dir_all(path.parent().expect("the directory")).expect("the directory");
    let mut links = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| value.get("links").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    links.push(json!({
        "environmentId": environment_id,
        "secretName": format!("peer-link-{environment_id}"),
        "label": label,
        "urls": urls,
        "access": "full-access",
        "linkedAt": "2026-01-01T00:00:00.000Z",
        "expiresAt": expires_at,
        "lastReachedAt": Value::Null,
        "lastError": Value::Null,
        "fenced": true,
    }));
    std::fs::write(&path, json!({"links": links}).to_string()).expect("the links file");
    let tokens = state.join("peer_links").join("tokens");
    std::fs::create_dir_all(&tokens).expect("the tokens directory");
    std::fs::write(
        tokens.join(format!("peer-link-{environment_id}")),
        PEER_TOKEN,
    )
    .expect("the token");
}

// -------------------------------------------------------------------- tests

#[tokio::test]
async fn linking_signs_in_at_the_peer_and_keeps_its_token_beside_the_link() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    let link = fixture
        .ok(
            "peerLinks.link",
            json!({
                "url": peer.origin,
                "alternateUrls": [format!("{}/mcp", peer.origin)],
                "pairingCode": PAIRING_CODE,
                "access": "full-access",
                "expectedEnvironmentId": "env:attic",
                "expectedLabel": "Attic",
            }),
        )
        .await;
    assert_eq!(
        link.get("environmentId").and_then(Value::as_str),
        Some("env:attic")
    );
    assert_eq!(link.get("label").and_then(Value::as_str), Some("Attic"));
    assert_eq!(
        link.get("access").and_then(Value::as_str),
        Some("full-access")
    );
    // Two spellings of one address are kept once.
    assert_eq!(
        link.get("urls").and_then(Value::as_array).map(Vec::len),
        Some(1)
    );
    assert_eq!(link.get("lastError"), Some(&Value::Null));
    assert!(
        link.get("expiresAt").and_then(Value::as_str)
            > link.get("linkedAt").and_then(Value::as_str)
    );

    // The sign-in went through register, decision and token, in that order.
    let asked: Vec<String> = peer
        .seen
        .lock()
        .expect("the log")
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .filter(|line| line.contains("/oauth/"))
        .collect();
    assert_eq!(
        asked,
        vec![
            "POST /oauth/mcp/register",
            "POST /oauth/mcp/decision",
            "POST /oauth/mcp/token",
        ]
    );
    // The token is form-encoded, with the PKCE verifier and the grant.
    let token_request = peer.asked("/oauth/mcp/token").remove(0);
    assert!(token_request.body.contains("grant_type=authorization_code"));
    assert!(token_request.body.contains("code=grant-1"));
    assert!(token_request.body.contains("code_verifier="));
    // The peer's token is kept beside the link, never in the reply.
    assert_eq!(fixture.token_files().len(), 1);
    assert!(!link.to_string().contains(PEER_TOKEN));
    let secret_name = fixture.stored()["links"][0]["secretName"]
        .as_str()
        .expect("a secret name")
        .to_owned();
    assert!(secret_name.starts_with("peer-link-"));
    assert_eq!(
        std::fs::read_to_string(
            fixture
                .state
                .join("peer_links")
                .join("tokens")
                .join(&secret_name)
        )
        .expect("the token file"),
        PEER_TOKEN
    );

    // Linking again replaces the record and its token.
    let again = fixture.link(&peer, "read-only").await;
    assert_eq!(
        again.get("access").and_then(Value::as_str),
        Some("read-only")
    );
    assert_eq!(fixture.stored()["links"].as_array().map(Vec::len), Some(1));
    assert_eq!(fixture.token_files().len(), 1);
    assert_ne!(
        fixture.stored()["links"][0]["secretName"].as_str(),
        Some(secret_name.as_str())
    );
}

#[tokio::test]
async fn linking_is_refused_before_any_credential_leaves_this_machine() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();

    // Plain http off this machine would send the credentials unencrypted.
    let plain = fixture
        .err(
            "peerLinks.link",
            json!({"url": "http://peer.example.com", "pairingCode": PAIRING_CODE, "access": "auto"}),
        )
        .await;
    assert_eq!(tag(&plain), "PeerLinkError");
    assert_eq!(reason(&plain), "unreachable");
    assert!(message(&plain).contains("plain http"), "{plain}");

    // The beta being off refuses a link before anything is asked.
    fixture.turn_off_the_beta();
    let off = fixture
        .err(
            "peerLinks.link",
            json!({"url": peer.origin, "pairingCode": PAIRING_CODE, "access": "auto"}),
        )
        .await;
    assert_eq!(reason(&off), "disabled");
    assert!(peer.asked("/oauth/").is_empty());
    std::fs::write(
        fixture.state.join("settings.json"),
        json!({"linkedEnvironmentsEnabled": true}).to_string(),
    )
    .expect("the settings");

    // A peer that answers as this environment is itself.
    peer.set(|config| config.environment_id = "env:this-machine".into());
    let itself = fixture
        .err(
            "peerLinks.link",
            json!({"url": peer.origin, "pairingCode": PAIRING_CODE, "access": "auto"}),
        )
        .await;
    assert_eq!(reason(&itself), "self");
    assert_eq!(message(&itself), "That address is this environment.");

    // A peer that cannot fence a linked agent's work is refused.
    peer.set(|config| {
        config.environment_id = "env:attic".into();
        config.capabilities = json!({"mcpModeLimitHeader": true});
    });
    let unfenced = fixture
        .err(
            "peerLinks.link",
            json!({"url": peer.origin, "pairingCode": PAIRING_CODE, "access": "auto"}),
        )
        .await;
    assert_eq!(reason(&unfenced), "incompatible");
    assert!(
        message(&unfenced).contains("cannot keep a linked agent's limits"),
        "{unfenced}"
    );
    assert!(peer.asked("/oauth/").is_empty());

    // The peer's own refusal of the pairing code is a rejection.
    peer.set(|config| {
        config.capabilities = PeerConfig::default().capabilities;
    });
    let refused = fixture
        .err(
            "peerLinks.link",
            json!({"url": peer.origin, "pairingCode": "WRONGCODE234", "access": "auto"}),
        )
        .await;
    assert_eq!(reason(&refused), "pairing_rejected");
    assert_eq!(message(&refused), "That pairing code is not valid here.");
    assert!(
        fixture.stored()["links"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    assert!(fixture.token_files().is_empty());

    // An address that answers as another environment never sees the code.
    peer.set(|config| config.environment_id = "env:studio".into());
    let signed_in = peer.asked("/oauth/").len();
    let other = fixture
        .err(
            "peerLinks.link",
            json!({
                "url": peer.origin,
                "pairingCode": PAIRING_CODE,
                "access": "auto",
                "expectedEnvironmentId": "env:attic",
                "expectedLabel": "Attic",
            }),
        )
        .await;
    assert_eq!(reason(&other), "unreachable");
    assert_eq!(
        other.get("answeredAs").and_then(Value::as_str),
        Some("Attic")
    );
    assert!(message(&other).contains("could not reach Attic"), "{other}");
    assert_eq!(peer.asked("/oauth/").len(), signed_in);
}

#[tokio::test]
async fn a_second_address_may_not_move_a_link_that_already_reaches_the_machine() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let moved = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    fixture.link(&peer, "full-access").await;
    let refused = fixture
        .err(
            "peerLinks.link",
            json!({"url": moved.origin, "pairingCode": PAIRING_CODE, "access": "auto"}),
        )
        .await;
    assert_eq!(reason(&refused), "pairing_rejected");
    assert!(
        message(&refused).contains("already linked at another address"),
        "{refused}"
    );
    assert!(moved.asked("/oauth/").is_empty());
}

#[tokio::test]
async fn listing_works_out_each_links_status_and_names_only_the_live_ones() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    fixture.link(&peer, "full-access").await;
    put_link(
        &fixture.state,
        "env:expired",
        "Old Laptop",
        "2020-01-01T00:00:00.000Z",
        &["https://old.ts.net"],
    );
    put_link(
        &fixture.state,
        "env:silent",
        "Studio",
        "2099-01-01T00:00:00.000Z",
        &[],
    );
    let listed = fixture.ok("peerLinks.list", json!({})).await;
    let links = listed["links"].as_array().expect("the links").clone();
    let status: HashMap<&str, &str> = links
        .iter()
        .map(|link| {
            (
                link["environmentId"].as_str().unwrap_or_default(),
                link["status"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(status.get("env:attic"), Some(&"reachable"));
    assert_eq!(status.get("env:expired"), Some(&"expired"));
    assert_eq!(status.get("env:silent"), Some(&"unreachable"));
    // Ordered by label, then by environment id.
    assert_eq!(
        links
            .iter()
            .map(|link| link["label"].as_str().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec!["Attic", "Old Laptop", "Studio"]
    );

    // A peer's label follows its machine name.
    peer.set(|config| config.label = "Attic Mini".into());
    let relisted = fixture.ok("peerLinks.list", json!({})).await;
    assert_eq!(relisted["links"][0]["label"].as_str(), Some("Attic Mini"));
    assert_eq!(
        fixture.stored()["links"]
            .as_array()
            .expect("the links")
            .iter()
            .find(|link| link["environmentId"] == "env:attic")
            .expect("the link")["label"]
            .as_str(),
        Some("Attic Mini")
    );

    let named = fixture.ok("peerLinks.names", json!({})).await;
    let names = named["links"].as_array().expect("the names");
    assert_eq!(names.len(), 2);
    assert_eq!(
        names
            .iter()
            .map(|name| name["environmentId"].as_str().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec!["env:attic", "env:silent"]
    );
    // Names carry nothing but the id and the label.
    for name in names {
        assert_eq!(name.as_object().map(|name| name.len()), Some(2));
    }
}

#[tokio::test]
async fn unlinking_forgets_the_link_here_and_ends_its_session_there() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    fixture.link(&peer, "full-access").await;
    let removed = fixture
        .ok("peerLinks.unlink", json!({"environmentId": "env:attic"}))
        .await;
    assert_eq!(removed, json!({"removed": true, "endedThere": true}));
    assert!(
        fixture.stored()["links"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    assert!(fixture.token_files().is_empty());
    let revoked = peer.asked("/oauth/mcp/revoke");
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].body, format!("token={PEER_TOKEN}"));

    // Forgetting a link this environment does not hold changes nothing.
    let again = fixture
        .ok("peerLinks.unlink", json!({"environmentId": "env:attic"}))
        .await;
    assert_eq!(again, json!({"removed": false, "endedThere": false}));

    // A peer that is gone lets its session expire instead.
    put_link(
        &fixture.state,
        "env:gone",
        "Gone",
        "2099-01-01T00:00:00.000Z",
        &["http://127.0.0.1:1"],
    );
    let gone = fixture
        .ok("peerLinks.unlink", json!({"environmentId": "env:gone"}))
        .await;
    assert_eq!(gone, json!({"removed": true, "endedThere": false}));
}

#[tokio::test]
async fn pairing_asks_the_linked_environment_and_reports_why_it_cannot() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    fixture.link(&peer, "full-access").await;

    let paired = fixture
        .ok(
            "peerLinks.pairClient",
            json!({"environmentId": "env:attic"}),
        )
        .await;
    assert_eq!(paired["type"].as_str(), Some("credential"));
    assert_eq!(paired["label"].as_str(), Some("Attic"));
    assert_eq!(
        paired["credential"].as_str(),
        Some("minted-pairing-credential")
    );
    assert_eq!(
        paired["expiresAt"].as_str(),
        Some("2026-12-06T12:03:00.000Z")
    );
    let asked = peer.asked("/api/peer-link/client-pairing");
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].authorization.as_deref(),
        Some(format!("Bearer {PEER_TOKEN}").as_str())
    );
    let request: Value = serde_json::from_str(&asked[0].body).expect("the request");
    assert_eq!(request["clientLabel"].as_str(), Some("T3 Code client"));
    assert!(request.get("link").is_none());

    // A pairing for a link carries the access the new link will have.
    let for_link = fixture
        .ok(
            "peerLinks.pairLink",
            json!({"environmentId": "env:attic", "access": "read-only"}),
        )
        .await;
    assert_eq!(for_link["type"].as_str(), Some("credential"));
    let asked = peer.asked("/api/peer-link/client-pairing");
    let request: Value = serde_json::from_str(&asked[1].body).expect("the request");
    assert_eq!(
        request.pointer("/link/access").and_then(Value::as_str),
        Some("read-only")
    );

    // A peer from before this answers that it cannot.
    peer.set(|config| {
        config.capabilities = json!({
            "mcpModeLimitHeader": true,
            "linkFence": true,
            "linkThreadStream": true,
        });
    });
    let version = fixture
        .ok(
            "peerLinks.pairClient",
            json!({"environmentId": "env:attic"}),
        )
        .await;
    assert_eq!(version["type"].as_str(), Some("unsupported"));
    assert_eq!(version["reason"].as_str(), Some("version"));

    // A peer that refuses the route is a refusal, not a credential.
    peer.set(|config| {
        config.capabilities = PeerConfig::default().capabilities;
        config.pairing_status = 403;
    });
    let refused = fixture
        .ok(
            "peerLinks.pairClient",
            json!({"environmentId": "env:attic"}),
        )
        .await;
    assert_eq!(refused["reason"].as_str(), Some("refused"));

    // A link below full access may not hand out a client's access at all.
    fixture.link(&peer, "auto").await;
    let narrow = fixture
        .ok(
            "peerLinks.pairClient",
            json!({"environmentId": "env:attic"}),
        )
        .await;
    assert_eq!(narrow["reason"].as_str(), Some("link_access"));
    assert_eq!(peer.asked("/api/peer-link/client-pairing").len(), 3);

    // An expired link and an unknown one are errors, not refusals.
    put_link(
        &fixture.state,
        "env:expired",
        "Old Laptop",
        "2020-01-01T00:00:00.000Z",
        &["https://old.ts.net"],
    );
    let expired = fixture
        .err(
            "peerLinks.pairClient",
            json!({"environmentId": "env:expired"}),
        )
        .await;
    assert_eq!(reason(&expired), "expired");
    let unknown = fixture
        .err(
            "peerLinks.pairClient",
            json!({"environmentId": "env:nothing"}),
        )
        .await;
    assert_eq!(reason(&unknown), "unknown_link");
}

#[tokio::test]
async fn a_history_page_and_an_item_come_back_as_the_peer_served_them() {
    let page = json!({
        "snapshotSequence": 12,
        "items": [],
        "nextCursor": "cursor:older",
        "hasMoreHistory": true,
    });
    let item = json!({"item": Value::Null});
    let mut routes = HashMap::new();
    routes.insert(
        "/api/links/thread/history".to_owned(),
        (
            200,
            vec![(
                "t3-link-expires-at".to_owned(),
                "2099-06-01T00:00:00.000Z".to_owned(),
            )],
            page.to_string(),
        ),
    );
    routes.insert(
        "/api/links/thread/item".to_owned(),
        (200, Vec::new(), item.to_string()),
    );
    let peer = FakePeer::start(PeerConfig {
        routes,
        ..PeerConfig::default()
    })
    .await;
    let fixture = Fixture::new();
    fixture.link(&peer, "full-access").await;

    let read = fixture
        .ok(
            "peerLinks.threadHistoryPage",
            json!({
                "environmentId": "env:attic",
                "threadId": "thread:1",
                "cursor": "cursor:here",
            }),
        )
        .await;
    assert_eq!(read, page);
    let asked = peer.asked("/api/links/thread/history");
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].path,
        "/api/links/thread/history?thread=thread%3A1&cursor=cursor%3Ahere"
    );
    assert_eq!(
        asked[0].authorization.as_deref(),
        Some(format!("Bearer {PEER_TOKEN}").as_str())
    );
    // The peer renewed the link's session, and the answer counts as reached.
    let stored = fixture.stored()["links"][0].clone();
    assert_eq!(
        stored["expiresAt"].as_str(),
        Some("2099-06-01T00:00:00.000Z")
    );
    assert_eq!(stored["lastError"], Value::Null);
    assert!(stored["lastReachedAt"].is_string());

    let read = fixture
        .ok(
            "peerLinks.threadItem",
            json!({
                "environmentId": "env:attic",
                "threadId": "thread:1",
                "itemId": "turn-item:9",
                "revision": "3",
            }),
        )
        .await;
    assert_eq!(read, item);
    assert_eq!(
        peer.asked("/api/links/thread/item")[0].path,
        "/api/links/thread/item?thread=thread%3A1&item=turn-item%3A9"
    );
}

#[tokio::test]
async fn a_refused_read_says_what_the_linked_environment_answered() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/links/thread/item".to_owned(),
        (
            404,
            Vec::new(),
            json!({"error": "thread_not_found"}).to_string(),
        ),
    );
    let peer = FakePeer::start(PeerConfig {
        routes,
        ..PeerConfig::default()
    })
    .await;
    let fixture = Fixture::new();
    fixture.link(&peer, "full-access").await;
    let base = json!({
        "environmentId": "env:attic",
        "threadId": "thread:1",
        "itemId": "turn-item:9",
    });

    let gone = fixture.err("peerLinks.threadItem", base.clone()).await;
    assert_eq!(tag(&gone), "PeerLinkThreadReadError");
    assert_eq!(reason(&gone), "thread_not_found");
    assert_eq!(gone.get("label").and_then(Value::as_str), Some("Attic"));
    // A thread that is gone is not a link that failed.
    assert_eq!(fixture.stored()["links"][0]["lastError"], Value::Null);

    peer.set(|config| {
        config.routes.insert(
            "/api/links/thread/item".into(),
            (
                403,
                Vec::new(),
                json!({"error": "linked_environments_off"}).to_string(),
            ),
        );
    });
    let off = fixture.err("peerLinks.threadItem", base.clone()).await;
    assert_eq!(reason(&off), "rejected");
    assert!(message(&off).contains("Settings → Labs"), "{off}");
    assert!(
        fixture.stored()["links"][0]["lastError"]
            .as_str()
            .is_some_and(|error| error.contains("Linked environments turned off")),
        "{}",
        fixture.stored()
    );

    // A peer that no longer serves the route reads as too old.
    peer.set(|config| {
        config.routes.remove("/api/links/thread/item");
    });
    let missing = fixture.err("peerLinks.threadItem", base.clone()).await;
    assert_eq!(reason(&missing), "incompatible");

    // A peer that does not advertise the route is not asked at all.
    peer.set(|config| {
        config.capabilities = json!({"mcpModeLimitHeader": true, "linkFence": true});
    });
    let before = peer.asked("/api/links/thread").len();
    let unadvertised = fixture.err("peerLinks.threadItem", base.clone()).await;
    assert_eq!(reason(&unadvertised), "incompatible");
    assert_eq!(peer.asked("/api/links/thread").len(), before);

    // A link this environment no longer holds, and the beta turned off.
    let unknown = fixture
        .err(
            "peerLinks.threadItem",
            json!({
                "environmentId": "env:nothing",
                "threadId": "thread:1",
                "itemId": "turn-item:9",
            }),
        )
        .await;
    assert_eq!(reason(&unknown), "unknown_link");
    assert_eq!(unknown.get("label"), Some(&Value::Null));
    fixture.turn_off_the_beta();
    let disabled = fixture.err("peerLinks.threadItem", base).await;
    assert_eq!(reason(&disabled), "disabled");
    assert_eq!(disabled.get("label"), Some(&Value::Null));
}

#[tokio::test]
async fn subscribing_relays_the_peers_items_and_skips_what_it_cannot_read() {
    let peer = FakePeer::start(PeerConfig {
        stream: vec![
            json!({"kind": "synchronized"}).to_string(),
            "{not json".to_owned(),
            json!({"kind": "unknown-event", "type": "from-a-newer-peer"}).to_string(),
            json!({"kind": "event", "sequence": 4, "event": {"type": "thread.renamed"}})
                .to_string(),
        ],
        ..PeerConfig::default()
    })
    .await;
    let fixture = Fixture::new();
    fixture.link(&peer, "full-access").await;
    let Dispatch::Stream {
        initial,
        mut updates,
    } = fixture
        .call(
            "peerLinks.subscribeThread",
            json!({"environmentId": "env:attic", "threadId": "thread:1"}),
        )
        .await
    else {
        panic!("a subscription answers with a stream");
    };
    assert!(initial.is_empty());
    let mut items = Vec::new();
    while let Ok(Some(batch)) = tokio::time::timeout(Duration::from_secs(5), updates.recv()).await {
        items.extend(batch);
    }
    assert_eq!(
        items,
        vec![
            json!({"kind": "synchronized"}),
            json!({"kind": "event", "sequence": 4, "event": {"type": "thread.renamed"}}),
        ]
    );
    assert_eq!(
        peer.asked("/api/links/thread/stream")[0].path,
        "/api/links/thread/stream?thread=thread%3A1"
    );
}

#[tokio::test]
async fn answering_a_card_links_the_machine_the_user_picked() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    requests::put_pending_card(
        &fixture.state,
        "thread:1",
        "turn-item:link-request:1",
        json!({"reason": "to run the build there"}),
    )
    .expect("the card");
    let answered = fixture
        .ok(
            "peerLinks.answerRequest",
            json!({
                "threadId": "thread:1",
                "turnItemId": "turn-item:link-request:1",
                "answer": {
                    "type": "link",
                    "urls": [peer.origin],
                    "access": "full-access",
                    "pairingCode": PAIRING_CODE,
                },
            }),
        )
        .await;
    assert_eq!(answered, Value::Null);
    let card = requests::read_card(&fixture.state, "turn-item:link-request:1").expect("the card");
    assert_eq!(card["linkStatus"].as_str(), Some("linked"));
    assert_eq!(card["linkedEnvironmentId"].as_str(), Some("env:attic"));
    assert_eq!(card["linkedAccess"].as_str(), Some("full-access"));
    // The card learns the outcome, never the pairing code.
    assert!(!card.to_string().contains(PAIRING_CODE));
    assert!(
        card.pointer("/wake/text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("linked Attic")),
        "{card}"
    );
    assert_eq!(
        fixture.stored()["links"][0]["environmentId"].as_str(),
        Some("env:attic")
    );

    // One answer per card: the second is refused.
    let again = fixture
        .err(
            "peerLinks.answerRequest",
            json!({
                "threadId": "thread:1",
                "turnItemId": "turn-item:link-request:1",
                "answer": {"type": "decline"},
            }),
        )
        .await;
    assert_eq!(tag(&again), "PeerLinkRequestError");
    assert_eq!(reason(&again), "already_answered");
    // The reason stands alone: the original's message is a getter.
    assert_eq!(again.as_object().map(|error| error.len()), Some(2));
}

#[tokio::test]
async fn answering_records_a_decline_a_kept_link_and_a_refusal() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    let card = |id: &str| {
        requests::put_pending_card(&fixture.state, "thread:1", id, json!({"reason": "why"}))
            .expect("the card");
    };
    let answer = |id: &str, answer: Value| json!({"threadId": "thread:1", "turnItemId": id, "answer": answer});

    card("card:decline");
    fixture
        .ok(
            "peerLinks.answerRequest",
            answer("card:decline", json!({"type": "decline"})),
        )
        .await;
    let declined = requests::read_card(&fixture.state, "card:decline").expect("the card");
    assert_eq!(declined["linkStatus"].as_str(), Some("declined"));
    assert!(
        declined
            .pointer("/wake/text")
            .and_then(Value::as_str)
            .is_some_and(|text| text.contains("declined")),
        "{declined}"
    );

    // Keeping a machine that is already linked needs no pairing code.
    fixture.link(&peer, "full-access").await;
    card("card:existing");
    fixture
        .ok(
            "peerLinks.answerRequest",
            answer(
                "card:existing",
                json!({"type": "use-existing", "environmentId": "env:attic"}),
            ),
        )
        .await;
    let kept = requests::read_card(&fixture.state, "card:existing").expect("the card");
    assert_eq!(kept["linkStatus"].as_str(), Some("linked"));
    assert_eq!(kept["linkedLabel"].as_str(), Some("Attic"));

    // A machine that is no longer linked closes the card as failed.
    card("card:gone");
    fixture
        .ok(
            "peerLinks.answerRequest",
            answer(
                "card:gone",
                json!({"type": "use-existing", "environmentId": "env:nothing"}),
            ),
        )
        .await;
    let failed = requests::read_card(&fixture.state, "card:gone").expect("the card");
    assert_eq!(failed["linkStatus"].as_str(), Some("failed"));
    assert!(
        failed["failure"]
            .as_str()
            .is_some_and(|failure| failure.contains("no longer linked here")),
        "{failed}"
    );

    // A link the other environment refuses is recorded as failed, with why.
    card("card:refused");
    fixture
        .ok(
            "peerLinks.answerRequest",
            answer(
                "card:refused",
                json!({
                    "type": "link",
                    "urls": [peer.origin],
                    "access": "auto",
                    "pairingCode": "WRONGCODE234",
                }),
            ),
        )
        .await;
    let refused = requests::read_card(&fixture.state, "card:refused").expect("the card");
    assert_eq!(refused["linkStatus"].as_str(), Some("failed"));
    assert_eq!(
        refused["failure"].as_str(),
        Some("That pairing code is not valid here.")
    );

    // A card this thread does not hold is not found.
    let missing = fixture
        .err(
            "peerLinks.answerRequest",
            answer("card:nothing", json!({"type": "decline"})),
        )
        .await;
    assert_eq!(reason(&missing), "not_found");
    card("card:other-thread");
    let other_thread = fixture
        .err(
            "peerLinks.answerRequest",
            json!({
                "threadId": "thread:2",
                "turnItemId": "card:other-thread",
                "answer": {"type": "decline"},
            }),
        )
        .await;
    assert_eq!(reason(&other_thread), "not_found");
}

#[tokio::test]
async fn an_old_card_that_names_both_an_address_and_a_machine_links_nothing() {
    let peer = FakePeer::start(PeerConfig::default()).await;
    let fixture = Fixture::new();
    requests::put_pending_card(
        &fixture.state,
        "thread:1",
        "card:old",
        json!({"reason": "why", "url": "https://peer.ts.net", "environmentId": "env:attic"}),
    )
    .expect("the card");
    fixture
        .ok(
            "peerLinks.answerRequest",
            json!({
                "threadId": "thread:1",
                "turnItemId": "card:old",
                "answer": {
                    "type": "link",
                    "environmentId": "env:attic",
                    "urls": [peer.origin],
                    "access": "auto",
                    "pairingCode": PAIRING_CODE,
                },
            }),
        )
        .await;
    let card = requests::read_card(&fixture.state, "card:old").expect("the card");
    assert_eq!(card["linkStatus"].as_str(), Some("failed"));
    assert_eq!(
        card["failure"].as_str(),
        Some("This request is from before an update. Ask for the link again.")
    );
    assert!(peer.asked("/oauth/").is_empty());
    assert!(
        fixture.stored()["links"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
}

#[tokio::test]
async fn a_payload_is_checked_before_the_scope_and_every_method_names_its_scope() {
    let fixture = Fixture::with_scopes(&[]);
    let invalid = fixture
        .err(
            "peerLinks.link",
            json!({"url": "", "pairingCode": "x", "access": "auto"}),
        )
        .await;
    assert_eq!(tag(&invalid), "RpcInvalidPayload");
    assert_eq!(invalid["method"].as_str(), Some("peerLinks.link"));
    assert_eq!(invalid["reason"].as_str(), Some("InvalidPayload"));

    for (method, payload, scope) in [
        ("peerLinks.list", json!({}), "access:read"),
        ("peerLinks.names", json!({}), "orchestration:read"),
        (
            "peerLinks.link",
            json!({"url": "https://peer.ts.net", "pairingCode": "code", "access": "auto"}),
            "access:write",
        ),
        (
            "peerLinks.unlink",
            json!({"environmentId": "env:attic"}),
            "access:write",
        ),
        (
            "peerLinks.pairClient",
            json!({"environmentId": "env:attic"}),
            "access:write",
        ),
        (
            "peerLinks.answerRequest",
            json!({
                "threadId": "thread:1",
                "turnItemId": "card:1",
                "answer": {"type": "decline"},
            }),
            "access:write",
        ),
        (
            "peerLinks.threadItem",
            json!({"environmentId": "env:1", "threadId": "t:1", "itemId": "i:1"}),
            "orchestration:read",
        ),
        (
            "peerLinks.threadHistoryPage",
            json!({"environmentId": "env:1", "threadId": "t:1", "cursor": "c"}),
            "orchestration:read",
        ),
        (
            "peerLinks.subscribeThread",
            json!({"environmentId": "env:1", "threadId": "t:1"}),
            "orchestration:read",
        ),
    ] {
        let denied = fixture.err(method, payload).await;
        assert_eq!(tag(&denied), "EnvironmentAuthorizationError", "{method}");
        assert_eq!(
            denied["requiredPermission"].as_str(),
            Some(scope),
            "{method}"
        );
    }

    // Handing out access takes holding it.
    let narrow = Fixture::with_scopes(&[ACCESS_WRITE, ORCHESTRATION_READ]);
    let denied = narrow
        .err(
            "peerLinks.pairLink",
            json!({"environmentId": "env:attic", "access": "full-access"}),
        )
        .await;
    assert_eq!(
        denied["requiredPermission"].as_str(),
        Some("orchestration:operate")
    );
    // Read-only asks only for what a read-only session holds.
    let unknown = narrow
        .err(
            "peerLinks.pairLink",
            json!({"environmentId": "env:attic", "access": "read-only"}),
        )
        .await;
    assert_eq!(tag(&unknown), "PeerLinkError");
    assert_eq!(reason(&unknown), "unknown_link");
}

#[tokio::test]
async fn a_tag_this_family_does_not_own_is_left_to_the_next_one() {
    let fixture = Fixture::new();
    assert!(
        fixture
            .service
            .dispatch(&fixture.context(), "scheduledTasks.list", &json!({}))
            .await
            .is_none()
    );
}

// --------------------------------------------------------------- wire fixture

/// Timestamps and the fake peer's port change every run; the fixture pins the
/// shape, so both are rewritten to fixed values before the comparison.
fn normalize(value: &Value, origin: &str) -> Value {
    const WHEN: &str = "2026-12-06T12:00:00.000Z";
    const WHERE: &str = "https://attic.tail1.ts.net";
    match value {
        Value::String(text) => {
            let text = text.replace(origin, WHERE);
            let stamped = text.len() >= 20
                && text.as_bytes()[4] == b'-'
                && text.as_bytes()[10] == b'T'
                && text.ends_with('Z')
                && text[..4].bytes().all(|byte| byte.is_ascii_digit());
            Value::String(if stamped { WHEN.to_owned() } else { text })
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| normalize(item, origin)).collect())
        }
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, field)| (key.clone(), normalize(field, origin)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// One pinned reply: which method answered it, and whether it is a success or
/// an error, so `tools/verify-peer_links.mjs` can decode each with the
/// original schema of that method.
fn sample(method: &str, kind: &str, reply: Value) -> Value {
    json!({"method": method, "kind": kind, "reply": reply})
}

#[tokio::test]
async fn the_pinned_wire_fixture_is_what_dispatch_answers() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/links/thread/history".to_owned(),
        (
            200,
            Vec::new(),
            json!({
                "snapshotSequence": 12,
                "items": [],
                "nextCursor": "cursor:older",
                "hasMoreHistory": true,
            })
            .to_string(),
        ),
    );
    routes.insert(
        "/api/links/thread/item".to_owned(),
        (200, Vec::new(), json!({"item": Value::Null}).to_string()),
    );
    let peer = FakePeer::start(PeerConfig {
        routes,
        stream: vec![json!({"kind": "synchronized"}).to_string()],
        ..PeerConfig::default()
    })
    .await;
    let fixture = Fixture::new();
    let mut samples = serde_json::Map::new();
    let mut keep = |name: &str, value: Value| {
        samples.insert(name.to_owned(), value);
    };

    keep(
        "link",
        sample(
            "peerLinks.link",
            "success",
            fixture.link(&peer, "full-access").await,
        ),
    );
    put_link(
        &fixture.state,
        "env:studio",
        "Studio",
        "2020-01-01T00:00:00.000Z",
        &["https://studio.tail1.ts.net"],
    );
    keep(
        "list",
        sample(
            "peerLinks.list",
            "success",
            fixture.ok("peerLinks.list", json!({})).await,
        ),
    );
    keep(
        "names",
        sample(
            "peerLinks.names",
            "success",
            fixture.ok("peerLinks.names", json!({})).await,
        ),
    );
    keep(
        "pair_client_credential",
        sample(
            "peerLinks.pairClient",
            "success",
            fixture
                .ok(
                    "peerLinks.pairClient",
                    json!({"environmentId": "env:attic"}),
                )
                .await,
        ),
    );
    keep(
        "thread_history_page",
        sample(
            "peerLinks.threadHistoryPage",
            "success",
            fixture
                .ok(
                    "peerLinks.threadHistoryPage",
                    json!({
                        "environmentId": "env:attic",
                        "threadId": "thread:1",
                        "cursor": "cursor:here",
                    }),
                )
                .await,
        ),
    );
    keep(
        "thread_item",
        sample(
            "peerLinks.threadItem",
            "success",
            fixture
                .ok(
                    "peerLinks.threadItem",
                    json!({
                        "environmentId": "env:attic",
                        "threadId": "thread:1",
                        "itemId": "turn-item:9",
                    }),
                )
                .await,
        ),
    );
    let Dispatch::Stream { mut updates, .. } = fixture
        .call(
            "peerLinks.subscribeThread",
            json!({"environmentId": "env:attic", "threadId": "thread:1"}),
        )
        .await
    else {
        panic!("a subscription answers with a stream");
    };
    let item = tokio::time::timeout(Duration::from_secs(5), updates.recv())
        .await
        .expect("the peer's first item")
        .expect("a batch")
        .remove(0);
    keep(
        "subscribe_thread_item",
        sample("peerLinks.subscribeThread", "success", item),
    );
    requests::put_pending_card(
        &fixture.state,
        "thread:1",
        "card:1",
        json!({"reason": "why"}),
    )
    .expect("the card");
    keep(
        "answer_request",
        sample(
            "peerLinks.answerRequest",
            "success",
            fixture
                .ok(
                    "peerLinks.answerRequest",
                    json!({
                        "threadId": "thread:1",
                        "turnItemId": "card:1",
                        "answer": {"type": "use-existing", "environmentId": "env:attic"},
                    }),
                )
                .await,
        ),
    );
    keep(
        "answer_request_error",
        sample(
            "peerLinks.answerRequest",
            "error",
            fixture
                .err(
                    "peerLinks.answerRequest",
                    json!({
                        "threadId": "thread:1",
                        "turnItemId": "card:1",
                        "answer": {"type": "decline"},
                    }),
                )
                .await,
        ),
    );
    keep(
        "thread_read_error",
        sample(
            "peerLinks.threadItem",
            "error",
            fixture
                .err(
                    "peerLinks.threadItem",
                    json!({
                        "environmentId": "env:nothing",
                        "threadId": "thread:1",
                        "itemId": "turn-item:9",
                    }),
                )
                .await,
        ),
    );
    // A pairing the peer is too old for, which is a success, not an error.
    peer.set(|config| {
        config.capabilities = json!({"mcpModeLimitHeader": true, "linkFence": true});
    });
    keep(
        "pair_link_unsupported",
        sample(
            "peerLinks.pairLink",
            "success",
            fixture
                .ok(
                    "peerLinks.pairLink",
                    json!({"environmentId": "env:attic", "access": "full-access"}),
                )
                .await,
        ),
    );
    peer.set(|config| config.capabilities = PeerConfig::default().capabilities);
    keep(
        "unlink",
        sample(
            "peerLinks.unlink",
            "success",
            fixture
                .ok("peerLinks.unlink", json!({"environmentId": "env:attic"}))
                .await,
        ),
    );
    keep(
        "peer_link_error",
        sample(
            "peerLinks.link",
            "error",
            fixture
                .err(
                    "peerLinks.link",
                    json!({
                        "url": "http://peer.example.com",
                        "pairingCode": PAIRING_CODE,
                        "access": "auto",
                    }),
                )
                .await,
        ),
    );
    peer.set(|config| config.environment_id = "env:studio".into());
    keep(
        "peer_link_error_answered_as",
        sample(
            "peerLinks.link",
            "error",
            fixture
                .err(
                    "peerLinks.link",
                    json!({
                        "url": peer.origin,
                        "pairingCode": PAIRING_CODE,
                        "access": "auto",
                        "expectedEnvironmentId": "env:attic",
                        "expectedLabel": "Attic",
                    }),
                )
                .await,
        ),
    );
    let denied = Fixture::with_scopes(&[]);
    keep(
        "authorization_error",
        sample(
            "peerLinks.list",
            "error",
            denied.err("peerLinks.list", json!({})).await,
        ),
    );
    keep(
        "invalid_payload",
        sample(
            "peerLinks.link",
            "error",
            denied
                .err(
                    "peerLinks.link",
                    json!({"url": "", "pairingCode": "x", "access": "auto"}),
                )
                .await,
        ),
    );

    let pinned = normalize(&Value::Object(samples), &peer.origin);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join("peer_links-wire.json");
    let written = format!(
        "{}\n",
        serde_json::to_string_pretty(&pinned).expect("the fixture")
    );
    if std::env::var_os("T3_WRITE_PEER_FIXTURE").is_some() {
        std::fs::create_dir_all(path.parent().expect("the fixtures directory"))
            .expect("the fixtures directory");
        std::fs::write(&path, &written).expect("the fixture");
        return;
    }
    let stored = std::fs::read_to_string(&path).expect(
        "the pinned fixture; rerun with T3_WRITE_PEER_FIXTURE=1 to write what dispatch answers",
    );
    assert_eq!(
        serde_json::from_str::<Value>(&stored).expect("the pinned fixture parses"),
        pinned,
        "the pinned wire fixture no longer matches what dispatch answers"
    );
}
